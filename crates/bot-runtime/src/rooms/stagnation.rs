//! Hard-signal stagnation guard for Bot-to-Bot room relay chains.
use super::super::*;
use sha2::{Digest, Sha256};

pub(crate) const STAGNATION_THRESHOLD: u32 = 3;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RoomStagnation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_signature: Option<String>,
    #[serde(default)]
    pub last_empty: bool,
    pub streak: u32,
}

fn normalized_summary(text: &str) -> String {
    let collapsed = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    clip(&collapsed, 512)
}

fn is_executed_mutating_tool(row: &Value) -> bool {
    row.get("action").is_none()
        && row.get("call_id").is_some()
        && row.get("denied").is_none()
        && matches!(
            row["tool"].as_str(),
            Some("write" | "edit" | "patch" | "bash")
        )
}

fn workspace_change_digest(j: &Job) -> String {
    let mut hasher = Sha256::new();
    let mut has_change = false;
    if let Some(changes) = &j.task.changes {
        let mut sorted: Vec<&BotFileChange> = changes.iter().collect();
        sorted.sort_by(|a, b| a.path.cmp(&b.path));
        for ch in sorted {
            has_change = true;
            hasher.update(b"change:");
            hasher.update(ch.path.as_bytes());
            hasher.update(b"\0");
            hasher.update(ch.status.as_bytes());
            hasher.update(b"\0");
            if let Some(ver) = &ch.version {
                hasher.update(ver.as_bytes());
            }
            hasher.update(b"\0");
            hasher.update(ch.content.as_bytes());
            hasher.update(b"\n");
        }
    }
    let executed_mutating: Vec<&str> = j
        .audit
        .iter()
        .filter(|row| is_executed_mutating_tool(row))
        .filter_map(|row| row["tool"].as_str())
        .collect();
    if !executed_mutating.is_empty() {
        for (path, obs) in &j.observations {
            has_change = true;
            hasher.update(b"obs:");
            hasher.update(path.as_bytes());
            hasher.update(b"\0");
            if let Some(ver) = obs.get("version").and_then(Value::as_str) {
                hasher.update(ver.as_bytes());
            } else {
                hasher.update(obs.to_string().as_bytes());
            }
            hasher.update(b"\n");
        }
        for tool_name in executed_mutating {
            has_change = true;
            hasher.update(b"tool:");
            hasher.update(tool_name.as_bytes());
            hasher.update(b"\n");
        }
    }
    if !has_change {
        return "no_changes".into();
    }
    format!("{:x}", hasher.finalize())
}

pub(super) fn progress_signature(j: &Job, state: BotState, text: &str) -> (String, bool) {
    let ws = workspace_change_digest(j);
    let summary = normalized_summary(text);
    let err_code = j
        .task
        .failure
        .as_ref()
        .map(|f| f.code.as_str())
        .unwrap_or_default();
    let empty = ws == "no_changes" && summary.is_empty();
    let raw = format!("{ws}\n{state:?}\n{err_code}\n{summary}");
    let sig = format!("{:x}", Sha256::digest(raw.as_bytes()));
    (sig, empty)
}

impl Account {
    pub(crate) fn clear_room_stagnation(&mut self, room_id: &str) {
        self.room_stagnation.remove(room_id);
        if let Some(room) = self.rooms.get_mut(room_id) {
            if room.idle_paused.take().is_some() || room.idle_pause_reason.take().is_some() {
                room.version += 1;
            }
        }
    }

    pub(crate) fn ensure_room_not_paused(&self, room_id: &str) -> Result<()> {
        if self
            .rooms
            .get(room_id)
            .is_some_and(|r| r.idle_paused == Some(true))
        {
            return Err(
                "Room is paused due to stagnation. Send a message or resume the room to continue."
                    .into(),
            );
        }
        Ok(())
    }

    pub(crate) fn ensure_room_not_paused_for_job(&self, j: &Job) -> Result<()> {
        if let Some(room_id) = j.task.conversation_id.strip_prefix("room:") {
            self.ensure_room_not_paused(room_id)?;
        }
        Ok(())
    }

    /// Record deterministic progress signature for a completed/failed Bot-to-Bot room relay.
    /// Returns true if this relay tripped the stagnation pause.
    pub(super) fn record_room_stagnation(&mut self, j: &Job, state: BotState, text: &str) -> bool {
        let Some(room_id) = j.task.conversation_id.strip_prefix("room:") else {
            return false;
        };
        if !(j.depth > 0 || j.room_post_request) || state == BotState::Cancelled {
            return false;
        }
        if !self
            .rooms
            .get(room_id)
            .is_some_and(|r| !r.archived && r.idle_paused != Some(true))
        {
            return false;
        }
        let (sig, empty) = progress_signature(j, state, text);
        let tracker = self.room_stagnation.entry(room_id.to_owned()).or_default();
        let consecutive = if empty {
            tracker.last_empty
        } else {
            !tracker.last_empty && tracker.last_signature.as_deref() == Some(sig.as_str())
        };
        if consecutive {
            tracker.streak = tracker.streak.saturating_add(1);
        } else {
            tracker.streak = 1;
        }
        tracker.last_empty = empty;
        tracker.last_signature = Some(sig);
        if tracker.streak < STAGNATION_THRESHOLD {
            return false;
        }
        let reason = format!(
            "Paused after {STAGNATION_THRESHOLD} consecutive Bot-to-Bot relays without progress."
        );
        if let Some(room) = self.rooms.get_mut(room_id) {
            room.idle_paused = Some(true);
            room.idle_pause_reason = Some(reason.clone());
            room.version += 1;
        }
        let conv = format!("room:{room_id}");
        let msg_id = id();
        let seq = self.tick();
        self.events.push(BotEnvelope {
            version: VERSION.into(),
            message_id: msg_id.clone(),
            kind: BotKind::Message,
            from: "system".into(),
            to: "user".into(),
            conversation_id: conv.clone(),
            request_id: j.task.request_id.clone(),
            task_id: msg_id.clone(),
            parent_task_id: None,
            root_task_id: msg_id,
            delegation_id: None,
            reply_to: None,
            payload: BotPayload {
                text: format!("{reason} Send a message or click Resume to continue."),
                ..Default::default()
            },
            visible: Some(true),
            audience: Some(BotAudience::User),
            room_mode: Some(BotRoomMessageKind::Visible),
            seq,
            created_at: now(),
            ..Default::default()
        });
        // Halt active automatic relay chains inside this room immediately.
        let active_in_room: Vec<String> = self
            .jobs
            .values()
            .filter(|other| {
                other.task.conversation_id == conv
                    && other.task.task_id != j.task.task_id
                    && !other.task.state.terminal()
            })
            .map(|other| other.task.task_id.clone())
            .collect();
        for tid in active_in_room {
            if let Some(job) = self.jobs.get_mut(&tid) {
                job.room_round_queue.clear();
            }
            self.cancel(&tid);
        }
        true
    }
}
