//! Hard-signal stagnation circuit-breaker trigger and Agent-First verdict for Bot-to-Bot room relays.
use super::super::*;
use sha2::{Digest, Sha256};

pub(crate) const STAGNATION_THRESHOLD: u32 = 3;
const STAGNATION_TOOL_NAME: &str = "bot_stagnation_verdict";
const STAGNATION_REVIEW_TIMEOUT_MS: i64 = 25_000;
const MAX_STAGNATION_SAMPLES: usize = 6;
const MAX_ACTIVE_JOBS_IN_PROMPT: usize = 16;

const STAGNATION_SYSTEM: &str = "You are reviewing a group room after repeated Bot-to-Bot relays tripped a deterministic circuit breaker. \
Call bot_stagnation_verdict exactly once. \
Choose verdict=\"pause_room\" ONLY when the relays show a genuine unproductive loop or deadlock with no meaningful progress. \
Choose verdict=\"continue\" when matching summaries or unchanged files reflect legitimate polling, waiting on concurrent active jobs, distinct non-file analysis, or productive coordination. \
Provide a brief, factual reason referencing the relay summaries and active room work. Never write plain chat text.";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct StagnationSample {
    pub bot_id: String,
    pub task_id: String,
    pub state: BotState,
    pub summary: String,
    pub has_workspace_changes: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_code: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RoomStagnation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_signature: Option<String>,
    #[serde(default)]
    pub last_empty: bool,
    pub streak: u32,
    #[serde(default)]
    pub review_pending: bool,
    #[serde(default)]
    pub review_in_flight: bool,
    #[serde(default)]
    pub review_epoch: u64,
    #[serde(default)]
    pub review_deadline: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub review_auth: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_relays: Vec<StagnationSample>,
}

pub(crate) struct StagnationReviewClaim {
    pub(crate) auth: Value,
    claim_id: String,
    epoch: u64,
    streak: u32,
    room_name: String,
    reviewer: BotDefinition,
    recent_relays: Vec<StagnationSample>,
    active_jobs: Vec<Value>,
    trigger_task_id: Option<String>,
    trigger_request_id: Option<String>,
}

pub(crate) enum StagnationOutcome {
    PauseRoom(String),
    Continue(String),
    Unavailable(String),
}

fn stagnation_verdict_contract() -> Value {
    json!({
        "name": STAGNATION_TOOL_NAME,
        "description": "Judge whether repeated Bot-to-Bot room relays are genuinely stagnant or legitimately progressing.",
        "parameters": {
            "type": "object",
            "required": ["verdict", "reason"],
            "properties": {
                "verdict": {
                    "type": "string",
                    "enum": ["continue", "pause_room"]
                },
                "reason": {
                    "type": "string",
                    "description": "Brief factual justification referencing recent relays and active room jobs."
                }
            }
        }
    })
}

fn extract_stagnation_verdict(response: &Value) -> Result<StagnationOutcome> {
    if response
        .get("tool")
        .and_then(Value::as_str)
        .is_some_and(|t| t != STAGNATION_TOOL_NAME)
        || response
            .get("tool_name")
            .and_then(Value::as_str)
            .is_some_and(|t| t != STAGNATION_TOOL_NAME)
    {
        return Err("stagnation review model returned unexpected tool".into());
    }
    let args = response
        .get("arguments")
        .and_then(Value::as_object)
        .ok_or_else(|| "stagnation review model omitted bot_stagnation_verdict".to_owned())?;
    if args.contains_key("action") || args.contains_key("tool") {
        return Err("stagnation review model returned unexpected arguments".into());
    }
    let verdict = args
        .get("verdict")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| "stagnation review model omitted verdict".to_owned())?;
    let reason = args
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clip(s, 280))
        .ok_or_else(|| "stagnation review model omitted reason".to_owned())?;
    match verdict {
        "pause_room" => Ok(StagnationOutcome::PauseRoom(reason)),
        "continue" => Ok(StagnationOutcome::Continue(reason)),
        _ => Err("stagnation review model returned unsupported verdict".into()),
    }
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

    pub(crate) fn has_pending_stagnation_review(&self, room_id: &str) -> bool {
        self.room_stagnation
            .get(room_id)
            .is_some_and(|t| t.review_pending && !t.review_in_flight)
    }

    pub(crate) fn room_stagnation_review_blocks(&self, j: &Job, now_ms: i64) -> bool {
        if j.stopping() {
            return false;
        }
        let Some(room_id) = j.task.conversation_id.strip_prefix("room:") else {
            return false;
        };
        self.room_stagnation
            .get(room_id)
            .is_some_and(|t| (t.review_pending || t.review_in_flight) && now_ms < t.review_deadline)
    }

    fn select_stagnation_reviewer(&self, room: &BotRoom) -> Option<BotDefinition> {
        let eligible = |bot_id: &str| {
            self.bots
                .get(bot_id)
                .filter(|b| !b.archived && !b.disabled && b.private != Some(true))
                .cloned()
        };
        if let Some(host) = eligible(&room.host_id) {
            return Some(host);
        }
        if let Some(main) = self
            .bots
            .values()
            .find(|b| {
                b.is_main == Some(true) && !b.archived && !b.disabled && b.private != Some(true)
            })
            .cloned()
        {
            return Some(main);
        }
        room.members.iter().find_map(|id| eligible(id))
    }

    /// Record deterministic progress signature for a completed/failed Bot-to-Bot room relay.
    /// Trips the circuit-breaker flag when streak reaches STAGNATION_THRESHOLD, deferring the
    /// pause/cancel decision to an audited structured agent verdict (`judge_room_stagnation`).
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
        let ws = workspace_change_digest(j);
        let (sig, empty) = progress_signature(j, state, text);
        let err_code = j
            .task
            .failure
            .as_ref()
            .map(|f| f.code.clone())
            .unwrap_or_default();
        let sample = StagnationSample {
            bot_id: j.task.bot_id.clone(),
            task_id: j.task.task_id.clone(),
            state,
            summary: clip(&normalized_summary(text), 240),
            has_workspace_changes: ws != "no_changes",
            error_code: err_code,
        };
        let tracker = self.room_stagnation.entry(room_id.to_owned()).or_default();
        tracker.recent_relays.push(sample);
        if tracker.recent_relays.len() > MAX_STAGNATION_SAMPLES {
            let drop_n = tracker.recent_relays.len() - MAX_STAGNATION_SAMPLES;
            tracker.recent_relays.drain(..drop_n);
        }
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
        let now_ms = now();
        let active_review = (tracker.review_pending || tracker.review_in_flight)
            && now_ms < tracker.review_deadline;
        if tracker.streak >= STAGNATION_THRESHOLD && !active_review {
            tracker.review_pending = true;
            tracker.review_in_flight = false;
            tracker.review_epoch = tracker.review_epoch.saturating_add(1);
            tracker.review_deadline = now_ms.saturating_add(STAGNATION_REVIEW_TIMEOUT_MS);
            tracker.trigger_task_id = Some(j.task.task_id.clone());
            tracker.trigger_request_id = Some(j.task.request_id.clone());
            tracker.review_auth = j.auth.clone();
        }
        false
    }

    pub(crate) fn claim_stagnation_review(
        &mut self,
        room_id: &str,
    ) -> Option<StagnationReviewClaim> {
        let clear = |acc: &mut Account| {
            if let Some(tracker) = acc.room_stagnation.get_mut(room_id) {
                tracker.review_pending = false;
                tracker.review_in_flight = false;
                tracker.review_deadline = 0;
                tracker.review_claim_id = None;
                tracker.streak = 0;
            }
        };
        let Some(room) = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived && r.idle_paused != Some(true))
            .cloned()
        else {
            clear(self);
            return None;
        };
        let Some(reviewer) = self.select_stagnation_reviewer(&room) else {
            clear(self);
            return None;
        };
        let now_ms = now();
        let tracker = self.room_stagnation.get_mut(room_id)?;
        let expired_in_flight = tracker.review_in_flight && now_ms >= tracker.review_deadline;
        if !(tracker.review_pending && !tracker.review_in_flight) && !expired_in_flight {
            return None;
        }
        if expired_in_flight {
            tracker.review_epoch = tracker.review_epoch.saturating_add(1);
        }
        let claim_id = id();
        tracker.review_pending = false;
        tracker.review_in_flight = true;
        tracker.review_claim_id = Some(claim_id.clone());
        tracker.review_deadline = now_ms.saturating_add(STAGNATION_REVIEW_TIMEOUT_MS);
        let conv = format!("room:{room_id}");
        let active_jobs: Vec<Value> = self
            .jobs
            .values()
            .filter(|other| other.task.conversation_id == conv && !other.task.state.terminal())
            .take(MAX_ACTIVE_JOBS_IN_PROMPT)
            .map(|other| {
                json!({
                    "task_id": other.task.task_id,
                    "bot_id": other.task.bot_id,
                    "state": format!("{:?}", other.task.state),
                    "objective": clip(&other.task.objective, 160),
                })
            })
            .collect();
        Some(StagnationReviewClaim {
            auth: tracker.review_auth.clone(),
            claim_id,
            epoch: tracker.review_epoch,
            streak: tracker.streak,
            room_name: room.name,
            reviewer,
            recent_relays: tracker.recent_relays.clone(),
            active_jobs,
            trigger_task_id: tracker.trigger_task_id.clone(),
            trigger_request_id: tracker.trigger_request_id.clone(),
        })
    }

    pub(crate) fn apply_stagnation_verdict(
        &mut self,
        room_id: &str,
        claim: &StagnationReviewClaim,
        outcome: &StagnationOutcome,
        usage_rec: Option<&usage::UsageRecord>,
        auth: &Value,
    ) -> Option<i64> {
        if let Some(rec) = usage_rec {
            self.push_usage(rec.clone());
        }
        let tracker = self.room_stagnation.get_mut(room_id)?;
        if tracker.review_epoch != claim.epoch
            || !tracker.review_in_flight
            || tracker.review_claim_id.as_deref() != Some(claim.claim_id.as_str())
        {
            return None;
        }
        tracker.review_in_flight = false;
        tracker.review_pending = false;
        tracker.review_deadline = 0;
        tracker.review_claim_id = None;

        let active_room = self
            .rooms
            .get(room_id)
            .is_some_and(|r| !r.archived && r.idle_paused != Some(true));
        if !active_room {
            return None;
        }

        let (verdict_label, reason, should_pause) = match outcome {
            StagnationOutcome::PauseRoom(r) => ("pause_room", r.clone(), true),
            StagnationOutcome::Continue(r) => ("continue", r.clone(), false),
            StagnationOutcome::Unavailable(r) => ("unavailable", r.clone(), false),
        };
        let audit_row = json!({
            "kind": "stagnation_verdict",
            "room_id": room_id,
            "streak": claim.streak,
            "verdict": verdict_label,
            "reason": reason,
            "reviewer_bot_id": claim.reviewer.id,
            "at": now(),
        });
        if let Some(tid) = claim.trigger_task_id.as_deref() {
            if let Some(job) = self.jobs.get_mut(tid) {
                job.audit.push(audit_row);
            }
        }

        let conv = format!("room:{room_id}");
        let request_id = claim.trigger_request_id.clone().unwrap_or_else(id);
        let audit_msg_id = id();
        let audit_seq = self.tick();
        self.events.push(BotEnvelope {
            version: VERSION.into(),
            message_id: audit_msg_id.clone(),
            kind: BotKind::Progress,
            from: bot(&claim.reviewer.id),
            to: "user".into(),
            conversation_id: conv.clone(),
            request_id: request_id.clone(),
            task_id: claim
                .trigger_task_id
                .clone()
                .unwrap_or_else(|| audit_msg_id.clone()),
            parent_task_id: None,
            root_task_id: audit_msg_id,
            delegation_id: None,
            reply_to: None,
            payload: BotPayload {
                text: format!("Stagnation verdict ({verdict_label}): {reason}"),
                ..Default::default()
            },
            visible: Some(false),
            audience: Some(BotAudience::Activity),
            room_mode: Some(BotRoomMessageKind::Visible),
            seq: audit_seq,
            created_at: now(),
            ..Default::default()
        });

        if !should_pause {
            if let Some(tracker) = self.room_stagnation.get_mut(room_id) {
                tracker.streak = 0;
                tracker.last_signature = None;
                tracker.last_empty = false;
            }
            self.enqueue_room_goal_check(room_id, auth.clone());
            return Some(self.seq);
        }

        if let Some(room) = self.rooms.get_mut(room_id) {
            room.idle_paused = Some(true);
            room.idle_pause_reason = Some(reason.clone());
            room.version += 1;
        }
        let msg_id = id();
        let seq = self.tick();
        self.events.push(BotEnvelope {
            version: VERSION.into(),
            message_id: msg_id.clone(),
            kind: BotKind::Message,
            from: "system".into(),
            to: "user".into(),
            conversation_id: conv.clone(),
            request_id,
            task_id: msg_id.clone(),
            parent_task_id: None,
            root_task_id: msg_id,
            delegation_id: None,
            reply_to: None,
            payload: BotPayload {
                text: format!(
                    "Paused after agent stagnation review: {reason} Send a message or click Resume to continue."
                ),
                ..Default::default()
            },
            visible: Some(true),
            audience: Some(BotAudience::User),
            room_mode: Some(BotRoomMessageKind::Visible),
            seq,
            created_at: now(),
            ..Default::default()
        });
        let active_in_room: Vec<String> = self
            .jobs
            .values()
            .filter(|other| other.task.conversation_id == conv && !other.task.state.terminal())
            .map(|other| other.task.task_id.clone())
            .collect();
        for tid in active_in_room {
            if let Some(job) = self.jobs.get_mut(&tid) {
                job.room_round_queue.clear();
            }
            self.cancel(&tid);
        }
        Some(self.seq)
    }
}

impl Runtime {
    pub(crate) async fn judge_room_stagnation(&self, caller: &Caller, room_id: &str) {
        let claimed = self
            .store
            .update(&caller.owner, |a| Ok(a.claim_stagnation_review(room_id)))
            .await;
        let Ok(Some(claim)) = claimed else {
            self.notify.notify_one();
            return;
        };
        self.finish_room_stagnation_review(caller, room_id, claim)
            .await;
    }

    pub(crate) async fn finish_room_stagnation_review(
        &self,
        caller: &Caller,
        room_id: &str,
        claim: StagnationReviewClaim,
    ) {
        let (outcome, usage_rec) = if !self.ports.authorized(caller, "llm.bot.generate") {
            (
                StagnationOutcome::Unavailable("model review unauthorized".into()),
                None,
            )
        } else {
            let binding = self
                .ports
                .metering_binding(caller, &claim.reviewer.provider, &claim.reviewer.model)
                .await
                .unwrap_or_default();
            let contract = stagnation_verdict_contract();
            let prompt_val = json!({
                "mode": "room_stagnation_review",
                "room": {
                    "id": room_id,
                    "name": claim.room_name,
                    "consecutive_similar_relays": claim.streak,
                },
                "recent_relays": claim.recent_relays,
                "active_jobs": claim.active_jobs,
            });
            let mut payload = json!({
                "provider": claim.reviewer.provider,
                "model": claim.reviewer.model,
                "reasoning_effort": claim.reviewer.reasoning,
                "system": STAGNATION_SYSTEM,
                "prompt": prompt_val.to_string(),
                "max_tokens": 512,
                "timeout_ms": 20000,
                "tool": contract,
            });
            if !binding.provider.is_empty() {
                payload["metered_provider"] = json!(binding.provider);
            }
            if !binding.model.is_empty() {
                payload["metered_model"] = json!(binding.model);
            }
            let resp = tokio::time::timeout(
                Duration::from_millis(20_000),
                self.ports.request(caller, "llm.bot.generate", payload),
            )
            .await;
            match resp {
                Ok(Ok(val)) => {
                    let (input_tokens, output_tokens, total_tokens) = usage::extract_tokens(&val);
                    let (provider, model) = usage::resolve_provider_model(
                        &val,
                        (!binding.provider.is_empty()).then_some(binding.provider.as_str()),
                        (!binding.model.is_empty()).then_some(binding.model.as_str()),
                        &claim.reviewer.provider,
                        &claim.reviewer.model,
                    );
                    let usage_rec = Some(usage::UsageRecord {
                        ts: now(),
                        bot_id: claim.reviewer.id.clone(),
                        conversation_id: format!("room:{room_id}"),
                        provider,
                        model,
                        kind: BotUsageKind::Turn,
                        input_tokens,
                        output_tokens,
                        total_tokens,
                    });
                    let outcome = match extract_stagnation_verdict(&val) {
                        Ok(o) => o,
                        Err(e) => StagnationOutcome::Unavailable(e),
                    };
                    (outcome, usage_rec)
                }
                Ok(Err(e)) => (StagnationOutcome::Unavailable(clip(&e, 200)), None),
                Err(_) => (
                    StagnationOutcome::Unavailable("stagnation review timed out".into()),
                    None,
                ),
            }
        };

        let rev = self
            .store
            .update(&caller.owner, |a| {
                Ok(a.apply_stagnation_verdict(
                    room_id,
                    &claim,
                    &outcome,
                    usage_rec.as_ref(),
                    &caller.auth,
                ))
            })
            .await
            .ok()
            .flatten();
        self.notify.notify_one();
        if let Some(revision) = rev {
            let _ = tokio::time::timeout(
                Duration::from_millis(200),
                self.ports.changed(caller, revision),
            )
            .await;
        }
    }
}
