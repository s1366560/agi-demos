//! Keep delegation obligations separate from the model's bounded context.
//! The model chooses the plan and judges the evidence. A missing receipt
//! cannot be replaced by a claim that the review succeeded.
use super::*;
use agistack_contracts::recovery::{FailureDomain, FailureInfo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Review {
    pub target: String,
    pub required: bool,
    #[serde(default)]
    pub revision: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Language {
    Zh,
    En,
}

impl Job {
    fn label(&self) -> String {
        if self.external() {
            return self.task.target.clone();
        }
        clip(&self.config.name, 80)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(super) fn plan_reports(&mut self, d: &Value, count: usize) {
        self.report_first = match (self.depth, count, d["report_first"].as_str()) {
            (0, 2.., Some("zh")) => Some(Language::Zh),
            (0, 2.., Some("en")) => Some(Language::En),
            _ => None,
        };
    }
}

impl Account {
    // The tree of an active job stays resident even when old messages are
    // paged out. Also cover in-flight jobs persisted before plans were pinned.
    pub(super) fn adopt_legacy_reviews(&self, parent: &mut Job) {
        for j in self
            .jobs
            .values()
            .filter(|j| j.task.parent_task_id.as_ref() == Some(&parent.task.task_id))
        {
            parent
                .reviews
                .entry(j.task.task_id.clone())
                .or_insert_with(|| Review {
                    target: j.task.target.clone(),
                    required: true,
                    revision: 0,
                });
        }
    }

    fn peer<'a>(&'a self, parent: &Job, id: &str, review: &Review) -> Option<&'a Job> {
        self.jobs.get(id).filter(|child| {
            let t = &child.task;
            t.task_id == id
                && t.parent_task_id.as_ref() == Some(&parent.task.task_id)
                && t.root_task_id == parent.task.root_task_id
                && t.request_id == parent.task.request_id
                && t.target == review.target
        })
    }

    pub(super) fn review_context(&self, parent: &Job) -> Vec<Value> {
        parent.reviews.iter().map(|(id, review)| {
            let receipt = self.peer(parent,id,review);
            json!({"task_id":id, "target":review.target, "required":review.required,
                "input_revision":review.revision,"needs_recheck":review.required && review.revision!=parent.context.revision,
                "evidence":receipt.filter(|p|Self::has_result(p)).map(|p|p.task.result.as_str()),
                "receipt_revision":receipt.and_then(|p|p.task.revision),
                "state":receipt.map(|p|p.task.state), "has_result":receipt.is_some_and(Self::has_result)})
        }).collect()
    }

    // The model evaluates applicability. A bare verified=true cannot silently
    // transfer a receipt to changed requirements, even after a restart.
    pub(super) fn stale_review(&mut self, parent: &mut Job, d: &Value) -> bool {
        let mut stale = false;
        for (id, review) in &parent.reviews {
            if !review.required || review.revision == parent.context.revision {
                continue;
            }
            let mut checks = d["review_applicability"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|v| v["task_id"].as_str() == Some(id.as_str()));
            let applies = checks.next().and_then(|v| v["applies"].as_bool());
            let valid = applies == Some(true) && checks.next().is_none();
            stale |= !valid;
            parent.audit.push(json!({"action":"review_applicability","task_id":id,
                "from":review.revision,"to":parent.context.revision,"applies":applies,"accepted":valid}));
        }
        if stale {
            parent.set(BotState::WaitingInput, Phase::Idle);
            let note="补充要求与原复核依据尚未核对。请确认仍适用的输入或安排新的复核。 / Changed requirements need confirmation against the prior review.";
            self.emit(parent, BotKind::Input, note);
            self.wake_owner(parent, note);
        }
        stale
    }
    fn has_result(peer: &Job) -> bool {
        peer.task.state == BotState::Completed && !peer.task.result.trim().is_empty()
    }

    // Check before accepting a proposal, saving an artifact, updating memory
    // or dispatching another action. Never replay a blocked external review.
    pub(super) fn blocked_review(&mut self, parent: &mut Job, action: &str, text: &str) -> bool {
        if parent.reviews.is_empty() {
            return false;
        }
        let mut blocked = Vec::new();
        for (id, review) in &parent.reviews {
            let peer = self.peer(parent, id, review);
            if peer.is_some_and(|p| !p.task.state.terminal()) {
                parent.set(BotState::WaitingChildren, Phase::Idle);
                return true;
            }
            if review.required && !peer.is_some_and(Self::has_result) {
                blocked.push(review.target.as_str());
            }
        }
        if blocked.is_empty() || action == "ask" {
            return false;
        }
        let targets = blocked.join(", ");
        parent
            .audit
            .push(json!({"action":"review_blocked","missing":blocked,"at":now()}));
        let reason = if action == "fail" && !text.trim().is_empty() {
            text.to_owned()
        } else {
            format!("Required review incomplete ({targets}). Check the delegation records for partial results.")
        };
        parent.task.failure = Some(
            FailureInfo::new(FailureDomain::Coordination, "REQUIRED_REVIEW_MISSING")
                .operation(parent.task.request_id.clone()),
        );
        self.publish_outcome(parent, BotState::Failed, &reason);
        true
    }

    /// Execute the coordinator's one-shot reporting decision in the very
    /// transaction that records the first receipt. Never quote peer output.
    pub(super) fn report_receipt(&mut self, parent: &mut Job, child: &Job) -> bool {
        let state = child.task.state;
        if !state.terminal() && state != BotState::Unknown {
            return false;
        }
        let Some(language) = parent.report_first.take() else {
            return false;
        };
        if !self.valid(parent) {
            return false;
        }
        let pending = self
            .jobs
            .values()
            .filter(|p| {
                p.task.parent_task_id.as_ref() == Some(&parent.task.task_id)
                    && !p.task.state.terminal()
            })
            .collect::<Vec<_>>();
        if pending.is_empty() {
            return false;
        }
        let names = pending
            .iter()
            .map(|p| p.label())
            .collect::<Vec<_>>()
            .join(", ");
        let sender = child.label();
        let report = match language {
            Language::Zh => {
                let status = match state {
                    BotState::Completed => "已返回结果，尚待验收",
                    BotState::Failed => "执行失败",
                    BotState::Cancelled => "已取消",
                    _ => "执行结果待核实",
                };
                format!("{sender} {status}。还在等待 {names} 的确认。")
            }
            Language::En => {
                let status = match state {
                    BotState::Completed => "returned a result for review",
                    BotState::Failed => "reported a failure",
                    BotState::Cancelled => "was cancelled",
                    _ => "has an unconfirmed outcome",
                };
                format!("{sender} {status}. Still pending confirmation from {names}.")
            }
        };
        let others = pending
            .iter()
            .map(|p| p.task.task_id.clone())
            .collect::<Vec<_>>();
        // The one-shot plan guards against duplicates, including after a
        // restart. Stream fragments arriving next use the normal cooldown.
        self.record_progress(parent, &report, true);
        parent.last_observed_at = now();
        parent.audit.push(
            json!({"action":"first_report","seq":parent.seq,"child":child.task.task_id,
            "pending":others,"state":state,"at":now()}),
        );
        parent.record(
            context::Kind::Status,
            Some(child.task.task_id.clone()),
            format!("Already reported to the user: {report}"),
        );
        true
    }
}
