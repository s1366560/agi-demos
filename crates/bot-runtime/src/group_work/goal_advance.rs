//! Group Goal prompt injection (`<group_goal>`), idle auto-advance, circuit-breaker trigger
//! for Agent-First goal stagnation review, and primary Main Bot completion summary delivery.
use super::goal_verdict::{GoalCheckSample, GOAL_REVIEW_TIMEOUT_MS, MAX_GOAL_CHECK_SAMPLES};
use super::*;

pub(super) const GOAL_STAGNANT_CHECK_LIMIT: u32 = 2;

fn job_mutated_goal(j: &Job) -> bool {
    j.audit.iter().any(|row| {
        row["action"] == "room_action" && row["kind"] == "goal" && row["mutated"] == true
    })
}

fn job_executed_tool(j: &Job) -> bool {
    j.audit.iter().any(|row| {
        row.get("action").is_none() && row.get("call_id").is_some() && row.get("denied").is_none()
    }) || j
        .task
        .changes
        .as_ref()
        .is_some_and(|cs| cs.iter().any(|c| c.status == "applied"))
}

fn job_made_goal_progress(j: &Job) -> bool {
    job_mutated_goal(j) || job_executed_tool(j)
}

impl Account {
    pub(crate) fn clear_room_goal_waiting(&mut self, room_id: &str) {
        self.room_goal_stagnant.remove(room_id);
        self.room_goal_review.remove(room_id);
        if let Some(room) = self.rooms.get_mut(room_id) {
            if let Some(goal) = room.goal.as_mut() {
                if goal.waiting_user {
                    goal.waiting_user = false;
                    goal.updated_at = now();
                    room.version += 1;
                }
            }
        }
    }

    pub(crate) fn has_pending_goal_stagnation_review(&self, room_id: &str) -> bool {
        self.room_goal_review
            .get(room_id)
            .is_some_and(|r| r.review_pending && !r.review_in_flight)
    }

    fn has_active_goal_review(&self, room_id: &str, now_ms: i64) -> bool {
        self.room_goal_review
            .get(room_id)
            .is_some_and(|r| (r.review_pending || r.review_in_flight) && now_ms < r.review_deadline)
    }

    pub(super) fn has_active_room_job(&self, room_id: &str, exclude_task_id: Option<&str>) -> bool {
        let conv = format!("room:{room_id}");
        self.jobs.values().any(|other| {
            other.task.conversation_id == conv
                && Some(other.task.task_id.as_str()) != exclude_task_id
                && !other.task.state.terminal()
        })
    }

    pub(super) fn inject_room_goal_context(
        &self,
        j: &Job,
        room: &BotRoom,
        ctx: &mut Value,
        system: &mut String,
    ) {
        let Some(goal) = room
            .goal
            .as_ref()
            .filter(|g| matches!(g.status, BotGoalStatus::Active | BotGoalStatus::Drafting))
        else {
            return;
        };
        let live_main = self
            .bots
            .get(&j.task.bot_id)
            .is_some_and(|b| !b.archived && !b.disabled && b.is_main == Some(true));
        let is_admin_view = room.host_id == j.task.bot_id || live_main;
        if goal.status == BotGoalStatus::Drafting {
            if !is_admin_view {
                return;
            }
            ctx["group_goal"] = json!({
                "id": goal.id,
                "title": goal.title,
                "objective": goal.objective,
                "acceptance": goal.acceptance,
                "constraints": goal.constraints,
                "status": goal.status,
                "stages": goal.stages,
                "role": "admin",
            });
            system.push_str(
                "\nDraft <group_goal> (field group_goal) is awaiting planning. Finalize acceptance criteria and stages and call room_action(kind=\"goal\", op=\"start\", acceptance=..., stages=...) to activate it, or ask the user for missing requirements.",
            );
            return;
        }
        if is_admin_view {
            ctx["group_goal"] = json!({
                "id": goal.id,
                "title": goal.title,
                "objective": goal.objective,
                "acceptance": goal.acceptance,
                "constraints": goal.constraints,
                "status": goal.status,
                "waiting_user": goal.waiting_user,
                "current_stage": goal.current_stage,
                "stages": goal.stages,
                "role": "admin",
            });
            system.push_str(
                "\nFollow <group_goal> (field group_goal). Advance stages with room_action(kind=\"goal\", op=\"pass\"|\"rework\"|\"complete\") citing real evidence.",
            );
        } else {
            let idx = goal.current_stage as usize;
            let stage_view = goal.stages.get(idx).map(|st| {
                let own_tasks: Vec<&BotGoalTask> = st
                    .tasks
                    .iter()
                    .filter(|t| t.member_id == j.config.id)
                    .collect();
                let mut obj = json!({
                    "title": st.title,
                    "acceptance": st.acceptance,
                    "status": st.status,
                    "tasks": own_tasks,
                });
                if let Some(note) = &st.rework_note {
                    obj["rework_note"] = json!(note);
                }
                obj
            });
            ctx["group_goal"] = json!({
                "id": goal.id,
                "title": goal.title,
                "objective": goal.objective,
                "constraints": goal.constraints,
                "status": goal.status,
                "current_stage": goal.current_stage,
                "stage_count": goal.stages.len(),
                "stage": stage_view,
                "role": "member",
            });
            system.push_str(
                "\nFollow <group_goal> (field group_goal) for your assigned tasks and constraints in the current stage.",
            );
        }
    }

    pub(crate) fn cancel_stale_room_goal_checks(
        &mut self,
        room_id: &str,
        exclude_task_id: Option<&str>,
        unstarted_only: bool,
    ) {
        let conv = format!("room:{room_id}");
        let stale: Vec<String> = self
            .jobs
            .values()
            .filter(|other| {
                other.room_goal_check
                    && other.task.conversation_id == conv
                    && Some(other.task.task_id.as_str()) != exclude_task_id
                    && !other.task.state.terminal()
                    && (!unstarted_only
                        || (other.task.state == BotState::Accepted && other.fence.is_empty()))
            })
            .map(|other| other.task.task_id.clone())
            .collect();
        for tid in stale {
            let before = self.events.len();
            self.cancel(&tid);
            for ev in &mut self.events[before..] {
                if ev.task_id == tid && ev.kind == BotKind::Cancelled {
                    ev.visible = Some(false);
                    ev.audience = Some(BotAudience::Activity);
                }
            }
        }
    }

    pub(crate) fn enqueue_room_goal_check(&mut self, room_id: &str, auth: Value) -> bool {
        self.enqueue_room_goal_check_excluding(room_id, auth, None, 0)
    }

    pub(crate) fn flush_cross_room_goal_checks(&mut self, j: &mut Job) {
        let rooms = std::mem::take(&mut j.cross_room_goal_rooms);
        for room_id in rooms {
            let status = self
                .rooms
                .get(&room_id)
                .and_then(|r| r.goal.as_ref())
                .map(|g| g.status);
            match status {
                Some(BotGoalStatus::Active) => {
                    self.enqueue_room_goal_check(&room_id, j.auth.clone());
                }
                Some(BotGoalStatus::Drafting) => {
                    self.enqueue_room_goal_draft_plan(&room_id, j.auth.clone());
                }
                _ => {}
            }
        }
    }

    pub(super) fn enqueue_room_goal_check_after(
        &mut self,
        room_id: &str,
        auth: Value,
        delay_ms: i64,
    ) -> bool {
        self.enqueue_room_goal_check_excluding(room_id, auth, None, delay_ms)
    }

    pub(super) fn enqueue_room_goal_draft_plan(&mut self, room_id: &str, auth: Value) -> bool {
        let conv = format!("room:{room_id}");
        if self.jobs.values().any(|other| {
            other.room_goal_check
                && other.task.conversation_id == conv
                && !other.task.state.terminal()
        }) {
            return false;
        }
        let Some(room) = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived && r.idle_paused != Some(true))
            .cloned()
        else {
            return false;
        };
        let Some(goal) = room
            .goal
            .as_ref()
            .filter(|g| g.status == BotGoalStatus::Drafting)
        else {
            return false;
        };
        if !self.room_has_active_admin(&room) {
            return false;
        }
        let Ok(admin_cfg) = self.active(&room.host_id).cloned() else {
            return false;
        };
        let plan_prompt = if goal.objective.trim().is_empty() {
            format!(
                "New group goal draft \"{}\" was created. Propose acceptance criteria and stages and call room_action(kind=\"goal\", op=\"start\", acceptance=..., stages=...) to activate it, or ask the user for any missing details.",
                goal.title
            )
        } else {
            format!(
                "New group goal draft \"{}\" was created (objective: {}). Propose acceptance criteria and stages and call room_action(kind=\"goal\", op=\"start\", acceptance=..., stages=...) to activate it, or ask the user for any missing details.",
                goal.title,
                clip(goal.objective.trim(), 400),
            )
        };
        let mut next = self.new_job(admin_cfg, auth, conv, plan_prompt.clone());
        next.room_goal_check = true;
        next.history_before = self.seq.saturating_add(1);
        let to = next.task.target.clone();
        self.event(&mut next, BotKind::Message, &plan_prompt, "system", &to);
        if let Some(ev) = self.events.last_mut() {
            ev.room_mode = Some(BotRoomMessageKind::Invite);
            ev.visible = Some(false);
            ev.audience = Some(BotAudience::Activity);
        }
        self.emit(&mut next, BotKind::Accepted, "");
        self.save(next);
        true
    }

    fn enqueue_room_goal_check_excluding(
        &mut self,
        room_id: &str,
        auth: Value,
        exclude_task_id: Option<&str>,
        delay_ms: i64,
    ) -> bool {
        let now_ms = now();
        if self.has_active_room_job(room_id, exclude_task_id)
            || self.has_active_goal_review(room_id, now_ms)
            || self.room_stagnation.get(room_id).is_some_and(|t| {
                (t.review_pending || t.review_in_flight) && now_ms < t.review_deadline
            })
        {
            return false;
        }
        let Some(room) = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived && r.idle_paused != Some(true))
            .cloned()
        else {
            return false;
        };
        let Some(goal) = room
            .goal
            .as_ref()
            .filter(|g| g.status == BotGoalStatus::Active && !g.waiting_user)
        else {
            return false;
        };
        if !self.room_has_active_admin(&room) {
            return false;
        }
        let Ok(admin_cfg) = self.active(&room.host_id).cloned() else {
            return false;
        };
        let stage_label = goal
            .stages
            .get(goal.current_stage as usize)
            .map(|st| st.title.as_str())
            .unwrap_or("current stage");
        let check_prompt = format!(
            "Goal auto-advance check for \"{}\" (stage {}/{}: {}). Review recent progress, advance with room_action(kind=\"goal\", op=\"pass\"|\"rework\"|\"complete\") citing real evidence, delegate remaining work, or reply [PASS] if waiting for the user.",
            goal.title,
            goal.current_stage.saturating_add(1),
            goal.stages.len().max(1),
            stage_label,
        );
        let conv = format!("room:{room_id}");
        let mut next = self.new_job(admin_cfg, auth, conv, check_prompt.clone());
        next.room_goal_check = true;
        if delay_ms > 0 {
            next.due = now_ms.saturating_add(delay_ms);
        }
        next.history_before = self.seq.saturating_add(1);
        let to = next.task.target.clone();
        self.event(&mut next, BotKind::Message, &check_prompt, "system", &to);
        if let Some(ev) = self.events.last_mut() {
            ev.room_mode = Some(BotRoomMessageKind::Invite);
            ev.visible = Some(false);
            ev.audience = Some(BotAudience::Activity);
        }
        self.emit(&mut next, BotKind::Accepted, "");
        self.save(next);
        true
    }

    pub(crate) fn on_room_goal_job_finished(
        &mut self,
        room_id: &str,
        j: &Job,
        state: BotState,
        text: &str,
    ) {
        if !state.terminal() || state == BotState::Cancelled {
            return;
        }
        let made_progress = job_made_goal_progress(j);
        if made_progress {
            self.room_goal_stagnant.remove(room_id);
            self.room_goal_review.remove(room_id);
        }

        if self.has_active_room_job(room_id, Some(&j.task.task_id)) {
            return;
        }

        let Some(room) = self
            .rooms
            .get(room_id)
            .filter(|r| !r.archived && r.idle_paused != Some(true))
            .cloned()
        else {
            return;
        };
        if room
            .goal
            .as_ref()
            .is_none_or(|g| g.status != BotGoalStatus::Active || g.waiting_user)
            || !self.room_has_active_admin(&room)
        {
            return;
        }

        if j.room_goal_check {
            if state == BotState::Completed && rooms::is_pass_reply(text) {
                self.mark_goal_waiting_user(room_id);
                return;
            }
            if !made_progress {
                let err_code = j
                    .task
                    .failure
                    .as_ref()
                    .map(|f| f.code.clone())
                    .unwrap_or_default();
                let sample = GoalCheckSample {
                    task_id: j.task.task_id.clone(),
                    bot_id: j.task.bot_id.clone(),
                    state,
                    summary: clip(text.trim(), 240),
                    made_progress: false,
                    error_code: err_code,
                };
                let streak = {
                    let entry = self
                        .room_goal_stagnant
                        .entry(room_id.to_owned())
                        .and_modify(|n| *n = n.saturating_add(1))
                        .or_insert(1);
                    *entry
                };
                let now_ms = now();
                let rev = self.room_goal_review.entry(room_id.to_owned()).or_default();
                rev.recent_checks.push(sample);
                if rev.recent_checks.len() > MAX_GOAL_CHECK_SAMPLES {
                    let drop_n = rev.recent_checks.len() - MAX_GOAL_CHECK_SAMPLES;
                    rev.recent_checks.drain(..drop_n);
                }
                if streak >= GOAL_STAGNANT_CHECK_LIMIT {
                    let active_review = (rev.review_pending || rev.review_in_flight)
                        && now_ms < rev.review_deadline;
                    if !active_review {
                        rev.review_pending = true;
                        rev.review_in_flight = false;
                        rev.review_epoch = rev.review_epoch.saturating_add(1);
                        rev.review_deadline = now_ms.saturating_add(GOAL_REVIEW_TIMEOUT_MS);
                        rev.streak = streak;
                        rev.trigger_task_id = Some(j.task.task_id.clone());
                        rev.trigger_request_id = Some(j.task.request_id.clone());
                        rev.review_auth = j.auth.clone();
                    }
                    return;
                }
            }
        }

        self.enqueue_room_goal_check_excluding(room_id, j.auth.clone(), Some(&j.task.task_id), 0);
    }

    pub(super) fn mark_goal_waiting_user(&mut self, room_id: &str) {
        self.room_goal_stagnant.remove(room_id);
        self.room_goal_review.remove(room_id);
        if let Some(room) = self.rooms.get_mut(room_id) {
            if let Some(goal) = room.goal.as_mut() {
                if goal.status == BotGoalStatus::Active && !goal.waiting_user {
                    goal.waiting_user = true;
                    goal.updated_at = now();
                    room.version += 1;
                }
            }
        }
    }

    fn is_awaited_by_main_report_back(
        &self,
        room_id: &str,
        main_id: &str,
        current_job: Option<&Job>,
    ) -> bool {
        let conv = format!("room:{room_id}");
        let awaited_child = |child: &Job| -> bool {
            if !child.room_post_request
                || child.task.conversation_id != conv
                || child.task.state.terminal()
            {
                return false;
            }
            child.task.parent_task_id.as_deref().is_some_and(|pid| {
                self.jobs.get(pid).is_some_and(|parent| {
                    parent.task.bot_id == main_id && !parent.task.state.terminal()
                })
            })
        };
        current_job.is_some_and(awaited_child) || self.jobs.values().any(awaited_child)
    }

    pub(super) fn notify_main_bot_goal_finished(
        &mut self,
        room_id: &str,
        goal: &BotGroupGoal,
        current_job: Option<&Job>,
    ) {
        let Some(main_id) = self
            .bots
            .values()
            .filter(|b| !b.archived && !b.disabled && b.is_main == Some(true))
            .map(|b| b.id.clone())
            .next()
        else {
            return;
        };
        if self.is_awaited_by_main_report_back(room_id, &main_id, current_job) {
            return;
        }
        let Some(room) = self.rooms.get(room_id).cloned() else {
            return;
        };
        let status_label = match goal.status {
            BotGoalStatus::Complete => "completed",
            BotGoalStatus::Stopped => "stopped",
            _ => return,
        };
        let detail = goal
            .summary
            .as_deref()
            .or(goal.evidence.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let text = match detail {
            Some(d) => format!(
                "Group \"{}\" {} goal \"{}\": {}",
                room.name,
                status_label,
                goal.title,
                clip(d, 400)
            ),
            None => format!(
                "Group \"{}\" {} goal \"{}\".",
                room.name, status_label, goal.title
            ),
        };
        let from = if !room.host_id.is_empty() {
            bot(&room.host_id)
        } else {
            "system".into()
        };
        let msg_id = id();
        let seq = self.tick();
        self.events.push(BotEnvelope {
            version: VERSION.into(),
            message_id: msg_id.clone(),
            kind: BotKind::Message,
            from,
            to: bot(&main_id),
            conversation_id: bot(&main_id),
            request_id: msg_id.clone(),
            task_id: msg_id.clone(),
            parent_task_id: None,
            root_task_id: msg_id,
            delegation_id: None,
            reply_to: None,
            payload: BotPayload {
                text,
                ..Default::default()
            },
            visible: Some(true),
            audience: Some(BotAudience::User),
            room_mode: None,
            seq,
            created_at: now(),
            ..Default::default()
        });
    }
}
