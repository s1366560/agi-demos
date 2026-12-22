//! Group Goal prompt injection (`<group_goal>`), idle auto-advance, stagnation `waiting_user`,
//! and primary Main Bot completion summary delivery.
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
            .filter(|g| g.status == BotGoalStatus::Active)
        else {
            return;
        };
        let live_main = self
            .bots
            .get(&j.task.bot_id)
            .is_some_and(|b| !b.archived && !b.disabled && b.is_main == Some(true));
        let is_admin_view = room.host_id == j.task.bot_id || live_main;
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
        }

        let conv = format!("room:{room_id}");
        let has_active_room_job = self.jobs.values().any(|other| {
            other.task.conversation_id == conv
                && other.task.task_id != j.task.task_id
                && !other.task.state.terminal()
        });
        if has_active_room_job {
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
        let Some(goal) = room
            .goal
            .as_ref()
            .filter(|g| g.status == BotGoalStatus::Active && !g.waiting_user)
        else {
            return;
        };
        if !self.room_has_active_admin(&room) {
            return;
        }

        if j.room_goal_check {
            if state == BotState::Completed && rooms::is_pass_reply(text) {
                self.mark_goal_waiting_user(room_id);
                return;
            }
            if !made_progress {
                let streak = self
                    .room_goal_stagnant
                    .entry(room_id.to_owned())
                    .and_modify(|n| *n = n.saturating_add(1))
                    .or_insert(1);
                if *streak >= GOAL_STAGNANT_CHECK_LIMIT {
                    self.mark_goal_waiting_user(room_id);
                    return;
                }
            }
        }

        let Ok(admin_cfg) = self.active(&room.host_id).cloned() else {
            return;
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
        let mut next = self.new_job(admin_cfg, j.auth.clone(), conv, check_prompt.clone());
        next.room_goal_check = true;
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
    }

    fn mark_goal_waiting_user(&mut self, room_id: &str) {
        self.room_goal_stagnant.remove(room_id);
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
