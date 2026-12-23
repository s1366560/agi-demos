//! Bounded full-text chat search across hot `Account.events` and archived `"event"` journal rows.
use super::*;
use agistack_runtime::journal::JournalQuery;
use std::collections::BTreeSet;

const MAX_QUERY_CHARS: usize = 200;
const DEFAULT_LIMIT: usize = 30;
const MAX_LIMIT: usize = 100;
const JOURNAL_PAGE_SIZE: usize = 200;
const MAX_JOURNAL_SCAN: usize = 2_000;
const SNIPPET_BEFORE_CHARS: usize = 40;
const SNIPPET_AFTER_CHARS: usize = 80;
const SNIPPET_MAX_CHARS: usize = 160;

/// Extract a UTF-8-safe snippet around the first case-insensitive match of `needle_lower` in `text`.
/// Never slices `&str` on byte indices; all window arithmetic uses `char` positions.
pub(super) fn extract_snippet(text: &str, needle_lower: &str) -> Option<String> {
    if needle_lower.is_empty() || !text.to_lowercase().contains(needle_lower) {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let needle_chars: Vec<char> = needle_lower.chars().collect();
    if chars.is_empty() || needle_chars.is_empty() {
        return None;
    }

    let mut lower_chars = Vec::with_capacity(chars.len());
    let mut orig_idx = Vec::with_capacity(chars.len());
    for (idx, ch) in chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            lower_chars.push(lc);
            orig_idx.push(idx);
        }
    }

    let (win_start, win_end) = if lower_chars.len() >= needle_chars.len() {
        if let Some(pos) = lower_chars
            .windows(needle_chars.len())
            .position(|window| window == needle_chars.as_slice())
        {
            let orig_start = orig_idx[pos];
            let orig_end = orig_idx[pos + needle_chars.len() - 1] + 1;
            let start = orig_start.saturating_sub(SNIPPET_BEFORE_CHARS);
            let mut end = (orig_end + SNIPPET_AFTER_CHARS).min(chars.len());
            if end.saturating_sub(start) > SNIPPET_MAX_CHARS {
                end = (start + SNIPPET_MAX_CHARS).min(chars.len()).max(orig_end);
            }
            (start, end)
        } else {
            (0, chars.len().min(SNIPPET_MAX_CHARS))
        }
    } else {
        (0, chars.len().min(SNIPPET_MAX_CHARS))
    };

    let mut out = String::new();
    if win_start > 0 {
        out.push_str("...");
    }
    for &ch in &chars[win_start..win_end] {
        if ch == '\n' || ch == '\r' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    if win_end < chars.len() {
        out.push_str("...");
    }
    Some(out)
}

fn consider_event(
    event: BotEnvelope,
    conv: Option<&str>,
    before: i64,
    needle_lower: &str,
    seen: &mut BTreeSet<(i64, String)>,
    out: &mut Vec<BotSearchResult>,
) {
    if !event.in_chat() || event.payload.text.is_empty() {
        return;
    }
    if let Some(target_conv) = conv {
        if event.conversation_id != target_conv {
            return;
        }
    }
    if before > 0 && event.seq >= before {
        return;
    }
    let Some(snippet) = extract_snippet(&event.payload.text, needle_lower) else {
        return;
    };
    if seen.insert((event.seq, event.message_id.clone())) {
        out.push(BotSearchResult {
            message_id: event.message_id,
            conversation_id: event.conversation_id,
            task_id: event.task_id,
            seq: event.seq,
            from: event.from,
            snippet,
            created_at: event.created_at,
        });
    }
}

impl Runtime {
    pub async fn search_messages(
        &self,
        owner: &Owner,
        q: &str,
        conversation_id: Option<&str>,
        before: i64,
        limit: usize,
    ) -> Result<Vec<BotSearchResult>> {
        let trimmed = q.trim();
        let query_chars = trimmed.chars().count();
        if query_chars == 0 || query_chars > MAX_QUERY_CHARS {
            return Err("search query must be 1..=200 characters".into());
        }
        if before < 0 {
            return Err("invalid cursor".into());
        }
        let conv = conversation_id.map(str::trim).filter(|s| !s.is_empty());
        if conv.is_some_and(|c| c.len() > 256) {
            return Err("invalid conversation".into());
        }
        let effective_limit = if limit == 0 {
            DEFAULT_LIMIT
        } else {
            limit.clamp(1, MAX_LIMIT)
        };
        let needle_lower = trimmed.to_lowercase();

        let account = self.store.read(owner).await?;
        let mut seen = BTreeSet::new();
        let mut matches = Vec::new();

        for event in account.events.iter().rev() {
            consider_event(
                event.clone(),
                conv,
                before,
                &needle_lower,
                &mut seen,
                &mut matches,
            );
        }

        let mut through = if before > 0 {
            before.saturating_sub(1)
        } else {
            i64::MAX
        };
        let mut scanned = 0usize;
        while scanned < MAX_JOURNAL_SCAN && through > 0 {
            let batch = (MAX_JOURNAL_SCAN - scanned).min(JOURNAL_PAGE_SIZE) as i64;
            let rows = self
                .store
                .journal_rows(
                    owner,
                    JournalQuery {
                        category: "event".into(),
                        channel: conv.unwrap_or_default().into(),
                        item: String::new(),
                        after: i64::MIN,
                        through,
                        reverse: true,
                        limit: batch,
                        ..Default::default()
                    },
                )
                .await?;
            if rows.is_empty() {
                break;
            }
            scanned += rows.len();
            let mut min_seq = through;
            for row in &rows {
                min_seq = min_seq.min(row.seq);
                let event: BotEnvelope = serde_json::from_str(&row.body)
                    .map_err(|_| "corrupt journal record".to_owned())?;
                consider_event(event, conv, before, &needle_lower, &mut seen, &mut matches);
            }
            through = min_seq.saturating_sub(1);
            if rows.len() < batch as usize {
                break;
            }
            if matches.len() >= effective_limit {
                matches.sort_by(|a, b| {
                    b.seq
                        .cmp(&a.seq)
                        .then_with(|| a.message_id.cmp(&b.message_id))
                });
                if matches[effective_limit - 1].seq > through {
                    break;
                }
            }
        }

        matches.sort_by(|a, b| {
            b.seq
                .cmp(&a.seq)
                .then_with(|| a.message_id.cmp(&b.message_id))
        });
        matches.truncate(effective_limit);
        Ok(matches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_snippet_handles_cjk_unicode_case_folding_and_long_lines_safely() {
        let long_cjk = format!(
            "{}季度预算报告{}",
            "测试数据".repeat(30),
            "详细说明".repeat(30)
        );
        let snippet = extract_snippet(&long_cjk, "季度预算报告").unwrap();
        assert!(snippet.contains("季度预算报告"));
        assert!(snippet.starts_with("..."));
        assert!(snippet.ends_with("..."));
        assert!(snippet.chars().count() <= SNIPPET_MAX_CHARS + 6);

        // Turkish dotted capital I expands on `.to_lowercase()`, which breaks naive byte slicing.
        let turkish = format!("{}İSTANBUL_TARGET{}", "前缀".repeat(25), "后缀".repeat(25));
        let t_snip = extract_snippet(&turkish, &"İSTANBUL_TARGET".to_lowercase()).unwrap();
        assert!(t_snip.contains("İSTANBUL_TARGET"));

        // Newlines collapse to spaces and non-matching text returns None.
        let multiline = "Line one\nTarget Match\r\nLine three";
        let m_snip = extract_snippet(multiline, "target match").unwrap();
        assert_eq!(m_snip, "Line one Target Match  Line three");
        assert!(extract_snippet("nothing here", "missing").is_none());
    }
}
