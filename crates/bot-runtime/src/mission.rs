//! Persistent conversation-scoped MissionLedger so the coordinator Bot never
//! loses user goals, versioned requirements, or active child task state across
//! turns, concurrent messages, or context compaction.
use super::*;

const MAX_REQUIREMENTS: usize = 24;
const MAX_TRACKED_TASKS: usize = 32;
const MAX_DECISIONS: usize = 16;

impl Account {
    pub(super) fn record_mission_requirement(
        &mut self,
        conversation_id: &str,
        message_id: Option<String>,
        text: &str,
        is_root: bool,
    ) {
        let trimmed = text.trim();
        if conversation_id.is_empty() || trimmed.is_empty() {
            return;
        }
        let ts = now();
        let ledger = self
            .missions
            .entry(conversation_id.to_string())
            .or_insert_with(|| BotMissionLedger {
                conversation_id: conversation_id.to_string(),
                ..Default::default()
            });
        ledger.revision = ledger.revision.saturating_add(1);
        if ledger.active_goal.is_empty() || is_root {
            ledger.active_goal = clip(trimmed, 512);
        }
        ledger.requirements.push(RequirementEntry {
            revision: ledger.revision,
            source_message_id: message_id,
            text: clip(trimmed, 1024),
            status: RequirementStatus::Active,
            created_at: ts,
        });
        if ledger.requirements.len() > MAX_REQUIREMENTS {
            let excess = ledger.requirements.len() - MAX_REQUIREMENTS;
            ledger.requirements.drain(..excess);
        }
        ledger.updated_at = ts;
        self.sync_mission_tasks(conversation_id);
    }

    pub(super) fn record_mission_decision(&mut self, conversation_id: &str, note: String) {
        if conversation_id.is_empty() || note.trim().is_empty() {
            return;
        }
        let ledger = self
            .missions
            .entry(conversation_id.to_string())
            .or_insert_with(|| BotMissionLedger {
                conversation_id: conversation_id.to_string(),
                ..Default::default()
            });
        ledger.decisions.push(clip(&note, 320));
        if ledger.decisions.len() > MAX_DECISIONS {
            let excess = ledger.decisions.len() - MAX_DECISIONS;
            ledger.decisions.drain(..excess);
        }
        ledger.updated_at = now();
    }

    pub(super) fn sync_mission_tasks(&mut self, conversation_id: &str) {
        let Some(ledger) = self.missions.get_mut(conversation_id) else {
            return;
        };
        let mut nodes: Vec<TrackedTaskNode> = self
            .jobs
            .values()
            .filter(|j| {
                j.task.conversation_id == conversation_id
                    && j.task.control != Some(true)
                    && (!j.task.state.terminal() || j.task.state == BotState::Failed)
            })
            .map(|j| TrackedTaskNode {
                task_id: j.task.task_id.clone(),
                parent_task_id: j.task.parent_task_id.clone(),
                target: j.task.target.clone(),
                objective: clip(&j.task.objective, 256),
                state: j.task.state,
                retry_count: j.task.retry_count.unwrap_or(0),
                last_heartbeat_ms: j.task.last_heartbeat_ms,
                side_effects_possible: j.task.side_effects_possible.unwrap_or(false),
                summary: clip(
                    if !j.task.result.is_empty() {
                        &j.task.result
                    } else {
                        &j.task.progress
                    },
                    256,
                ),
            })
            .collect();
        nodes.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        if nodes.len() > MAX_TRACKED_TASKS {
            nodes.truncate(MAX_TRACKED_TASKS);
        }
        ledger.active_tasks = nodes;
        ledger.updated_at = now();
    }

    pub(super) fn mission_context(&self, conversation_id: &str) -> Option<Value> {
        let ledger = self.missions.get(conversation_id)?;
        if ledger.active_goal.is_empty() && ledger.requirements.is_empty() {
            return None;
        }
        let active_reqs: Vec<Value> = ledger
            .requirements
            .iter()
            .rev()
            .take(8)
            .rev()
            .map(|r| {
                json!({
                    "revision": r.revision,
                    "status": r.status,
                    "text": r.text,
                })
            })
            .collect();
        Some(json!({
            "revision": ledger.revision,
            "active_goal": ledger.active_goal,
            "requirements": active_reqs,
            "active_tasks": ledger.active_tasks,
            "decisions": ledger.decisions,
        }))
    }
}
