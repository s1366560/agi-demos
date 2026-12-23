//! Agent-First goal stagnation verdict (`bot_goal_advance_verdict`) invoked after consecutive
//! no-progress Admin goal checks trip the circuit breaker.
use super::*;

pub(super) const GOAL_VERDICT_TOOL_NAME: &str = "bot_goal_advance_verdict";
pub(super) const GOAL_REVIEW_TIMEOUT_MS: i64 = 25_000;
pub(super) const MAX_GOAL_CHECK_SAMPLES: usize = 6;
const MAX_GOAL_UNAVAILABLE_RETRIES: u32 = 2;
const GOAL_UNAVAILABLE_RETRY_BASE_MS: i64 = 1_500;

const GOAL_STAGNATION_SYSTEM: &str = "You are reviewing an active group goal after consecutive idle Admin checks tripped a deterministic circuit breaker without executing tools or mutating the goal. \
Call bot_goal_advance_verdict exactly once. \
Choose verdict=\"wait_user\" ONLY when the goal genuinely requires user input, approval, clarification, or external unblocking before work can proceed. \
Choose verdict=\"continue\" when the previous checks failed transiently (network/model error), were analyzing or coordinating without needing tool calls, or can productively take the next step without waiting for the user. \
Provide a brief, factual reason referencing the recent checks and current stage. Never write plain chat text.";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GoalCheckSample {
    pub task_id: String,
    pub bot_id: String,
    pub state: BotState,
    pub summary: String,
    pub made_progress: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_code: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RoomGoalReview {
    pub review_pending: bool,
    pub review_in_flight: bool,
    pub review_epoch: u64,
    pub review_deadline: i64,
    pub streak: u32,
    #[serde(default)]
    pub unavailable_retries: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_claim_id: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub review_auth: Value,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_checks: Vec<GoalCheckSample>,
}

pub(crate) struct GoalReviewClaim {
    pub(crate) auth: Value,
    claim_id: String,
    epoch: u64,
    streak: u32,
    room_name: String,
    goal_id: String,
    goal_title: String,
    goal_objective: String,
    goal_acceptance: String,
    current_stage: u32,
    stage_count: usize,
    stage_title: String,
    reviewer: BotDefinition,
    recent_checks: Vec<GoalCheckSample>,
    trigger_task_id: Option<String>,
    trigger_request_id: Option<String>,
}

enum GoalStagnationOutcome {
    WaitUser(String),
    Continue(String),
    Unavailable(String),
}

fn goal_verdict_contract() -> Value {
    json!({
        "name": GOAL_VERDICT_TOOL_NAME,
        "description": "Judge whether an active group goal should wait for the user or continue automatic advancement.",
        "parameters": {
            "type": "object",
            "required": ["verdict", "reason"],
            "properties": {
                "verdict": {
                    "type": "string",
                    "enum": ["continue", "wait_user"]
                },
                "reason": {
                    "type": "string",
                    "description": "Brief factual justification referencing the recent Admin checks and stage criteria."
                }
            }
        }
    })
}

fn extract_goal_verdict(response: &Value) -> Result<GoalStagnationOutcome> {
    if response
        .get("tool")
        .and_then(Value::as_str)
        .is_some_and(|t| t != GOAL_VERDICT_TOOL_NAME)
        || response
            .get("tool_name")
            .and_then(Value::as_str)
            .is_some_and(|t| t != GOAL_VERDICT_TOOL_NAME)
    {
        return Err("goal stagnation review returned unexpected tool".into());
    }
    let args = response
        .get("arguments")
        .and_then(Value::as_object)
        .ok_or_else(|| "goal stagnation review omitted bot_goal_advance_verdict".to_owned())?;
    if args.contains_key("action") || args.contains_key("tool") {
        return Err("goal stagnation review returned unexpected arguments".into());
    }
    let verdict = args
        .get("verdict")
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or_else(|| "goal stagnation review omitted verdict".to_owned())?;
    let reason = args
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| clip(s, 280))
        .ok_or_else(|| "goal stagnation review omitted reason".to_owned())?;
    match verdict {
        "wait_user" => Ok(GoalStagnationOutcome::WaitUser(reason)),
        "continue" => Ok(GoalStagnationOutcome::Continue(reason)),
        _ => Err("goal stagnation review returned unsupported verdict".into()),
    }
}

impl Account {
    fn select_goal_reviewer(&self, room: &BotRoom) -> Option<BotDefinition> {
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

    pub(crate) fn claim_goal_stagnation_review(
        &mut self,
        room_id: &str,
    ) -> Option<GoalReviewClaim> {
        let clear = |acc: &mut Account| {
            acc.room_goal_stagnant.remove(room_id);
            if let Some(rev) = acc.room_goal_review.get_mut(room_id) {
                rev.review_pending = false;
                rev.review_in_flight = false;
                rev.review_deadline = 0;
                rev.review_claim_id = None;
            }
        };
        if self.has_active_room_job(room_id, None) {
            clear(self);
            return None;
        }
        let Some(room) = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived && r.idle_paused != Some(true))
            .cloned()
        else {
            clear(self);
            return None;
        };
        let Some(goal) = room
            .goal
            .as_ref()
            .filter(|g| g.status == BotGoalStatus::Active && !g.waiting_user)
            .cloned()
        else {
            clear(self);
            return None;
        };
        let Some(reviewer) = self.select_goal_reviewer(&room) else {
            clear(self);
            return None;
        };
        let now_ms = now();
        let rev = self.room_goal_review.get_mut(room_id)?;
        let expired_in_flight = rev.review_in_flight && now_ms >= rev.review_deadline;
        if !(rev.review_pending && !rev.review_in_flight) && !expired_in_flight {
            return None;
        }
        if expired_in_flight {
            rev.review_epoch = rev.review_epoch.saturating_add(1);
        }
        let claim_id = id();
        rev.review_pending = false;
        rev.review_in_flight = true;
        rev.review_claim_id = Some(claim_id.clone());
        rev.review_deadline = now_ms.saturating_add(GOAL_REVIEW_TIMEOUT_MS);
        let stage_title = goal
            .stages
            .get(goal.current_stage as usize)
            .map(|st| st.title.clone())
            .unwrap_or_else(|| "current stage".into());
        Some(GoalReviewClaim {
            auth: rev.review_auth.clone(),
            claim_id,
            epoch: rev.review_epoch,
            streak: rev.streak,
            room_name: room.name,
            goal_id: goal.id,
            goal_title: goal.title,
            goal_objective: clip(&goal.objective, 400),
            goal_acceptance: clip(&goal.acceptance, 400),
            current_stage: goal.current_stage,
            stage_count: goal.stages.len().max(1),
            stage_title,
            reviewer,
            recent_checks: rev.recent_checks.clone(),
            trigger_task_id: rev.trigger_task_id.clone(),
            trigger_request_id: rev.trigger_request_id.clone(),
        })
    }

    fn apply_goal_stagnation_verdict(
        &mut self,
        room_id: &str,
        claim: &GoalReviewClaim,
        outcome: &GoalStagnationOutcome,
        usage_rec: Option<&usage::UsageRecord>,
        auth: &Value,
    ) -> Option<i64> {
        if let Some(rec) = usage_rec {
            self.push_usage(rec.clone());
        }
        let rev = self.room_goal_review.get_mut(room_id)?;
        if rev.review_epoch != claim.epoch
            || !rev.review_in_flight
            || rev.review_claim_id.as_deref() != Some(claim.claim_id.as_str())
        {
            return None;
        }
        rev.review_in_flight = false;
        rev.review_pending = false;
        rev.review_deadline = 0;
        rev.review_claim_id = None;

        let active_goal = self.rooms.get(room_id).is_some_and(|r| {
            !r.archived
                && r.idle_paused != Some(true)
                && r.goal.as_ref().is_some_and(|g| {
                    g.id == claim.goal_id && g.status == BotGoalStatus::Active && !g.waiting_user
                })
        });
        if !active_goal {
            return None;
        }

        let (verdict_label, reason) = match outcome {
            GoalStagnationOutcome::WaitUser(r) => ("wait_user", r.clone()),
            GoalStagnationOutcome::Continue(r) => ("continue", r.clone()),
            GoalStagnationOutcome::Unavailable(r) => ("unavailable", r.clone()),
        };
        let audit_row = json!({
            "kind": "goal_stagnation_verdict",
            "room_id": room_id,
            "goal_id": claim.goal_id,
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
            conversation_id: conv,
            request_id,
            task_id: claim
                .trigger_task_id
                .clone()
                .unwrap_or_else(|| audit_msg_id.clone()),
            parent_task_id: None,
            root_task_id: audit_msg_id,
            delegation_id: None,
            reply_to: None,
            payload: BotPayload {
                text: format!("Goal advancement verdict ({verdict_label}): {reason}"),
                ..Default::default()
            },
            visible: Some(false),
            audience: Some(BotAudience::Activity),
            room_mode: Some(BotRoomMessageKind::Visible),
            seq: audit_seq,
            created_at: now(),
            ..Default::default()
        });

        self.room_goal_stagnant.remove(room_id);
        match outcome {
            GoalStagnationOutcome::WaitUser(_) => {
                self.mark_goal_waiting_user(room_id);
            }
            GoalStagnationOutcome::Continue(_) => {
                if let Some(rev) = self.room_goal_review.get_mut(room_id) {
                    rev.unavailable_retries = 0;
                }
                self.enqueue_room_goal_check(room_id, auth.clone());
            }
            GoalStagnationOutcome::Unavailable(_) => {
                let retries = self
                    .room_goal_review
                    .get_mut(room_id)
                    .map(|rev| {
                        rev.unavailable_retries = rev.unavailable_retries.saturating_add(1);
                        rev.unavailable_retries
                    })
                    .unwrap_or(MAX_GOAL_UNAVAILABLE_RETRIES + 1);
                if retries <= MAX_GOAL_UNAVAILABLE_RETRIES {
                    let delay_ms =
                        GOAL_UNAVAILABLE_RETRY_BASE_MS.saturating_mul(i64::from(retries));
                    self.enqueue_room_goal_check_after(room_id, auth.clone(), delay_ms);
                }
            }
        }
        Some(self.seq)
    }
}

impl Runtime {
    pub(crate) async fn judge_room_goal_stagnation(&self, caller: &Caller, room_id: &str) {
        let claimed = self
            .store
            .update(&caller.owner, |a| {
                Ok(a.claim_goal_stagnation_review(room_id))
            })
            .await;
        let Ok(Some(claim)) = claimed else {
            self.notify.notify_one();
            return;
        };
        self.finish_goal_stagnation_review(caller, room_id, claim)
            .await;
    }

    pub(crate) async fn finish_goal_stagnation_review(
        &self,
        caller: &Caller,
        room_id: &str,
        claim: GoalReviewClaim,
    ) {
        let (outcome, usage_rec) = if !self.ports.authorized(caller, "llm.bot.generate") {
            (
                GoalStagnationOutcome::Unavailable("model review unauthorized".into()),
                None,
            )
        } else {
            let binding = self
                .ports
                .metering_binding(caller, &claim.reviewer.provider, &claim.reviewer.model)
                .await
                .unwrap_or_default();
            let contract = goal_verdict_contract();
            let prompt_val = json!({
                "mode": "room_goal_stagnation_review",
                "room": {
                    "id": room_id,
                    "name": claim.room_name,
                },
                "goal": {
                    "id": claim.goal_id,
                    "title": claim.goal_title,
                    "objective": claim.goal_objective,
                    "acceptance": claim.goal_acceptance,
                    "current_stage": claim.current_stage,
                    "stage_count": claim.stage_count,
                    "stage_title": claim.stage_title,
                },
                "consecutive_stagnant_checks": claim.streak,
                "recent_checks": claim.recent_checks,
            });
            let mut payload = json!({
                "provider": claim.reviewer.provider,
                "model": claim.reviewer.model,
                "reasoning_effort": claim.reviewer.reasoning,
                "system": GOAL_STAGNATION_SYSTEM,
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
                    let outcome = match extract_goal_verdict(&val) {
                        Ok(o) => o,
                        Err(e) => GoalStagnationOutcome::Unavailable(e),
                    };
                    (outcome, usage_rec)
                }
                Ok(Err(e)) => (GoalStagnationOutcome::Unavailable(clip(&e, 200)), None),
                Err(_) => (
                    GoalStagnationOutcome::Unavailable("goal stagnation review timed out".into()),
                    None,
                ),
            }
        };

        let rev = self
            .store
            .update(&caller.owner, |a| {
                Ok(a.apply_goal_stagnation_verdict(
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
