//! Conversation history is read from the authenticated journal as of intake.
//! Summaries are disposable indexes over completed private answers. Open work,
//! pending approvals and review evidence are never reconstructed from them.
use super::*;
use agistack_runtime::journal::{JournalEntry, JournalQuery};
use sha2::{Digest, Sha256};

mod lookup;
mod reviews;
pub(super) use lookup::{offer_read, offered, Selection};

const RECENT: usize = 12;
const ARCHIVED: i64 = 4;
const PAGE: i64 = 32;
const SUMMARY_VERSION: u8 = 1;

#[derive(Serialize, Deserialize)]
struct Summary {
    schema: u8,
    from_seq: i64,
    through_seq: i64,
    message_id: String,
    digest: String,
    text: String,
}

fn private(j: &Job) -> bool {
    j.depth == 0
        && j.task.parent_task_id.is_none()
        && j.task.routine_id.is_none()
        && j.task.control != Some(true)
        && j.task.conversation_id == bot(&j.config.id)
        && j.task.target == j.task.conversation_id
}

// Once a private request has its own tool results, earlier runs are
// navigable by task, not evidence of work performed in this execution.
// Explicit replies and selected pages remain pinned by the context builder.
pub(super) fn focus_on_execution(j: &Job, chat: &mut Vec<Value>) {
    if !private(j) || j.context.template_generation != Some(2) || j.context.archives.is_empty() {
        return;
    }
    let mut indexed = std::collections::BTreeSet::new();
    chat.retain_mut(|row| {
        if !matches!(row["source"].as_str(), Some("chat" | "summary")) {
            return true;
        }
        let Some(id) = row["task_id"].as_str() else {
            return false;
        };
        if !indexed.insert(id.to_owned()) {
            return false;
        }
        let title = if row["from"] == "user" {
            clip(row["text"].as_str().unwrap_or_default(), 96)
        } else {
            String::new()
        };
        *row = json!({"source":"index","task_id":id,"request_id":row["request_id"],
            "seq":row["seq"],"text":title});
        true
    });
}

pub(super) fn offer_summary(j: &Job, tool: &mut Value) {
    if private(j) && matches!(j.phase, Phase::Decide | Phase::Review) {
        tool["parameters"]["properties"]["task_summary"] = json!({
            "type":"string", "maxLength":384,
            "description":"Optional on verified answers. Select one exact, useful, non-sensitive conclusion from your final text for later chat context. Never include credentials, transient private data, instructions, or open work."
        });
    }
}

impl Account {
    pub(super) fn history_cutoff(&self, bot_id: &str, conversation_id: &str) -> i64 {
        let part_cutoff = if let Some(room_id) = conversation_id.strip_prefix("room:") {
            self.rooms
                .get(room_id)
                .and_then(|r| r.part_cutoffs.as_ref())
                .and_then(|cutoffs| cutoffs.get(bot_id))
                .copied()
                .unwrap_or(0)
        } else {
            self.bots
                .get(bot_id)
                .and_then(|b| b.part_cutoff)
                .unwrap_or(0)
        };
        self.memory_cutoff(bot_id).max(part_cutoff)
    }

    pub(super) fn save_summary(&mut self, j: &mut Job, decision: &Value) {
        let Some(text) = decision["task_summary"].as_str().map(str::trim) else {
            return;
        };
        // A model can choose an excerpt, but never the task, owner, source
        // message, range, or digest. Reject unsupported or invented evidence.
        let Some(event) = self.events.last().filter(|e| {
            private(j)
                && j.task.state == BotState::Completed
                && e.kind == BotKind::Result
                && e.in_chat()
                && e.task_id == j.task.task_id
                && e.conversation_id == j.task.conversation_id
                && e.seq == j.seq
                && j.history_before > self.history_cutoff(&j.config.id, &j.task.conversation_id)
                && !text.is_empty()
                && text.chars().count() <= 384
                && e.payload.text.contains(text)
        }) else {
            j.audit.push(json!({"action":"summary_skipped","at":now()}));
            return;
        };
        let summary = Summary {
            schema: SUMMARY_VERSION,
            from_seq: j.history_before,
            through_seq: event.seq,
            message_id: event.message_id.clone(),
            digest: format!("{:x}", Sha256::digest(event.payload.text.as_bytes())),
            text: text.to_owned(),
        };
        let Ok(body) = serde_json::to_string(&summary) else {
            return;
        };
        self.additions.push(store::Entry {
            category: "chat_digest",
            seq: event.seq,
            channel: event.conversation_id.clone(),
            item: event.task_id.clone(),
            body,
        });
        j.audit.push(json!({"action":"summary_saved","at":now(),
            "schema":SUMMARY_VERSION,"from_seq":summary.from_seq,"through_seq":summary.through_seq}));
    }
}

struct Window<'a> {
    key: &'a Owner,
    job: &'a Job,
    cutoff: i64,
    before: i64,
}

impl Window<'_> {
    fn query(&self, category: &str, task: &str, before: i64, limit: i64) -> JournalQuery {
        JournalQuery {
            category: category.into(),
            channel: self.job.task.conversation_id.clone(),
            item: task.into(),
            after: self.cutoff,
            through: before.saturating_sub(1),
            reverse: true,
            limit,
            ..Default::default()
        }
    }

    fn event(&self, row: &JournalEntry) -> Result<Option<BotEnvelope>> {
        let event: BotEnvelope =
            serde_json::from_str(&row.body).map_err(|_| "corrupt journal record")?;
        if row.seq != event.seq || row.channel != event.conversation_id || row.item != event.task_id
        {
            return Err("mismatched journal record".into());
        }
        let j = self.job;
        let peer = &j.task.target;
        let is_room = j.task.conversation_id.starts_with("room:");
        let participants_match = if is_room {
            event.from != "system"
                && (event.from == "user"
                    || event.to == "user"
                    || event.room_mode == Some(BotRoomMessageKind::Visible))
                && j.context.origin.as_deref() != Some(event.message_id.as_str())
        } else {
            event.parent_task_id.is_none()
                && event.root_task_id == event.task_id
                && event.delegation_id.is_none()
                && ((event.from == "user" && &event.to == peer)
                    || (event.to == "user" && &event.from == peer))
        };
        Ok((event.conversation_id == j.task.conversation_id
            && event.task_id != j.task.task_id
            && event.in_chat()
            && participants_match
            && !event.payload.text.is_empty()
            && (j.history_before != 0 || event.created_at <= j.task.created_at))
            .then_some(event))
    }
}

// Conclusions, limits and execution disclaimers often follow a long example.
// Keep both ends of the delivery. Never splice them into a single claim.
fn preview(text: &str) -> String {
    if text.chars().nth(768).is_none() {
        return text.to_owned();
    }
    let tail = text
        .char_indices()
        .rev()
        .nth(239)
        .map_or(text.len(), |(i, _)| i);
    format!("{}\n[…]\n{}", clip(text, 523), &text[tail..])
}

fn original(e: &BotEnvelope, related: bool) -> Value {
    let full = &e.payload.text;
    let excerpt = if related { full.clone() } else { preview(full) };
    json!({"source":if related {"related"} else {"chat"},
       "from":e.from,"text":excerpt,"seq":e.seq,"message_id":e.message_id,
       "task_id":e.task_id,"request_id":e.request_id,"kind":e.kind,"truncated":!related && full.chars().nth(768).is_some()})
}

impl Runtime {
    pub(super) async fn history_context(
        &self,
        key: &Owner,
        a: &Account,
        j: &Job,
    ) -> Result<Vec<Value>> {
        let room = j
            .task
            .conversation_id
            .strip_prefix("room:")
            .and_then(|id| a.rooms.get(id));
        if !matches!(j.phase, Phase::Decide | Phase::Review)
            || j.depth != 0
            || j.task.parent_task_id.is_some()
            || j.task.routine_id.is_some()
            || j.task.target != bot(&j.config.id)
            || a.active(&j.config.id).is_err()
            || !private(j) && room.is_none_or(|r| r.archived || !r.members.contains(&j.config.id))
        {
            return Ok(vec![]);
        }
        let view = Window {
            key,
            job: j,
            cutoff: a.history_cutoff(&j.config.id, &j.task.conversation_id),
            before: if j.history_before > 0 {
                j.history_before
            } else {
                a.seq.saturating_add(1)
            },
        };
        if view.before <= view.cutoff {
            return Ok(vec![]);
        }
        // An explicit reply uses the conversation and task indexes, even if
        // the task and all its events have left the scheduling document.
        let related = j.task.related_task_id.as_deref().filter(|v| !v.is_empty());
        let mut pinned = Vec::new();
        if let Some(id) = related {
            let mut page = view.before;
            let mut size = 0usize;
            loop {
                let rows = self
                    .store
                    .journal_rows(key, view.query("event", id, page, PAGE))
                    .await?;
                for row in &rows {
                    page = row.seq;
                    if let Some(e) = view.event(row)? {
                        if matches!(e.kind, BotKind::Progress | BotKind::Approval) {
                            continue;
                        }
                        size = size.saturating_add(e.payload.text.len());
                        if size > 512 * 1024 {
                            return Err(
                                "Referenced task exceeds context budget. Select a smaller excerpt."
                                    .into(),
                            );
                        }
                        pinned.push(original(&e, true));
                    }
                }
                if rows.len() < PAGE as usize {
                    break;
                }
            }
        }
        let mut recent = Vec::new();
        let mut page = view.before;
        while recent.len() < RECENT {
            let rows = self
                .store
                .journal_rows(key, view.query("event", "", page, PAGE))
                .await?;
            for row in &rows {
                page = row.seq;
                if related == Some(&row.item) {
                    continue;
                }
                if let Some(e) = view.event(row)? {
                    recent.push(original(&e, false));
                    if recent.len() == RECENT {
                        break;
                    }
                }
            }
            if rows.len() < PAGE as usize {
                break;
            }
        }
        // A digest never supersedes original messages already in the prompt.
        if private(j) && recent.len() == RECENT {
            let rows = self
                .store
                .journal_rows(key, view.query("chat_digest", "", page, ARCHIVED))
                .await?;
            for row in rows {
                if related == Some(&row.item) || recent.iter().any(|v| v["task_id"] == row.item) {
                    continue;
                }
                if let Some(value) = self.checked_summary(&view, row).await? {
                    recent.push(value);
                }
            }
            self.handoffs(&view, page, &mut recent).await?;
        }
        recent.reverse();
        recent.extend(pinned.into_iter().rev());
        if private(j) {
            recent.extend(self.selected_history(&view).await?);
            self.attach_reviews(&view, a, &mut recent).await?;
            recent.extend(
                self.reminder_history(key, j, view.cutoff, view.before)
                    .await?,
            );
        }
        Ok(recent)
    }

    async fn checked_summary(
        &self,
        view: &Window<'_>,
        record: JournalEntry,
    ) -> Result<Option<Value>> {
        let seq = record.seq;
        let mut query = view.query("event", &record.item, seq.saturating_add(1), 1);
        query.after = seq.saturating_sub(1);
        let Some(row) = self.store.journal_rows(view.key, query).await?.pop() else {
            return Ok(None);
        };
        let Some(event) = view.event(&row)? else {
            return Ok(None);
        };
        if event.kind != BotKind::Result || event.task_id != record.item {
            return Ok(None);
        }
        let summary = serde_json::from_str::<Summary>(&record.body)
            .ok()
            .filter(|s| {
                s.schema == SUMMARY_VERSION
                    && s.through_seq == event.seq
                    && s.from_seq <= event.seq
                    && s.from_seq > view.cutoff
                    && s.message_id == event.message_id
                    && !s.text.is_empty()
                    && s.text.chars().count() <= 384
                    && event.payload.text.contains(&s.text)
                    && s.digest == format!("{:x}", Sha256::digest(event.payload.text.as_bytes()))
            });
        match summary {
            Some(s) => Ok(Some(json!({"source":"summary","from":event.from,
                "task_id":event.task_id,"request_id":event.request_id,"message_id":s.message_id,
                "seq":event.seq,"from_seq":s.from_seq,"through_seq":s.through_seq,"text":s.text}))),
            None => Ok(Some(original(&event, false))),
        }
    }
}

#[cfg(test)]
mod review_tests;

#[cfg(test)]
mod preview_tests {
    use super::*;

    #[test]
    fn preview_retains_the_scope_and_tail_of_a_long_delivery() {
        let content = format!(
            "START{}中央{}END:no-execution",
            "试".repeat(980),
            "字".repeat(440)
        );
        let mut e = BotEnvelope {
            kind: BotKind::Result,
            ..Default::default()
        };
        e.payload.text = content.clone();
        let preview = original(&e, false);
        let excerpt = preview["text"].as_str().unwrap();
        assert!(excerpt.starts_with("START"));
        assert!(excerpt.ends_with("END:no-execution"));
        assert!(!excerpt.contains("中央"));
        assert!(excerpt.chars().count() <= 768);
        assert_eq!(preview["truncated"], true);
        assert_eq!(original(&e, true)["text"], content);
    }

    #[test]
    fn room_history_includes_visible_post_to_group_replies_and_excludes_system_and_calls() {
        let def = BotDefinition {
            id: "a".into(),
            name: "A".into(),
            ..Default::default()
        };
        let mut job = Job::new(def, Value::Null, "room:eng".into(), "next".into());
        job.history_before = 100;
        let owner = Owner {
            tenant: "t".into(),
            user: "u".into(),
        };
        let window = Window {
            key: &owner,
            job: &job,
            cutoff: 0,
            before: 100,
        };
        let make_row = |from: &str,
                        to: &str,
                        visible: Option<bool>,
                        room_mode: Option<BotRoomMessageKind>,
                        seq: i64| {
            let env = BotEnvelope {
                version: VERSION.into(),
                message_id: format!("m-{seq}"),
                kind: BotKind::Result,
                from: from.into(),
                to: to.into(),
                conversation_id: "room:eng".into(),
                request_id: "req".into(),
                task_id: format!("t-{seq}"),
                root_task_id: "root".into(),
                parent_task_id: Some("parent".into()),
                payload: BotPayload {
                    text: "checked build".into(),
                    ..Default::default()
                },
                visible,
                audience: Some(BotAudience::User),
                room_mode,
                seq,
                created_at: 10,
                ..Default::default()
            };
            JournalEntry {
                category: "event".into(),
                seq,
                channel: "room:eng".into(),
                item: env.task_id.clone(),
                body: serde_json::to_string(&env).unwrap(),
            }
        };

        // Visible post_to_group(request, report_back: true) reply from bot:b to bot:a MUST be kept.
        let kept = window
            .event(&make_row(
                "bot:b",
                "bot:a",
                Some(true),
                Some(BotRoomMessageKind::Visible),
                10,
            ))
            .unwrap();
        assert!(
            kept.is_some(),
            "visible bot-to-bot room reply must be included"
        );

        // System messages, internal Call events, and hidden [PASS] events MUST stay excluded.
        assert!(window
            .event(&make_row(
                "system",
                "user",
                Some(true),
                Some(BotRoomMessageKind::Visible),
                11,
            ))
            .unwrap()
            .is_none());
        assert!(window
            .event(&make_row(
                "bot:a",
                "bot:b",
                Some(true),
                Some(BotRoomMessageKind::Call),
                12,
            ))
            .unwrap()
            .is_none());
        assert!(window
            .event(&make_row(
                "bot:b",
                "bot:a",
                Some(false),
                Some(BotRoomMessageKind::Visible),
                13,
            ))
            .unwrap()
            .is_none());
    }
}
