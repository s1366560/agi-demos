//! Per-supplement receipts. A worker lease authorizes one submission only.
//! After an interrupted call the durable descriptor permits read-only polling.
use super::*;
use sha2::{Digest, Sha256};

impl Job {
    pub(crate) fn queue_steer(&mut self, text: &str) {
        let supported = self.agent_run_id.is_some();
        self.task
            .steer_receipts
            .get_or_insert_default()
            .push(BotSteerReceipt {
                steer_id: id(),
                revision: None,
                status: if supported {
                    BotSteerStatus::Queued
                } else {
                    BotSteerStatus::Rejected
                },
            });
        if supported {
            self.followups.push(text.into());
        }
    }

    fn steer_head(&self) -> Option<AgentSteer> {
        let receipts = self.task.steer_receipts.as_ref()?;
        let entry = receipts.get(receipts.len().checked_sub(self.followups.len())?)?;
        Some(AgentSteer {
            steer_id: entry.steer_id.clone(),
            task_id: self.task.task_id.clone(),
            target: self.task.target.clone(),
            run_id: self.agent_run_id.clone()?,
            revision: entry.revision,
            digest: format!("{:x}", Sha256::digest(self.followups.first()?.as_bytes())),
        })
    }

    pub(crate) fn prepare_steer(&mut self) -> bool {
        if self.pending_steer.is_some() || !self.task.target.starts_with("agent:") {
            return false;
        }
        self.pending_steer = self.steer_head();
        self.pending_steer.is_some()
    }

    pub(crate) fn bridge_command(&self, action: &str) -> Value {
        // Legacy jobs have no pinned identity. Neither a query nor a stale
        // submission may fall back to using the original task as a supplement.
        let steer = self.pending_steer.as_ref().filter(|s| {
            matches!(action, "steer" | "poll") && Some(*s) == self.steer_head().as_ref()
        });
        let verb = match action {
            "deny" => "approve",
            "steer" if steer.is_some() => "steer_submit",
            "steer" => "poll",
            _ => action,
        };
        let message = match verb {
            "steer_submit" => &self.followups[0],
            "poll" if steer.is_some() || action == "steer" => "",
            _ => &self.task.objective,
        };
        let mut payload = json!({
            "action": verb,
            "target": self.task.target,
            "task_id": self.task.task_id,
            "conversation_id": self.task.conversation_id,
            "root_task_id": self.task.root_task_id,
            "parent_task_id": self.task.parent_task_id,
            "message": message,
            "approved": action == "approve",
            "answer": self.answer,
            "approval_id": self.task.approval_id,
        });
        if verb == "start" && self.agent_run_id.is_some() {
            payload["run_id"] = json!(self.agent_run_id);
        }
        if let Some(steer) = steer {
            payload["steer"] = json!(steer);
        }
        payload
    }

    pub(crate) fn observe_steer(&mut self, reply: &Value) {
        let Some(expected) = self.pending_steer.as_ref() else {
            return;
        };
        if self.steer_head().as_ref() != Some(expected)
            || !matches!(&self.phase, Phase::Bridge(a) if matches!(a.as_str(),"steer"|"poll"))
        {
            return;
        }
        let matched = reply["steer"] == json!(expected);
        // Only one head is ever submitted. Its splice must follow the
        // previously confirmed splice in the same private run.
        let seq = reply["steer_event_seq"].as_u64();
        let status = match reply["steer_status"].as_str().filter(|_| matched) {
            Some("accepted") if seq.is_some_and(|s| self.fresh_splice(expected, s)) => {
                BotSteerStatus::Accepted
            }
            Some("rejected") => BotSteerStatus::Rejected,
            Some("queued") if reply["status"] == "running" => BotSteerStatus::Queued,
            _ => BotSteerStatus::Unknown,
        };
        let Some(receipt) = self
            .task
            .steer_receipts
            .as_mut()
            .and_then(|rows| rows.iter_mut().find(|r| r.steer_id == expected.steer_id))
        else {
            return;
        };
        if receipt.status != status {
            receipt.status = status;
            self.audit.push(
                json!({"action":"steer_receipt","steer_id":expected.steer_id,
                "run_id":expected.run_id,"revision":expected.revision,"status":status,
                "event_seq":seq.filter(|_|status == BotSteerStatus::Accepted),"at":now()}),
            );
        }
        if matches!(status, BotSteerStatus::Accepted | BotSteerStatus::Rejected) {
            if let (BotSteerStatus::Accepted, Some(revision)) = (status, expected.revision) {
                self.parent_revision = Some(revision.max(self.parent_revision.unwrap_or_default()));
            }
            self.followups.remove(0);
            self.pending_steer = None;
        }
    }

    fn fresh_splice(&self, expected: &AgentSteer, seq: u64) -> bool {
        let previous = self.audit.iter().rev().find(|row| {
            row["action"] == "steer_receipt"
                && row["run_id"] == expected.run_id
                && row["status"] == "accepted"
        });
        seq > 0
            && previous.is_none_or(|row| row["event_seq"].as_u64().is_some_and(|prev| seq > prev))
    }

    pub(crate) fn close_steers(&mut self) {
        let Some(rows) = self.task.steer_receipts.as_mut() else {
            return;
        };
        for row in rows
            .iter_mut()
            .filter(|r| r.status == BotSteerStatus::Queued)
        {
            row.status = if self
                .pending_steer
                .as_ref()
                .is_some_and(|s| s.steer_id == row.steer_id)
            {
                BotSteerStatus::Unknown
            } else {
                BotSteerStatus::Rejected
            };
        }
    }
}
