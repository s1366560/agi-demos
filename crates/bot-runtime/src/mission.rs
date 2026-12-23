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
        let active_refs: std::collections::BTreeSet<String> = if is_root {
            self.jobs
                .values()
                .filter(|j| {
                    j.task.conversation_id == conversation_id
                        && j.task.control != Some(true)
                        && !j.task.state.terminal()
                })
                .flat_map(|j| {
                    j.context
                        .origin
                        .as_deref()
                        .into_iter()
                        .chain(j.context.sources.values().filter_map(|s| s.user_ref()))
                        .map(str::to_owned)
                })
                .collect()
        } else {
            std::collections::BTreeSet::new()
        };
        let ts = now();
        let ledger = self
            .missions
            .entry(conversation_id.to_string())
            .or_insert_with(|| BotMissionLedger {
                conversation_id: conversation_id.to_string(),
                ..Default::default()
            });
        ledger.revision = ledger.revision.saturating_add(1);
        if is_root {
            for req in &mut ledger.requirements {
                if req.status == RequirementStatus::Active
                    && req
                        .source_message_id
                        .as_deref()
                        .is_none_or(|mid| !active_refs.contains(mid))
                {
                    req.status = RequirementStatus::Superseded;
                }
            }
        }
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

    pub(super) fn mark_mission_completed(
        &mut self,
        conversation_id: &str,
        origin_message_id: Option<&str>,
    ) {
        let Some(ledger) = self.missions.get_mut(conversation_id) else {
            return;
        };
        let mut changed = false;
        if let Some(origin) = origin_message_id {
            for req in &mut ledger.requirements {
                if req.status == RequirementStatus::Active
                    && req.source_message_id.as_deref() == Some(origin)
                {
                    req.status = RequirementStatus::Satisfied;
                    changed = true;
                }
            }
        }
        if changed {
            ledger.updated_at = now();
        }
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
        self.sync_mission_tasks_with(conversation_id, None);
    }

    pub(super) fn sync_mission_tasks_with(&mut self, conversation_id: &str, current: Option<&Job>) {
        let Some(ledger) = self.missions.get_mut(conversation_id) else {
            return;
        };
        let skip_id = current.map(|j| j.task.task_id.as_str());
        let mut nodes: Vec<TrackedTaskNode> = self
            .jobs
            .values()
            .filter(|j| skip_id != Some(j.task.task_id.as_str()))
            .chain(current)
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

    #[cfg(test)]
    pub(super) fn mission_context(&self, conversation_id: &str) -> Option<Value> {
        self.mission_context_for(conversation_id, "")
    }

    pub(super) fn mission_context_for(&self, conversation_id: &str, bot_id: &str) -> Option<Value> {
        let ledger = self.missions.get(conversation_id)?;
        if ledger.active_goal.is_empty() && ledger.requirements.is_empty() {
            return None;
        }
        let part_cutoff = if bot_id.is_empty() {
            0
        } else {
            self.history_cutoff(bot_id, conversation_id)
        };
        let active_tasks: Vec<&TrackedTaskNode> = if part_cutoff > 0 {
            ledger
                .active_tasks
                .iter()
                .filter(|node| {
                    self.jobs
                        .get(&node.task_id)
                        .is_some_and(|job| job.history_before > part_cutoff)
                })
                .collect()
        } else {
            ledger.active_tasks.iter().collect()
        };
        let cutoff_rev = conversation_id
            .strip_prefix("room:")
            .and_then(|room_id| self.room_mission_cutoffs.get(room_id))
            .and_then(|map| map.get(bot_id))
            .copied()
            .unwrap_or(0);
        if cutoff_rev == 0 {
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
            return Some(json!({
                "revision": ledger.revision,
                "active_goal": ledger.active_goal,
                "requirements": active_reqs,
                "active_tasks": active_tasks,
                "decisions": ledger.decisions,
            }));
        }
        if ledger.revision <= cutoff_rev {
            return None;
        }
        let filtered: Vec<&RequirementEntry> = ledger
            .requirements
            .iter()
            .filter(|r| r.revision > cutoff_rev)
            .collect();
        if filtered.is_empty() {
            return None;
        }
        let active_goal = filtered
            .last()
            .map(|r| clip(&r.text, 512))
            .unwrap_or_default();
        let active_reqs: Vec<Value> = filtered
            .into_iter()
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
            "active_goal": active_goal,
            "requirements": active_reqs,
            "active_tasks": active_tasks,
            "decisions": Vec::<String>::new(),
        }))
    }
}
