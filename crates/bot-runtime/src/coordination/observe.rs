//! Approved observe peer-action dispatch and shared observe helpers.
use super::*;

impl Account {
    pub(crate) fn dispatch_observe_peer(&mut self, j: &mut Job, p: &Value) -> Result<()> {
        let text = p["text"].as_str().unwrap_or_default();
        match p["action"].as_str() {
            Some("steer") => {
                let id = p["task_id"].as_str().ok_or("missing task")?;
                let child = self
                    .jobs
                    .get(id)
                    .filter(|x| {
                        x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                            && self.targets(j).contains(&x.task.target)
                            && self.valid(x)
                    })
                    .ok_or("unrelated child")?
                    .clone();
                self.apply_observe_steer(j, child, id, text)?;
            }
            Some("spawn_child") => {
                let target = p["target"].as_str().ok_or("missing target")?;
                let objective = p["objective"].as_str().ok_or("missing objective")?;
                let child = self.prepare_child(j, target, objective.to_string())?;
                self.finish_observe_spawn(
                    j,
                    child,
                    target,
                    objective,
                    text,
                    p["has_objective"] == true,
                );
            }
            Some("cancel_and_redelegate") => {
                let old_id = p["task_id"].as_str().ok_or("missing task")?;
                let old = self
                    .jobs
                    .get(old_id)
                    .filter(|x| x.task.parent_task_id.as_ref() == Some(&j.task.task_id))
                    .ok_or("unrelated child")?
                    .clone();
                if old.task.state == BotState::Unknown
                    || old.task.side_effects_possible == Some(true)
                {
                    return Err("verify child outcome before redelegating".into());
                }
                let target = p["target"].as_str().ok_or("missing target")?;
                let objective = p["objective"].as_str().ok_or("missing objective")?;
                self.apply_observe_redelegate(j, old_id, &old, target, objective, text)?;
            }
            Some("retry_child") => {
                let old_id = p["task_id"].as_str().ok_or("missing task")?;
                let old = self
                    .jobs
                    .get(old_id)
                    .filter(|x| x.task.parent_task_id.as_ref() == Some(&j.task.task_id))
                    .ok_or("unrelated child")?
                    .clone();
                if old.task.state != BotState::Failed
                    || old.task.side_effects_possible == Some(true)
                {
                    return Err("child is not in a retryable state".into());
                }
                let target = p["target"].as_str().ok_or("missing target")?;
                let objective = p["objective"].as_str().ok_or("missing objective")?;
                let next_retry = p["retry_count"].as_u64().unwrap_or(1) as u32;
                let replacement = self.replacement_child(j, &old, target, objective.to_string())?;
                self.finish_observe_retry(j, old_id, replacement, next_retry, objective, text);
            }
            Some("answer_child") => {
                let child_id = p["task_id"].as_str().ok_or("missing task")?;
                let child = self
                    .jobs
                    .get(child_id)
                    .filter(|x| {
                        x.task.parent_task_id.as_ref() == Some(&j.task.task_id)
                            && x.task.target.starts_with("bot:")
                            && x.task.state == BotState::WaitingInput
                            && self.targets(j).contains(&x.task.target)
                            && self.valid(x)
                    })
                    .ok_or("child is not waiting for input")?
                    .clone();
                self.apply_observe_answer_child(j, child, child_id, text)?;
            }
            _ => return Err("invalid peer proposal".into()),
        }
        j.set(BotState::WaitingChildren, Phase::Idle);
        self.sync_mission_tasks_with(&j.task.conversation_id, Some(j));
        Ok(())
    }

    pub(super) fn apply_observe_steer(
        &mut self,
        j: &mut Job,
        mut child: Job,
        id: &str,
        text: &str,
    ) -> Result<()> {
        self.append_from(&mut child, text, None)?;
        if child.task.target.starts_with("agent:") {
            if let Some(last) = child
                .task
                .steer_receipts
                .as_mut()
                .and_then(|r| r.last_mut())
            {
                last.revision = Some(j.context.revision);
            }
        } else {
            child.parent_revision = Some(j.context.revision);
        }
        let recipient = child.task.target.clone();
        self.event(
            &mut child,
            BotKind::Message,
            text,
            &j.task.target,
            &recipient,
        );
        j.audit.push(json!({"action":"supplement_queued","revision":j.context.revision,"child":id,"seq":child.seq,"at":now()}));
        self.save(child);
        Ok(())
    }

    pub(super) fn finish_observe_spawn(
        &mut self,
        j: &mut Job,
        mut child: Job,
        target: &str,
        objective: &str,
        text: &str,
        has_objective: bool,
    ) {
        self.emit(&mut child, BotKind::Delegate, objective);
        j.reviews.insert(
            child.task.task_id.clone(),
            review::Review::new(&child, true, j.context.revision),
        );
        let child_id = child.task.task_id.clone();
        self.save(child);
        self.record_mission_decision(
            &j.task.conversation_id,
            format!("spawn_child {child_id} -> {target}"),
        );
        if !text.trim().is_empty() && has_objective {
            self.progress(j, text, true);
        }
    }

    pub(super) fn apply_observe_redelegate(
        &mut self,
        j: &mut Job,
        old_id: &str,
        old: &Job,
        target: &str,
        objective: &str,
        text: &str,
    ) -> Result<()> {
        if !old.task.state.terminal() {
            self.cancel(old_id);
            if self.jobs[old_id].task.state != BotState::Cancelled {
                return Err("child cancellation not confirmed".into());
            }
        }
        let mut replacement = self.replacement_child(j, old, target, objective.to_string())?;
        replacement.task.retry_of = Some(old_id.to_string());
        self.emit(&mut replacement, BotKind::Delegate, objective);
        j.reviews.insert(
            replacement.task.task_id.clone(),
            review::Review::new(&replacement, true, j.context.revision),
        );
        let new_id = replacement.task.task_id.clone();
        self.save(replacement);
        self.record_mission_decision(
            &j.task.conversation_id,
            format!("cancel_and_redelegate {old_id} -> {new_id} ({target})"),
        );
        if !text.trim().is_empty() {
            self.progress(j, text, true);
        }
        Ok(())
    }

    pub(super) fn finish_observe_retry(
        &mut self,
        j: &mut Job,
        old_id: &str,
        mut replacement: Job,
        next_retry: u32,
        objective: &str,
        text: &str,
    ) {
        replacement.task.retry_of = Some(old_id.to_string());
        replacement.task.retry_count = Some(next_retry);
        self.emit(&mut replacement, BotKind::Delegate, objective);
        j.reviews.insert(
            replacement.task.task_id.clone(),
            review::Review::new(&replacement, true, j.context.revision),
        );
        let new_id = replacement.task.task_id.clone();
        self.save(replacement);
        if let Some(prev) = self.jobs.get_mut(old_id) {
            prev.task.successor_id = Some(new_id.clone());
        }
        self.record_mission_decision(
            &j.task.conversation_id,
            format!("retry_child {old_id} -> {new_id} (attempt {next_retry})"),
        );
        if !text.trim().is_empty() {
            self.progress(j, text, true);
        }
    }

    pub(super) fn apply_observe_answer_child(
        &mut self,
        j: &mut Job,
        mut child: Job,
        child_id: &str,
        text: &str,
    ) -> Result<()> {
        self.append_from(&mut child, text, None)?;
        let recipient = child.task.target.clone();
        self.event(
            &mut child,
            BotKind::Message,
            text,
            &j.task.target,
            &recipient,
        );
        self.save(child);
        self.record_mission_decision(&j.task.conversation_id, format!("answer_child {child_id}"));
        Ok(())
    }
}
