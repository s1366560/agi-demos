//! A control decision is an operation on a *different* live root. A read of
//! existing evidence may precede it. Once execution starts, keep the route fixed.
use super::*;

fn is_control(action: &str) -> bool {
    matches!(action, "append" | "status" | "cancel")
}

impl Job {
    pub(crate) fn can_route_control(&self) -> bool {
        self.context.repository.is_none()
            && !self.once_workspace
            && self.acp_selection.is_none()
            && self.context.revision == 0
            && self.depth == 0
            && self.task.parent_task_id.is_none()
            && self.task.routine_id.is_none()
            && self.task.memory_receipt.is_none()
            && self.task.retry_of.is_none()
            && self.task.related_task_id.is_none()
            && self.task.control != Some(true)
            && self.reviews.is_empty()
            && matches!(self.phase, Phase::Decide | Phase::Review)
            && !self.audit.iter().any(|row| {
                matches!(
                    row["action"].as_str(),
                    Some(
                        "message"
                            | "delegate"
                            | "tool"
                            | "schedule"
                            | "propose_memory"
                            | "memory_action"
                            | "draft"
                            | "answer"
                    )
                )
            })
    }

    pub(crate) fn restrict_decision(&self, tool: &mut Value, has_tasks: bool) {
        let props = &mut tool["parameters"]["properties"];
        let Some(actions) = props["action"]["enum"].as_array_mut() else {
            return;
        };
        if !has_tasks || !self.can_route_control() {
            actions.retain(|v| !v.as_str().is_some_and(is_control));
        }
        if self.phase == Phase::Introduce {
            actions.retain(|v| v == "answer");
        }
        if self.phase == Phase::Decide && actions.iter().any(|v| v == "delegate") {
            actions.push(json!("draft"));
        }
        if self.task.retry_of.is_some() && !self.reviews.is_empty() {
            actions.retain(|v| !matches!(v.as_str(), Some("delegate" | "message")));
        }
    }
}

impl Account {
    pub(super) fn request_clarification(&mut self, j: &mut Job, code: &str, note: &str) {
        j.audit
            .push(json!({"action":"clarification","code":code,"at":now()}));
        j.set(BotState::WaitingInput, Phase::Idle);
        self.emit(j, BotKind::Input, note);
        self.wake_owner(j, note);
    }

    fn eligible_target(&self, j: &Job, action: &str, other: &Job) -> bool {
        let task = &other.task;
        task.conversation_id == j.task.conversation_id
            && task.bot_id == j.task.bot_id
            && task.task_id != j.task.task_id
            && !task.state.terminal()
            && task.memory_receipt.is_none()
            && other.depth == 0
            && task.parent_task_id.is_none()
            && task.control != Some(true)
            && task.pending_control.is_none()
            && (action != "append" || !other.once_workspace && other.context.billed.is_none())
            && j.context
                .offered_tasks
                .as_ref()
                .is_none_or(|ids| ids.contains(&task.task_id))
            && j.offered_revisions
                .get(&task.task_id)
                .is_none_or(|version| Some(*version) == task.revision)
            && (action == "status"
                || !matches!(task.state, BotState::Unknown | BotState::Cancelling))
            && self.valid(other)
    }

    pub(super) fn route_control(&mut self, j: &mut Job, action: &str, d: &Value) -> Result<()> {
        if d["task_id"].as_str().is_some_and(|key| {
            !key.trim().is_empty()
                && j.context
                    .offered_tasks
                    .as_ref()
                    .is_some_and(|ids| !ids.iter().any(|id| id == key))
        }) {
            return Err("Control target was outside the offered task set".into());
        }
        let candidate = d["task_id"]
            .as_str()
            .and_then(|task| self.jobs.get(task))
            .filter(|x| j.can_route_control() && self.eligible_target(j, action, x));
        let Some(candidate) = candidate else {
            if j.can_route_control() {
                let offered = j
                    .context
                    .offered_tasks
                    .iter()
                    .flatten()
                    .filter(|key| {
                        self.jobs
                            .get(*key)
                            .is_some_and(|x| self.eligible_target(j, action, x))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                if !offered.is_empty() {
                    j.task.pending_control = Some(action.into());
                    j.task.related_candidates = Some(offered);
                }
            }
            self.request_clarification(j, "CONTROL_TARGET_REQUIRED",
                "无法确认目标任务，未执行操作。请确认要处理的任务，或在目标任务下直接回复。 / No action taken. Select the task or reply to it directly.");
            return Ok(());
        };
        self.apply_route(
            j,
            action,
            candidate.clone(),
            d["text"].as_str().unwrap_or_default(),
        )
    }

    pub(super) fn select_target(&mut self, j: &mut Job, cmd: &BotControl) -> Result<()> {
        let key = cmd.related_task_id.as_ref().ok_or("missing target")?;
        let action = j
            .task
            .pending_control
            .clone()
            .filter(|op| is_control(op))
            .ok_or("no pending control")?;
        if j.task.state != BotState::WaitingInput
            || !self.valid(j)
            || cmd.operation_id.is_none()
            || cmd.expected_revision.is_none()
            || !j
                .task
                .related_candidates
                .as_ref()
                .is_some_and(|ids| ids.contains(key))
        {
            return Err("Invalid target selection".into());
        }
        let other = self
            .jobs
            .get(key)
            .filter(|x| self.eligible_target(j, &action, x))
            .ok_or("Target changed. Check the current task.")?
            .clone();
        let note = if action == "status" {
            format!("任务状态 / Task status: {:?}", other.task.state)
        } else {
            String::new()
        };
        j.audit
            .push(json!({"action":"target_selected","related":key,"operation":action,"at":now()}));
        self.apply_route(j, &action, other, &note)
    }

    fn apply_route(&mut self, j: &mut Job, action: &str, mut other: Job, text: &str) -> Result<()> {
        let id = other.task.task_id.clone();
        if action == "append" {
            if let Some(q) = self.open_question(&other) {
                if q.seq >= j.history_before || q.seq <= self.memory_cutoff(&j.config.id) {
                    return Err("Question changed before the reply".into());
                }
                j.audit.push(json!({"action":"question_answered","related":id,"question":q.message_id,"at":now()}));
            }
            self.append_from(&mut other, &j.task.objective, j.context.origin.clone())?;
            j.parent_revision = Some(other.context.revision);
            self.save(other);
        } else if action == "cancel" {
            self.cancel(&id);
        }
        j.task.control = Some(true);
        j.task.control_action = Some(action.into());
        j.task.related_task_id = Some(id);
        // The target owns progress and delivery. A routing acknowledgement
        // must not look like a second answer in the conversation.
        self.finish(
            j,
            BotState::Completed,
            if action == "status" { text } else { "" },
        );
        Ok(())
    }
}
