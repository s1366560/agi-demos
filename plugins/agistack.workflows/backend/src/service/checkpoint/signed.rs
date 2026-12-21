//! The active route may be newer than the run. Read the private checkpoint
//! before choosing a policy. Neither a request nor a guest can select a package.
use super::*;
#[cfg(test)]
mod attention_tests;
mod owner;
use agistack_workflows_contracts::{RunWorkflowRequest, WorkflowCheckpoint};
use std::path::PathBuf;

struct Scope<'a> {
    sid: &'a str,
    roots: &'a [PathBuf],
    identity: RunIdentity<'a>,
    session_identity: Option<&'a str>,
}

fn digest(value: impl serde::Serialize) -> CoreResult<String> {
    let bytes = serde_json::to_vec(&value).map_err(|_| stale())?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

impl Scope<'_> {
    fn binding(&self, id: &str, cp: &WorkflowCheckpoint) -> CoreResult<String> {
        let (tenant, user) = self.identity.caller;
        if [tenant, user, self.sid, id, &cp.artifact]
            .iter()
            .any(|id| id.trim().is_empty())
            || self
                .identity
                .instance
                .is_some_and(|(t, p, g)| t.trim().is_empty() || p.trim().is_empty() || g <= 0)
            || digest(&cp.definition)? != cp.definition_digest
        {
            return Err(stale());
        }
        let binding = digest((
            id,
            tenant,
            user,
            self.identity.instance,
            self.sid,
            self.roots,
            &cp.artifact,
            &cp.definition_digest,
            &cp.resolved_digest,
            &cp.input,
        ))?;
        // Keep pre-journal local signatures readable. Shared runs also bind the
        // authorized project and session creation token, even without documents.
        match self.session_identity {
            Some("") => Err(stale()),
            Some(token) => digest((&binding, token)),
            None => Ok(binding),
        }
    }

    // Discovery and detail reads require the same proof of ownership. A signed
    // checkpoint must never fall back to the weaker pre-snapshot format.
    fn verify_read(
        &self,
        service: &WorkflowService,
        run: &WorkflowRunResult,
        id: &str,
    ) -> CoreResult<()> {
        if run.checkpoint.is_some() {
            return self.verify(run, id).map(|_| ());
        }
        if run.run_id != id || run.session_id != self.sid || !operations::tracked(run) {
            return Err(stale());
        }
        let (def, binding) =
            service.bound_definition(&run.workflow_id, self.sid, self.roots, self.identity)?;
        retry_index(run, &def, &binding).map(|_| ())
    }

    fn verify<'a>(
        &self,
        run: &'a WorkflowRunResult,
        id: &str,
    ) -> CoreResult<&'a WorkflowCheckpoint> {
        let cp = run.checkpoint.as_ref().ok_or_else(stale)?;
        if run.session_id != self.sid
            || run.run_id != id
            || run.workflow_id != cp.definition.id
            || cp.binding != self.binding(id, cp)?
            || cp.progress_digest != progress(run)?
        {
            return Err(stale());
        }
        Ok(cp)
    }
}

fn progress(run: &WorkflowRunResult) -> CoreResult<String> {
    let cp = run.checkpoint.as_ref().ok_or_else(stale)?;
    digest((&cp.binding, &run.status, &run.steps))
}

pub(super) fn seal(run: &mut WorkflowRunResult) -> CoreResult<()> {
    let hash = progress(run)?;
    run.checkpoint.as_mut().ok_or_else(stale)?.progress_digest = hash;
    Ok(())
}

// A policy may format prompts. Arbitrary executable edits and extra grants
// require a newly authorized definition, including inside parallel branches.
fn compatible(original: &[WorkflowStep], resolved: &[WorkflowStep]) -> bool {
    use WorkflowStep::{AgentPrompt, ApprovalGate, Parallel};
    original.len() == resolved.len()
        && original.iter().zip(resolved).all(|(a, b)| match (a, b) {
            (
                Parallel { id, branches },
                Parallel {
                    id: other,
                    branches: children,
                },
            ) => id == other && compatible(branches, children),
            (
                AgentPrompt { id, preset_id, .. },
                AgentPrompt {
                    id: other,
                    preset_id: p,
                    ..
                },
            ) => id == other && preset_id == p,
            (ApprovalGate { id, .. }, ApprovalGate { id: other, .. }) => id == other,
            _ => a == b,
        })
}

async fn resolve(
    cp: &WorkflowCheckpoint,
    executor: &dyn WorkflowExecutorPort,
) -> CoreResult<WorkflowDefinition> {
    let raw = executor
        .policy(
            &cp.artifact,
            "workflow.prepare",
            json!({
                "definition":&cp.definition, "input":&cp.input
            }),
        )
        .await?;
    let def: WorkflowDefinition = serde_json::from_value(raw)
        .map_err(|_| CoreError::Plan("invalid workflow definition or input".into()))?;
    if def.id != cp.definition.id || !compatible(&cp.definition.steps, &def.steps) {
        return Err(stale());
    }
    Ok(def)
}

impl WorkflowService {
    pub(crate) fn policy_in_use(&self, artifact: &str) -> CoreResult<bool> {
        let guard = self.inner.read().map_err(|_| stale())?;
        if let Some(store) = &guard.persistence {
            return store.workflow_policy_in_use(artifact);
        }
        Ok(guard.checkpoints.values().any(|r| {
            matches!(r.status.as_str(), "running" | WAIT | RESUME)
                && r.checkpoint
                    .as_ref()
                    .is_some_and(|c| c.artifact == artifact)
        }))
    }

    pub(super) fn read_run(
        &self,
        id: &str,
        receipt: Option<&str>,
    ) -> CoreResult<WorkflowRunResult> {
        let guard = self.inner.read().map_err(|_| stale())?;
        load(&guard, id, receipt)
    }

    pub(crate) async fn attention(
        &self,
        sid: &str,
        roots: &[PathBuf],
        identity: RunIdentity<'_>,
    ) -> CoreResult<Vec<agistack_workflows_contracts::WorkflowIssueDto>> {
        let scope = Scope {
            sid,
            roots,
            identity,
            session_identity: self.writer.as_ref().map(|w| w.session_identity.as_str()),
        };
        let mut issues = Vec::new();
        let mut consider = |run: WorkflowRunResult| {
            if matches!(run.status.as_str(), "failed" | "interrupted" | RESUME)
                && scope.verify_read(self, &run, &run.run_id).is_ok()
            {
                issues.push(agistack_workflows_contracts::WorkflowIssueDto {
                    run_id: run.run_id,
                    status: run.status,
                });
            }
            Ok(())
        };
        if let Some(writer) = &self.writer {
            writer.visit_latest(sid, &mut consider).await?;
        } else {
            // Legacy binding checks read the service again. Drop its read
            // guard before visiting persisted or in-memory runs.
            let (store, runs) = {
                let guard = self.inner.read().map_err(|_| stale())?;
                match &guard.persistence {
                    Some(store) => (Some(Arc::clone(store)), Vec::new()),
                    None => (
                        None,
                        guard
                            .runs
                            .iter()
                            .filter(|r| r.session_id == sid)
                            .cloned()
                            .collect(),
                    ),
                }
            };
            if let Some(store) = store {
                store.visit_session_workflow_runs(sid, &mut consider)?;
            } else {
                runs.into_iter().try_for_each(&mut consider)?;
            }
        }
        Ok(issues)
    }

    pub(crate) fn inspect(
        &self,
        sid: &str,
        roots: &[PathBuf],
        identity: RunIdentity<'_>,
        id: &str,
    ) -> CoreResult<WorkflowRunResult> {
        let result = self.read_run(id, None)?;
        let scope = Scope {
            sid,
            roots,
            identity,
            session_identity: self.writer.as_ref().map(|w| w.session_identity.as_str()),
        };
        scope.verify_read(self, &result, id)?;
        Ok(result)
    }

    pub(crate) async fn run_signed(
        &self,
        (workflow_id, sid): (&str, &str),
        roots: &[PathBuf],
        identity: RunIdentity<'_>,
        request: RunWorkflowRequest,
        artifact: &str,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let scope = Scope {
            sid,
            roots,
            identity,
            session_identity: self.writer.as_ref().map(|w| w.session_identity.as_str()),
        };
        if let Some(id) = request.resume_run_id.as_deref() {
            if request.input.is_some() || request.decision.is_some() {
                return Err(stale());
            }
            let current = self.read_run(id, None)?;
            if current.checkpoint.is_none() {
                return self
                    .resume_as(workflow_id, sid, roots, identity, id, executor)
                    .await;
            }
            let cp = scope.verify(&current, id)?;
            if current.workflow_id != workflow_id {
                return Err(stale());
            }
            let def = resolve(cp, executor).await?;
            if digest(&def)? != cp.resolved_digest {
                return Err(stale());
            }
            let start = retry_index(&current, &def, &cp.binding)?;
            operations::validate_request(&current, executor)?;
            let mut owner = self.claim(id)?;
            let mut claimed = current.clone();
            claimed.status = "running".into();
            seal(&mut claimed)?;
            self.advance_once(&current, &claimed, None).await?;
            owner.arm();
            return self.advance(claimed, &def, start, None, executor).await;
        }
        if let Some(decision) = request.decision.as_ref() {
            let mut current = self.read_run(&decision.run_id, None)?;
            if current.checkpoint.is_none() && request.input.is_none() {
                // Pre-snapshot runs retain the original, exact definition binding.
                return self
                    .run_as(workflow_id, sid, roots, identity, Some(decision), executor)
                    .await;
            }
            for _ in 0..2 {
                let cp = scope.verify(&current, &decision.run_id)?;
                if current.workflow_id != workflow_id
                    || request.input.as_ref().is_some_and(|v| v != &cp.input)
                {
                    return Err(stale());
                }
                let (gate, next) = validate(&current, &cp.definition, sid, &cp.binding, decision)?;
                let verdict = if decision.approve {
                    "completed"
                } else {
                    "rejected"
                };
                let call_id = decision.approval_call_id.as_str();
                if current.steps[gate].status == verdict {
                    // Reads of past receipts never re-evaluate or re-execute.
                    let receipt = self.read_run(&decision.run_id, Some(call_id))?;
                    let saved = scope.verify(&receipt, &decision.run_id)?;
                    let (index, _) =
                        validate(&receipt, &cp.definition, sid, &cp.binding, decision)?;
                    if saved.binding != cp.binding
                        || receipt.status == "running"
                        || receipt.steps[index].status != verdict
                    {
                        return Err(stale());
                    }
                    return Ok(receipt);
                }
                if current.status != WAIT || current.steps[gate].status != WAIT {
                    return Err(stale());
                }
                if is_approval_gate_expired(&current.steps[gate], Utc::now().timestamp_millis()) {
                    return Err(CoreError::Plan("approval gate expired".into()));
                }
                let def = resolve(cp, executor).await?;
                if digest(&def)? != cp.resolved_digest {
                    return Err(stale());
                }
                let mut claimed = current.clone();
                claimed.steps[gate].status = verdict.into();
                update_summaries(&mut claimed)?;
                let siblings = claimed.steps.iter().any(|step| step.status == WAIT);
                let more = next < def.steps.len();
                let reply = executor
                    .policy(
                        &cp.artifact,
                        "workflow.decision",
                        json!({"approve":decision.approve,"siblings":siblings,"more":more}),
                    )
                    .await?;
                let status = reply["status"].as_str().ok_or_else(stale)?;
                if reply["gate"] != verdict
                    || !match status {
                        "rejected" => !decision.approve,
                        WAIT => decision.approve && siblings,
                        "running" => decision.approve && !siblings && more,
                        "completed" => decision.approve && !siblings && !more,
                        _ => false,
                    }
                {
                    return Err(stale());
                }
                claimed.status = status.into();
                seal(&mut claimed)?;
                let mut owner = if status == "running" {
                    Some(self.claim(&claimed.run_id)?)
                } else {
                    None
                };
                let won = {
                    let mut guard = self.inner.write().map_err(|_| stale())?;
                    transition(&mut guard, &current, &claimed, call_id)?
                };
                if won {
                    if let Some(writer) = &self.writer {
                        writer.write(&claimed, Some(call_id)).await?;
                    }
                    if status != "running" {
                        return Ok(claimed);
                    }
                    owner.as_mut().ok_or_else(stale)?.arm();
                    return self
                        .advance(claimed, &def, next, Some(call_id), executor)
                        .await;
                }
                current = self.read_run(&decision.run_id, None)?;
            }
            return Err(stale());
        }
        let definition = self
            .scoped_definitions(roots)
            .into_iter()
            .find(|d| d.id == workflow_id)
            .ok_or_else(|| CoreError::Plan("workflow unavailable".into()))?;
        let run_id = format!("wf-{}", Uuid::new_v4().simple());
        let mut cp = WorkflowCheckpoint {
            definition_digest: digest(&definition)?,
            definition,
            artifact: artifact.into(),
            input: request.input.unwrap_or_default(),
            resolved_digest: String::new(),
            binding: String::new(),
            progress_digest: String::new(),
        };
        let def = resolve(&cp, executor).await?;
        cp.resolved_digest = digest(&def)?;
        cp.binding = scope.binding(&run_id, &cp)?;
        let mut first = WorkflowRunResult {
            run_id,
            workflow_id: workflow_id.into(),
            session_id: sid.into(),
            status: if def.steps.is_empty() {
                "completed"
            } else {
                "running"
            }
            .into(),
            steps: vec![],
            checkpoint: Some(cp),
        };
        seal(&mut first)?;
        let mut owner = self.claim(&first.run_id)?;
        self.record(&first).await?;
        owner.arm();
        self.advance(first, &def, 0, None, executor).await
    }

    async fn advance(
        &self,
        mut current: WorkflowRunResult,
        def: &WorkflowDefinition,
        start: usize,
        call: Option<&str>,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let mut offset: usize = def.steps[..start].iter().map(width).sum();
        for (i, step) in def.steps.iter().enumerate().skip(start) {
            let binding = current
                .checkpoint
                .as_ref()
                .ok_or_else(stale)?
                .binding
                .clone();
            let send = self
                .reserve_operations(&mut current, step, executor, (i, offset), &binding, call)
                .await?;
            let cp = current.checkpoint.as_ref().ok_or_else(stale)?;
            let saved = current.steps.get(offset..).ok_or_else(stale)?;
            let mut batch = execute_step(step, &current.session_id, executor, saved, send).await;
            mark_retry(&mut batch, i, &cp.binding);
            let more = i + 1 < def.steps.len();
            let result = executor
                .policy(
                    &cp.artifact,
                    "workflow.advance",
                    json!({
                        "states":batch.iter().map(|s| &s.status).collect::<Vec<_>>(), "more":more
                    }),
                )
                .await;
            let expected = match aggregate(&batch) {
                "completed" if more => "running",
                other => other,
            };
            // Effects already happened. If policy evaluation is unavailable
            // or violates the protocol, persist the results without unlocking
            // another step or leaving a claim permanently in "running".
            let status = if result.as_ref().ok().and_then(Value::as_str) == Some(expected) {
                expected
            } else {
                for gate in batch
                    .iter_mut()
                    .filter(|step| step.kind == "approval_gate" && step.status == WAIT)
                {
                    gate.status = "failed".into();
                }
                "failed"
            };
            for gate in batch.iter_mut().filter(|s| s.kind == "approval_gate") {
                let mut payload: Value = serde_json::from_str(&gate.output).map_err(|_| stale())?;
                payload["binding"] = json!(cp.binding);
                payload["next"] = json!(i + 1);
                gate.output = payload.to_string();
            }
            let mut updated = current.clone();
            updated.steps.truncate(offset);
            updated.steps.extend(batch);
            offset = updated.steps.len();
            updated.status = status.into();
            if status == "failed" {
                update_summaries(&mut updated)?;
            }
            seal(&mut updated)?;
            self.advance_once(&current, &updated, call).await?;
            current = updated;
            if status != "running" {
                break;
            }
        }
        Ok(current)
    }

    pub(super) async fn advance_once(
        &self,
        expected: &WorkflowRunResult,
        updated: &WorkflowRunResult,
        call: Option<&str>,
    ) -> CoreResult<()> {
        if let Some(writer) = &self.writer {
            writer.write(updated, call).await?;
        }
        let mut guard = self.inner.write().map_err(|_| stale())?;
        if let Some(call) = call {
            if !transition(&mut guard, expected, updated, call)? {
                return Err(stale());
            }
        } else if let Some(store) = &guard.persistence {
            if !store.advance_workflow_run(expected, updated)? {
                return Err(stale());
            }
        } else {
            if guard.checkpoints.get(&expected.run_id) != Some(expected) {
                return Err(stale());
            }
            guard
                .checkpoints
                .insert(updated.run_id.clone(), updated.clone());
            remember(&mut guard, updated);
        }
        Ok(())
    }
}
