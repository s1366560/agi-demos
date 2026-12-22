//! Keep delegation obligations separate from the model's bounded context.
//! The model chooses the plan and judges the evidence. A missing receipt
//! cannot be replaced by a claim that the review succeeded.
use super::*;
mod retry;
use agistack_contracts::recovery::{FailureDomain, FailureInfo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Review {
    #[serde(default)]
    id: String,
    #[serde(default)]
    objective: String,
    #[serde(default)]
    prior: Option<retry::Prior>,
    pub target: String,
    pub required: bool,
    #[serde(default)]
    pub revision: u32,
}

impl Review {
    pub(super) fn new(child: &Job, required: bool, revision: u32) -> Self {
        Self {
            id: id(),
            target: child.task.target.clone(),
            objective: child.task.objective.clone(),
            required,
            revision,
            prior: None,
        }
    }

    fn needs_recheck(&self, parent: &Job) -> bool {
        self.required && (self.prior.is_some() || self.revision != parent.context.revision)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Language {
    Zh,
    En,
}

impl Job {
    // Never mark an original-only assignment as covering a later supplement.
    pub(super) fn delegated_revision(&self, text: &str) -> u32 {
        if self.input.is_empty() {
            // The initial snapshot may itself have a nonzero revision.
            return self.context.revision;
        }
        let mut covered = 0u32;
        for (&index, source) in &self.context.sources {
            if let Some(revision) = source.user_revision() {
                if Some(revision) != covered.checked_add(1)
                    || !self
                        .input
                        .get(index)
                        .and_then(|s| s.strip_prefix("Additional instructions: "))
                        .is_some_and(|s| text.contains(s))
                {
                    break;
                }
                covered = revision;
            }
        }
        covered
    }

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
            (0, 1.., Some("zh")) => Some(Language::Zh),
            (0, 1.., Some("en")) => Some(Language::En),
            _ => None,
        };
    }
}

impl Account {
    // The tree of an active job stays resident even when old messages are
    // paged out. Also cover in-flight jobs persisted before plans were pinned.
    pub(super) fn adopt_legacy_reviews(&self, parent: &mut Job) {
        for j in self.jobs.values().filter(|j| {
            j.task.parent_task_id.as_ref() == Some(&parent.task.task_id)
                && j.task.request_id == parent.task.request_id
                && j.task.root_task_id == parent.task.root_task_id
                && j.task.conversation_id == parent.task.conversation_id
        }) {
            let plan = parent
                .reviews
                .entry(j.task.task_id.clone())
                .or_insert_with(|| Review::new(j, true, 0));
            if plan.id.is_empty() {
                plan.id = id();
            }
            if plan.objective.is_empty() && plan.target == j.task.target {
                plan.objective.clone_from(&j.task.objective);
            }
        }
    }

    fn peer<'a>(&'a self, parent: &Job, id: &str, review: &Review) -> Option<&'a Job> {
        self.jobs.get(id).filter(|child| {
            let t = &child.task;
            let allowed_route = if child.room_post_request {
                self.valid_room_post_child(parent, child)
            } else {
                t.conversation_id == parent.task.conversation_id
                    && self.targets(parent).contains(&review.target)
            };
            review.prior.is_none()
                && allowed_route
                && self.active(&t.bot_id).is_ok_and(|live| {
                    child.archived_grants(self, live) && self.grants_still_valid_for(child, live)
                })
                && t.task_id == id
                && t.parent_task_id.as_ref() == Some(&parent.task.task_id)
                && t.root_task_id == parent.task.root_task_id
                && t.request_id == parent.task.request_id
                && t.target == review.target
        })
    }

    pub(super) fn review_context(&self, parent: &Job) -> Vec<Value> {
        parent.reviews.iter().map(|(id, review)| {
            let receipt = self.peer(parent,id,review);
            let evidence = receipt.filter(|p|Self::has_result(p)).map(|p|p.task.result.as_str())
                .or_else(||review.history(self,parent));
            json!({"task_id":id, "target":review.target, "required":review.required,
                "input_revision":review.revision,"needs_recheck":review.needs_recheck(parent),
                "historical":review.prior.is_some(),"source_task_id":review.prior_task(),
                "evidence":evidence,
                "receipt_revision":receipt.and_then(|p|p.task.revision).or_else(||review.prior_revision()),
                "state":receipt.map(|p|p.task.state), "has_result":evidence.is_some()})
        }).collect()
    }

    // The model evaluates applicability. A bare verified=true cannot silently
    // transfer a receipt to changed requirements, even after a restart.
    pub(super) fn stale_review(&mut self, parent: &mut Job, d: &Value) -> bool {
        let mut stale = false;
        for (id, review) in &parent.reviews {
            if !review.needs_recheck(parent) {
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
            if review.required
                && !peer.is_some_and(Self::has_result)
                && review.history(self, parent).is_none()
            {
                blocked.push(review.target.as_str());
            }
        }
        if blocked.is_empty() || action == "ask" {
            return false;
        }
        if parent.task.retry_of.is_some() {
            self.await_review_confirmation(parent);
            return true;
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
                if pending.is_empty() {
                    format!("{sender} {status}。")
                } else {
                    format!("{sender} {status}。还在等待 {names} 的确认。")
                }
            }
            Language::En => {
                let status = match state {
                    BotState::Completed => "returned a result for review",
                    BotState::Failed => "reported a failure",
                    BotState::Cancelled => "was cancelled",
                    _ => "has an unconfirmed outcome",
                };
                if pending.is_empty() {
                    format!("{sender} {status}.")
                } else {
                    format!("{sender} {status}. Still pending confirmation from {names}.")
                }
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
            "request":parent.task.request_id,"revision":parent.context.revision,"source_seq":child.seq,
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
