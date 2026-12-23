//! Bridge response ingestion extracted from worker.rs to keep modules compact.
use super::*;

impl Account {
    pub(super) fn apply_bridge(&mut self, j: &mut Job, reply: &Value) {
        if self.acp_not_started(j, reply) {
            return;
        }
        if let Some(baseline) = reply.get("baseline") {
            j.baseline = Some(baseline.clone());
        }
        let text = reply["text"].as_str().unwrap_or_default();
        let approval = reply["approval_id"].as_str();
        let status = reply["status"].as_str();
        j.observe_steer(reply);
        let changes = reply["changes"].as_array().is_some_and(|c| !c.is_empty());
        if status == Some("completed")
            && (reply["accepted"] == false || !changes && text.trim().is_empty())
        {
            self.finish(
                j,
                BotState::Unknown,
                "Missing delegated completion evidence.",
            );
            return;
        }
        if !j.peer_accepted
            && !j.stopping()
            && reply["accepted"] != false
            && matches!(status, Some("running" | "waiting_approval" | "completed"))
        {
            j.peer_accepted = true;
            self.emit(j, BotKind::Accepted, "");
        }
        match status {
            Some("running" | "waiting_approval") if j.stopping() => {
                j.set(BotState::Cancelling, Phase::Bridge("poll".into()));
                j.due += 150;
            }
            Some("waiting_intervention") => {
                // Unknown is deliberately non-terminal and wakes the owner.
                // Do not create an approval or poll a completed transport.
                j.task.approval = None;
                self.finish(j, BotState::Unknown, text);
            }
            Some("completed") if changes => {
                if let Err(reason) = self.propose_changes(j, reply) {
                    self.finish(j, BotState::Unknown, &reason);
                }
            }
            Some("completed") => self.finish(j, BotState::Completed, text),
            Some("cancelled") => self.finish(j, BotState::Cancelled, text),
            Some("failed") => self.finish(j, BotState::Failed, text),
            Some("waiting_approval") if approval.is_some_and(|id| !id.is_empty()) => {
                let repeated = j.awaiting_peer() && j.task.approval_id.as_deref() == approval;
                let details = reply.get("approval_kind").map(|value| BotApproval {
                    target: j.task.target.clone(),
                    kind: match value.as_str() {
                        Some("question") => BotApprovalKind::Question,
                        Some("peer") => BotApprovalKind::Peer,
                        _ => BotApprovalKind::Unknown,
                    },
                    ..Default::default()
                });
                if repeated && (j.task.approval_text != text || j.task.approval != details) {
                    self.finish(
                        j,
                        BotState::Unknown,
                        "Agent changed an outstanding approval.",
                    );
                    return;
                }
                j.task.approval_id = approval.map(String::from);
                j.task.approval = details;
                j.task.approval_text = text.into();
                j.set(BotState::WaitingApproval, Phase::Bridge("poll".into()));
                j.due += 2000;
                if !repeated {
                    self.emit(j, BotKind::Approval, text);
                    self.wake_owner(j, text);
                }
            }
            Some("running") => {
                j.task.approval_id = None;
                j.task.approval_text.clear();
                self.progress(j, text, false);
                let next = if j.prepare_steer() { "steer" } else { "poll" };
                j.set(BotState::Running, Phase::Bridge(next.into()));
                j.due += if next == "poll" && j.has_recent_heartbeat(now()) {
                    5_000
                } else {
                    500
                };
            }
            _ => self.finish(
                j,
                BotState::Unknown,
                if text.is_empty() {
                    "Check delegated outcome"
                } else {
                    text
                },
            ),
        }
    }
}
