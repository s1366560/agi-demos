//! Lossless, scoped storage for oversized textual tool output. Only bounded
//! previews and pages leave the store through these helpers.

use std::sync::Arc;

use async_trait::async_trait;

use crate::ports::{CoreError, CoreResult};

pub const MAX_BLOB_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_INLINE_BYTES: usize = 32 * 1024;
pub const MAX_PREVIEW_BYTES: usize = 2048;
const MAX_PREVIEW_HEAD_LINES: usize = 80;
const MAX_PREVIEW_TAIL_LINES: usize = 40;
pub const MAX_PAGE_BYTES: usize = 4096;
pub const MAX_PAGE_LINES: usize = 100;
pub const MAX_MATCHES: usize = 32;
pub(super) const MAX_PATTERN_BYTES: usize = 256;
const MAX_SNIPPET_BYTES: usize = 256;

#[async_trait]
pub trait SpillStorePort: Send + Sync {
    /// A trusted host binds authorization before providing a store. A duplicate
    /// ID may succeed only for the exact same bytes in the same session.
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()>;
    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>>;

    /// Optionally return a tenant-scoped view of this spill store for multi-tenant
    /// Cloud deployments (e.g. `S3SpillStore` binding a per-tenant object key namespace).
    /// Returns `Ok(None)` for single-tenant stores so callers fall back to `self`.
    fn scoped_for_tenant(&self, _tenant_id: &str) -> CoreResult<Option<Arc<dyn SpillStorePort>>> {
        Ok(None)
    }

    /// Delete all persisted spill blobs belonging to `session_id` in this store's
    /// active namespace, returning the number of removed objects/rows.
    async fn delete_session_spills(&self, _session_id: &str) -> CoreResult<usize> {
        Ok(0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ToolText {
    Inline(String),
    Spilled {
        spill_id: String,
        total_bytes: usize,
        head: String,
        tail: String,
        omitted_bytes: usize,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillPage {
    pub text: String,
    pub next_byte: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillMatch {
    pub byte_offset: usize,
    pub snippet: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillSearch {
    pub matches: Vec<SpillMatch>,
    pub next_byte: Option<usize>,
}

fn floor_boundary(content: &str, mut byte: usize) -> usize {
    byte = byte.min(content.len());
    while !content.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

fn ceil_boundary(content: &str, mut byte: usize) -> usize {
    byte = byte.min(content.len());
    while !content.is_char_boundary(byte) {
        byte += 1;
    }
    byte
}

fn is_key(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

pub fn validate_spill_key(session_id: &str, spill_id: &str) -> CoreResult<()> {
    if !is_key(session_id) || !is_key(spill_id) {
        return Err(CoreError::Tool("invalid spill identity".into()));
    }
    Ok(())
}

pub async fn spill_if_needed(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    content: &str,
    inline_bytes: usize,
) -> CoreResult<ToolText> {
    if content.len() <= inline_bytes.min(MAX_INLINE_BYTES) {
        return Ok(ToolText::Inline(content.into()));
    }
    validate_spill_key(session_id, spill_id)?;
    if content.len() > MAX_BLOB_BYTES {
        return Err(CoreError::Tool(
            "spill text exceeds storage byte limit".into(),
        ));
    }
    store.save(session_id, spill_id, content).await?;
    // Leave at least one byte in the omitted middle. Neither a long line nor
    // a multibyte character can bypass the combined head/tail byte cap.
    let half = (MAX_PREVIEW_BYTES / 2).min((content.len() - 1) / 2);
    let head_line_end = content
        .match_indices('\n')
        .nth(MAX_PREVIEW_HEAD_LINES - 1)
        .map_or(content.len(), |(index, _)| index + 1);
    let tail_line_start = content
        .strip_suffix('\n')
        .unwrap_or(content)
        .rmatch_indices('\n')
        .nth(MAX_PREVIEW_TAIL_LINES - 1)
        .map_or(0, |(index, _)| index + 1);
    let head_end = floor_boundary(content, half.min(head_line_end));
    let tail_start = ceil_boundary(content, (content.len() - half).max(tail_line_start));
    Ok(ToolText::Spilled {
        spill_id: spill_id.into(),
        total_bytes: content.len(),
        head: content[..head_end].into(),
        tail: content[tail_start..].into(),
        omitted_bytes: tail_start - head_end,
    })
}

async fn load_at(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    start_byte: usize,
) -> CoreResult<Arc<str>> {
    validate_spill_key(session_id, spill_id)?;
    let content = store
        .load(session_id, spill_id)
        .await?
        .ok_or(CoreError::NotFound)?;
    if content.len() > MAX_BLOB_BYTES {
        return Err(CoreError::Storage("stored spill exceeds byte limit".into()));
    }
    if !content.is_char_boundary(start_byte) {
        return Err(CoreError::Tool(
            "spill cursor is not a valid UTF-8 byte boundary".into(),
        ));
    }
    Ok(content)
}

/// Read UTF-8 bytes with a line cap. Use the returned byte cursor to resume
/// within a line as well as at a newline, without dropping delimiters.
pub async fn spill_read(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    start_byte: usize,
    max_bytes: usize,
    max_lines: usize,
) -> CoreResult<SpillPage> {
    if !(4..=MAX_PAGE_BYTES).contains(&max_bytes) || !(1..=MAX_PAGE_LINES).contains(&max_lines) {
        return Err(CoreError::Tool("spill page limits out of bounds".into()));
    }
    let content = load_at(store, session_id, spill_id, start_byte).await?;
    let end_byte = floor_boundary(&content, start_byte.saturating_add(max_bytes));
    let available = &content[start_byte..end_byte];
    let body_len: usize = available
        .split_inclusive('\n')
        .take(max_lines)
        .map(str::len)
        .sum();
    let next = start_byte + body_len;
    Ok(SpillPage {
        text: available[..body_len].into(),
        next_byte: (next < content.len()).then_some(next),
    })
}

/// Literal case-sensitive search. Snippets are bounded UTF-8, and the next
/// cursor points at the first not-yet-returned non-overlapping match.
pub async fn spill_find(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    start_byte: usize,
    pattern: &str,
    max_matches: usize,
) -> CoreResult<SpillSearch> {
    if pattern.is_empty()
        || pattern.len() > MAX_PATTERN_BYTES
        || !(1..=MAX_MATCHES).contains(&max_matches)
    {
        return Err(CoreError::Tool("spill search limits out of bounds".into()));
    }
    let content = load_at(store, session_id, spill_id, start_byte).await?;
    let mut found = content[start_byte..].match_indices(pattern);
    let mut matches = Vec::with_capacity(max_matches);
    for (relative, _) in found.by_ref().take(max_matches) {
        let byte_offset = start_byte + relative;
        let before = (MAX_SNIPPET_BYTES - pattern.len()).min(48);
        let begin = ceil_boundary(&content, byte_offset.saturating_sub(before));
        let end = floor_boundary(&content, begin.saturating_add(MAX_SNIPPET_BYTES));
        matches.push(SpillMatch {
            byte_offset,
            snippet: content[begin..end].into(),
        });
    }
    Ok(SpillSearch {
        matches,
        next_byte: found.next().map(|(relative, _)| start_byte + relative),
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillLinePage {
    pub text: String,
    pub start_line: usize,
    pub end_line: usize,
    pub total_lines: usize,
    pub truncated_by_bytes: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct SpillLineMatch {
    pub line_number: usize,
    pub excerpt: String,
}

/// Line-oriented bounded read matching ADR-0015 `spill_read(offset_line, limit_lines)`.
pub async fn spill_read_lines(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    offset_line: usize,
    limit_lines: usize,
) -> CoreResult<SpillLinePage> {
    if !(1..=MAX_PAGE_LINES).contains(&limit_lines) {
        return Err(CoreError::Tool("spill line limit out of bounds".into()));
    }
    let content = load_at(store, session_id, spill_id, 0).await?;
    let lines: Vec<&str> = content.split_inclusive('\n').collect();
    let total_lines = lines.len();
    let start_idx = offset_line.min(total_lines);
    let mut out = String::new();
    let mut taken = 0usize;
    let mut truncated_by_bytes = false;
    for line in lines.iter().skip(start_idx).take(limit_lines) {
        if out.len() + line.len() > MAX_PAGE_BYTES {
            if out.is_empty() {
                let end = floor_boundary(line, MAX_PAGE_BYTES);
                out.push_str(&line[..end]);
                taken += 1;
            }
            truncated_by_bytes = true;
            break;
        }
        out.push_str(line);
        taken += 1;
    }
    Ok(SpillLinePage {
        text: out,
        start_line: start_idx,
        end_line: start_idx + taken,
        total_lines,
        truncated_by_bytes,
    })
}

/// Line-oriented literal grep with surrounding context lines (ADR-0015).
pub async fn spill_grep_lines(
    store: &dyn SpillStorePort,
    session_id: &str,
    spill_id: &str,
    pattern: &str,
    context_lines: usize,
    max_matches: usize,
) -> CoreResult<Vec<SpillLineMatch>> {
    if pattern.is_empty()
        || pattern.len() > MAX_PATTERN_BYTES
        || !(1..=MAX_MATCHES).contains(&max_matches)
        || context_lines > 8
    {
        return Err(CoreError::Tool("spill grep limits out of bounds".into()));
    }
    let content = load_at(store, session_id, spill_id, 0).await?;
    let lines: Vec<&str> = content.lines().collect();
    let mut out = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        if line.contains(pattern) {
            let from = idx.saturating_sub(context_lines);
            let to = (idx + context_lines + 1).min(lines.len());
            let mut excerpt = lines[from..to].join("\n");
            if excerpt.len() > MAX_SNIPPET_BYTES * 2 {
                let end = floor_boundary(&excerpt, MAX_SNIPPET_BYTES * 2);
                excerpt.truncate(end);
            }
            out.push(SpillLineMatch {
                line_number: idx + 1,
                excerpt,
            });
            if out.len() >= max_matches {
                break;
            }
        }
    }
    Ok(out)
}
