//! A retry has a new request and execution tree. Preserve the requirement and
//! original provenance, never adopt a foreign child as a live receipt.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Prior {
    parent: String,
    task: String,
    receipt_revision: Option<i64>,
    definition_version: Option<u32>,
    evidence: Option<String>,
}

impl Review {
    pub(super) fn history<'a>(&'a self, a: &Account, j: &Job) -> Option<&'a str> {
        let prior = self.prior.as_ref()?;
        let peer = self.target.strip_prefix("bot:")?;
        if self.revision != j.context.revision
            || !a.targets(j).contains(&self.target)
            || Some(a.active(peer).ok()?.version) != prior.definition_version
            || prior.receipt_revision? <= a.memory_cutoff(peer)
        {
            return None;
        }
        prior.evidence.as_deref()
    }

    pub(super) fn prior_task(&self) -> Option<&str> {
        self.prior.as_ref().map(|p| p.task.as_str())
    }

    pub(super) fn prior_revision(&self) -> Option<i64> {
        self.prior.as_ref().and_then(|p| p.receipt_revision)
    }
}

impl Account {
    pub(crate) fn inherit_reviews(&self, previous: &mut Job, next: &mut Job) -> Result<()> {
        self.adopt_legacy_reviews(previous);
        let required_count = previous.reviews.values().filter(|r| r.required).count();
        let missing_failure = previous
            .task
            .failure
            .as_ref()
            .is_some_and(|f| f.code == "REQUIRED_REVIEW_MISSING");
        // A partially evicted legacy tree can retain only the successful
        // child. A missing-review failure cannot be reconstructed from that.
        let missing_accounted_for = previous.reviews.iter().any(|(key, r)| {
            r.required && !self.peer(previous, key, r).is_some_and(Self::has_result)
        });
        if previous
            .task
            .required_reviews
            .is_some_and(|n| n as usize > required_count)
            || missing_failure && !missing_accounted_for
        {
            return Err(
                "Original review requirements could not be verified. Start a new request.".into(),
            );
        }
        for (key, plan) in previous.reviews.iter().filter(|(_, r)| r.required) {
            let mut inherited = plan.clone();
            if inherited.id.is_empty() {
                inherited.id = id();
            }
            if plan.prior.is_none() {
                let peer = self.peer(previous, key, plan);
                if inherited.objective.is_empty() {
                    inherited.objective =
                        peer.map(|p| p.task.objective.clone()).unwrap_or_default();
                }
                // No immutable version proof exists for files or external
                // actions on a new execution. Only pure Bot evidence can be
                // offered to the model, and still needs explicit acceptance.
                let pure = peer.filter(|p| {
                    Self::has_result(p)
                        && !p.external()
                        && p.config.workspace.is_empty()
                        && p.observations.is_empty()
                        && p.material_reads.is_empty()
                        && p.reviews.is_empty()
                        && p.input.is_empty()
                        && !p.audit.iter().any(|r| {
                            matches!(r["action"].as_str(), Some("tool" | "delegate" | "message"))
                        })
                        && previous.observations.is_empty()
                        && previous.config.workspace.is_empty()
                        && previous.material_reads.is_empty()
                        && plan.revision == previous.context.revision
                });
                inherited.prior = Some(Prior {
                    parent: previous.task.task_id.clone(),
                    task: key.clone(),
                    receipt_revision: peer.and_then(|p| p.task.revision),
                    definition_version: pure.map(|p| p.config.version),
                    evidence: pure.map(|p| p.task.result.clone()),
                });
            }
            if inherited.objective.trim().is_empty() {
                return Err("Original review objective unavailable. Verify the record before starting a new request.".into());
            }
            let logical = inherited.id.clone();
            next.audit
                .push(json!({"action":"review_inherited","review_id":logical,
                "source":previous.task.task_id,"receipt":inherited.prior_task(),
                "input_revision":inherited.revision,"at":now()}));
            if next.reviews.insert(logical, inherited).is_some() {
                return Err("Ambiguous review lineage".into());
            }
        }
        Ok(())
    }

    pub(crate) fn await_review_confirmation(&mut self, j: &mut Job) {
        self.request_clarification(j,"REVIEW_CONFIRMATION_REQUIRED",
            "仍缺必要复核，尚未重新委派。请确认要补做的项目，可能产生费用。 / Required review outstanding. Confirm the specific review before another potentially paid call.");
    }

    pub(crate) fn missing_inherited_review(&self, j: &Job) -> bool {
        j.reviews
            .values()
            .any(|r| r.required && r.prior.is_some() && r.history(self, j).is_none())
    }

    // Explicit user action, never called by the model or scheduler. Reuse the
    // delegated objective without sending the coordinator's history or notes.
    pub(crate) fn retry_review(&mut self, j: &mut Job, cmd: &BotControl) -> Result<()> {
        if cmd.operation_id.is_none()
            || cmd.expected_revision.is_none()
            || j.task.state != BotState::WaitingInput
            || j.task.budget_block.is_some()
            || !self.valid(j)
        {
            return Err("Review confirmation requires the current task revision".into());
        }
        let choice = cmd.review_id.as_deref().ok_or("missing review id")?;
        let (old, plan) = j
            .reviews
            .iter()
            .find(|(_, p)| p.required && p.id == choice)
            .map(|(key, p)| (key.clone(), p.clone()))
            .ok_or("unknown review")?;
        let objective = self
            .review_objective(j, &plan)
            .ok_or("review objective unavailable")?;
        if !j
            .task
            .pending_reviews
            .iter()
            .flatten()
            .any(|p| p.review_id == choice && p.objective == objective && p.target == plan.target)
            || self
                .jobs
                .get(&old)
                .is_some_and(|p| !p.task.state.terminal())
            || !self.targets(j).contains(&plan.target)
        {
            return Err("Review no longer available".into());
        }
        let mut child = if let Some(previous) = self.jobs.get(plan.prior_task().unwrap_or(&old)) {
            self.replacement_child(j, previous, &plan.target, objective)?
        } else {
            self.prepare_child(j, &plan.target, objective)?
        };
        if !self.valid(&child) {
            return Err("Review permission changed".into());
        }
        let new_id = child.task.task_id.clone();
        if plan.prior.is_some() {
            j.reviews.remove(&old);
        } else if let Some(r) = j.reviews.get_mut(&old) {
            // Keep the original child represented, so legacy reconstruction
            // cannot reintroduce a second obligation for the same attempt.
            r.required = false;
        }
        j.audit.push(
            json!({"action":"review_reassigned","review_id":choice,"previous":old,
            "child":new_id,"revision":j.context.revision,"at":now()}),
        );
        child.parent_revision = Some(j.context.revision);
        j.reviews.insert(
            new_id,
            Review {
                id: plan.id,
                target: plan.target.clone(),
                objective: child.task.objective.clone(),
                required: true,
                revision: j.context.revision,
                prior: None,
            },
        );
        let text = child.task.objective.clone();
        self.event(
            &mut child,
            BotKind::Delegate,
            &text,
            &j.task.target,
            &plan.target,
        );
        self.save(child);
        j.set(BotState::WaitingChildren, Phase::Idle);
        Ok(())
    }
}

impl Account {
    // Only a user-confirmed reissue may include these entire new instructions.
    // The exact text shown for approval is compared again at commit.
    fn review_objective(&self, j: &Job, plan: &Review) -> Option<String> {
        if plan.objective.trim().is_empty() {
            return None;
        }
        let mut task = plan.objective.clone();
        let mut revision = plan.revision;
        for (&index, source) in &j.context.sources {
            let Some(at) = source.user_revision().filter(|n| *n > plan.revision) else {
                continue;
            };
            if Some(at) != revision.checked_add(1) {
                return None;
            }
            task.push('\n');
            task.push_str(j.input.get(index)?);
            revision = at;
        }
        (revision == j.context.revision && task.len() <= 65536).then_some(task)
    }

    pub(crate) fn project_reviews(&self, j: &mut Job) {
        j.task.requirements_revision = Some(j.parent_revision.unwrap_or(j.context.revision));
        let mut required = 0;
        let mut satisfied = 0;
        let mut pending = Vec::new();
        for (key, r) in &j.reviews {
            if !r.required {
                continue;
            }
            required += 1;
            let peer = self.peer(j, key, r);
            let has_evidence = peer.is_some_and(Self::has_result) || r.history(self, j).is_some();
            let checked = !r.needs_recheck(j)
                || j.audit
                    .iter()
                    .rev()
                    .find(|v| {
                        v["action"] == "review_applicability"
                            && v["task_id"] == *key
                            && v["to"] == j.context.revision
                            && v["from"] == r.revision
                    })
                    .is_some_and(|v| v["accepted"] == true);
            if has_evidence && checked {
                satisfied += 1;
            } else if j.task.state == BotState::WaitingInput
                && !r.id.is_empty()
                && self.targets(j).contains(&r.target)
                && peer.is_none_or(|p| p.task.state.terminal())
                && (r.prior.is_none()
                    || !has_evidence
                    || j.audit
                        .iter()
                        .any(|v| v["action"] == "review_applicability" && v["task_id"] == *key))
            {
                if let Some(objective) = self.review_objective(j, r) {
                    pending.push(BotReviewObligation {
                        review_id: r.id.clone(),
                        target: r.target.clone(),
                        objective,
                    });
                }
            }
        }
        j.task.required_reviews = Some(required);
        j.task.satisfied_reviews = Some(satisfied);
        j.task.pending_reviews = (!pending.is_empty()).then_some(pending);
    }
}
