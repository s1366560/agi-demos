//! The first decision for a chat message can answer a previous question.
//! A question is model-authored context. Only the incoming user text becomes
//! a requirement and may be forwarded to a collaborator.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Question {
    pub message_id: String,
    pub seq: i64,
    pub text: String,
}

impl Question {
    pub(super) fn from_event(e: &BotEnvelope) -> Self {
        // Keep the proposed default at the end of longer questions.
        let text = if e.payload.text.chars().count() > 1536 {
            let end = e.payload.text.chars().rev().take(768).collect::<Vec<_>>();
            format!(
                "{} … {}",
                clip(&e.payload.text, 768),
                end.iter().rev().collect::<String>()
            )
        } else {
            e.payload.text.clone()
        };
        Self {
            message_id: e.message_id.clone(),
            seq: e.seq,
            text,
        }
    }
}

impl Account {
    pub(super) fn open_question(&self, job: &Job) -> Option<Question> {
        if job.task.state != BotState::WaitingInput
            || job.task.pending_control.is_some()
            || job.task.budget_block.is_some()
            || job.context.pending_reminder
            || job.context.pending_preference_zh.is_some()
            || job.task.control == Some(true)
            || job.context.billed.is_some()
        {
            return None;
        }
        let id = job.last_message_id.as_ref()?;
        if let Some(q) = &job.context.question {
            return (q.message_id == *id).then(|| q.clone());
        }
        // Older records: require both the structured ask decision and its
        // exact visible event. Never infer a question from a progress string.
        if job.audit.last()?["action"] != "ask" {
            return None;
        }
        self.events
            .iter()
            .rev()
            .find(|e| {
                &e.message_id == id
                    && e.task_id == job.task.task_id
                    && e.kind == BotKind::Input
                    && e.in_chat()
            })
            .map(Question::from_event)
    }

    pub(super) fn question_for(&self, incoming: &Job, target: &Job) -> Option<Question> {
        if target.task.state != BotState::WaitingInput
            || !incoming.can_route_control()
            || incoming.steps > 1
            || !incoming.mentions.is_empty()
            || incoming.context.origin.is_none()
            || incoming.context.revision != 0
            || target.once_workspace
            || target.task.routine_id.is_some()
            || target.depth != 0
            || target.task.parent_task_id.is_some()
            || target.task.conversation_id != incoming.task.conversation_id
            || target.task.bot_id != incoming.task.bot_id
            || target.task.memory_receipt.is_some()
            || !self.valid(target)
            || self.missing_inherited_review(target)
        {
            return None;
        }
        let q = self.open_question(target)?;
        (q.seq < incoming.history_before && q.seq > self.memory_cutoff(&incoming.config.id))
            .then_some(q)
    }

    // Consume only a reply to a question actually shown on this invocation.
    // Operation, revision and authorization are checked again by route_control.
    pub(super) fn answer_question(&mut self, j: &mut Job, d: &Value) -> Result<bool> {
        let Some(link) = d["reply_to_question"].as_str() else {
            return Ok(false);
        };
        if link == "independent" {
            // A conflicting append must not silently answer an open question.
            if d["action"] == "append"
                && d["task_id"]
                    .as_str()
                    .is_some_and(|id| j.context.offered_questions.contains_key(id))
            {
                self.request_clarification(
                    j,
                    "QUESTION_CONFLICT",
                    "这条补充是给哪个请求的？ / Which request is this for?",
                );
                return Ok(true);
            }
            return Ok(false);
        }
        if j.context.offered_questions.is_empty() || !j.can_route_control() {
            return Err("No question was offered".into());
        }
        let candidates: Vec<_> = j
            .context
            .offered_questions
            .iter()
            .filter_map(|(id, event)| {
                let target = self.jobs.get(id)?;
                let q = self.question_for(j, target)?;
                (q.message_id == *event
                    && j.offered_revisions.get(id) == Some(&target.task.revision?))
                .then(|| id.clone())
            })
            .collect();
        if link == "ambiguous" {
            // The existing target picker applies the original words exactly once.
            j.context.offered_tasks = Some(candidates);
            self.route_control(j, "append", &json!({}))?;
        } else if candidates.iter().any(|id| id == link)
            && d["task_id"]
                .as_str()
                .is_none_or(|s| s.is_empty() || s == link)
        {
            self.route_control(j, "append", &json!({"task_id":link}))?;
        } else {
            self.request_clarification(
                j,
                "QUESTION_CHANGED",
                "原问题已更新，请查看最新回复。 / The question changed. Check the latest reply.",
            );
        }
        Ok(true)
    }
}
