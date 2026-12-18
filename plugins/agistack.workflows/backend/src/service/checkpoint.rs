//! Persist the completed prefix, including all parallel siblings. A decision can
//! advance it only while the caller, session, resolved roots and definition match.
use super::*;
use agistack_workflows_contracts::WorkflowDecision;
use chrono::Utc;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod signed;

const WAIT: &str = "awaiting_approval";

#[derive(Clone, Copy)]
pub(crate) struct RunIdentity<'a> {
    pub caller: (&'a str, &'a str),
    // Tenant owning the session, host project, persistent session generation.
    pub instance: Option<(&'a str, &'a str, i64)>,
}

impl<'a> From<(&'a str, &'a str)> for RunIdentity<'a> {
    fn from(caller: (&'a str, &'a str)) -> Self {
        Self {
            caller,
            instance: None,
        }
    }
}

impl WorkflowService {
    pub(crate) async fn run_as<'a>(
        &self,
        workflow_id: &str,
        sid: &str,
        roots: &[std::path::PathBuf],
        identity: impl Into<RunIdentity<'a>>,
        decision: Option<&WorkflowDecision>,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let identity = identity.into();
        let owner = identity.caller;
        if [owner.0, owner.1, sid]
            .iter()
            .any(|id| id.trim().is_empty())
        {
            return Err(stale());
        }
        let def = self
            .scoped_definitions(roots)
            .into_iter()
            .find(|d| d.id == workflow_id)
            .ok_or_else(|| CoreError::Plan("workflow unavailable".into()))?;
        // Preserve the original SQLite binding byte-for-byte. PostgreSQL
        // decisions and receipts require a proven project and session instance.
        let scope = match identity.instance {
            Some((tenant, project, generation)) => {
                if tenant.trim().is_empty() || project.trim().is_empty() || generation <= 0 {
                    return Err(stale());
                }
                serde_json::to_vec(&("pg", tenant, project, generation, owner, sid, roots, &def))
            }
            None => serde_json::to_vec(&(owner, sid, roots, &def)),
        }
        .map_err(|_| CoreError::Plan("invalid workflow context".into()))?;
        let binding = format!("{:x}", Sha256::digest(scope));
        self.run_definition(&def, sid, executor, &binding, decision)
            .await
    }

    pub(super) async fn run_definition(
        &self,
        def: &WorkflowDefinition,
        sid: &str,
        executor: &dyn WorkflowExecutorPort,
        binding: &str,
        decision: Option<&WorkflowDecision>,
    ) -> CoreResult<WorkflowRunResult> {
        let (mut result, start, claim) = if let Some(decision) = decision {
            let (res, start) = self.settle(def, sid, binding, decision)?;
            let Some(start) = start else {
                return Ok(res);
            };
            (
                res.clone(),
                start,
                Some((res, decision.approval_call_id.as_str())),
            )
        } else {
            (
                WorkflowRunResult {
                    run_id: format!("wf-{}", Uuid::new_v4().simple()),
                    workflow_id: def.id.clone(),
                    session_id: sid.into(),
                    status: "running".into(),
                    steps: vec![],
                    checkpoint: None,
                },
                0,
                None,
            )
        };
        for (index, step) in def.steps.iter().enumerate().skip(start) {
            let mut batch = execute_step(step, sid, executor).await;
            let status = aggregate(&batch);
            if status == WAIT {
                for gate in batch.iter_mut().filter(|s| s.kind == "approval_gate") {
                    let mut payload: Value =
                        serde_json::from_str(&gate.output).map_err(|_| stale())?;
                    payload["binding"] = json!(binding);
                    payload["next"] = json!(index + 1);
                    gate.output = payload.to_string();
                }
            }
            result.steps.extend(batch);
            if status != "completed" {
                result.status = status.into();
                self.record(&result, claim)?;
                return Ok(result);
            }
        }
        result.status = "completed".into();
        self.record(&result, claim)?;
        Ok(result)
    }

    fn record(
        &self,
        run: &WorkflowRunResult,
        claim: Option<(WorkflowRunResult, &str)>,
    ) -> CoreResult<()> {
        let mut guard = self.inner.write().map_err(|_| stale())?;
        if let Some((expected, call_id)) = claim {
            if !transition(&mut guard, &expected, run, call_id)? {
                return Err(stale());
            }
        } else {
            if let Some(store) = &guard.persistence {
                store.save_workflow_run(run, Utc::now().timestamp_millis())?;
            } else if run.status == WAIT || run.checkpoint.is_some() {
                guard.checkpoints.insert(run.run_id.clone(), run.clone());
            }
            remember(&mut guard, run);
        }
        Ok(())
    }

    fn settle(
        &self,
        def: &WorkflowDefinition,
        sid: &str,
        binding: &str,
        decision: &WorkflowDecision,
    ) -> CoreResult<(WorkflowRunResult, Option<usize>)> {
        if decision.run_id.trim().is_empty() || decision.approval_call_id.trim().is_empty() {
            return Err(stale());
        }
        let mut guard = self.inner.write().map_err(|_| stale())?;
        let call_id = decision.approval_call_id.as_str();
        let verdict = if decision.approve {
            "completed"
        } else {
            "rejected"
        };
        // A different service instance may have claimed this gate since our read.
        // On conflict revalidate the committed checkpoint before returning a receipt.
        for _ in 0..2 {
            let current = load(&guard, &decision.run_id, None)?;
            let (gate, next) = validate(&current, def, sid, binding, decision)?;
            if current.steps[gate].status == verdict {
                let receipt = load(&guard, &decision.run_id, Some(call_id))?;
                let (index, _) = validate(&receipt, def, sid, binding, decision)?;
                if receipt.status == "running" || receipt.steps[index].status != verdict {
                    return Err(stale());
                }
                return Ok((receipt, None));
            }
            if current.status != WAIT || current.steps[gate].status != WAIT {
                return Err(stale());
            }
            let mut run = current.clone();
            run.steps[gate].status = verdict.into();
            update_summaries(&mut run)?;
            run.status = if !decision.approve {
                "rejected"
            } else if run.steps.iter().any(|s| s.status == WAIT) {
                WAIT
            } else if next == def.steps.len() {
                "completed"
            } else {
                "running"
            }
            .into();
            if transition(&mut guard, &current, &run, call_id)? {
                let start = (run.status == "running").then_some(next);
                return Ok((run, start));
            }
        }
        Err(stale())
    }
}

fn validate(
    run: &WorkflowRunResult,
    def: &WorkflowDefinition,
    sid: &str,
    binding: &str,
    decision: &WorkflowDecision,
) -> CoreResult<(usize, usize)> {
    if run.run_id != decision.run_id || run.session_id != sid || run.workflow_id != def.id {
        return Err(stale());
    }
    let mut found = None;
    for (index, gate) in run
        .steps
        .iter()
        .enumerate()
        .filter(|(_, s)| s.kind == "approval_gate")
    {
        let data: Value = serde_json::from_str(&gate.output).map_err(|_| stale())?;
        if data["approval_call_id"] != decision.approval_call_id {
            continue;
        }
        if found.is_some() || data["binding"] != binding {
            return Err(stale());
        }
        let next = data["next"]
            .as_u64()
            .and_then(|i| usize::try_from(i).ok())
            .filter(|&i| i > 0 && i <= def.steps.len())
            .ok_or_else(stale)?;
        let mut prefix = Vec::new();
        for (top, step) in def.steps[..next].iter().enumerate() {
            flatten_step(step, top + 1, &mut prefix);
        }
        let Some((position, WorkflowStep::ApprovalGate { id, prompt })) = prefix.get(index) else {
            return Err(stale());
        };
        if *position != next
            || id != &gate.step_id
            // A signed run binds the rendered prompt in the verified prefix.
            || (run.checkpoint.is_none() && data["prompt"] != *prompt)
            || prefix.len() > run.steps.len()
            || (gate.status == WAIT && prefix.len() != run.steps.len())
        {
            return Err(stale());
        }
        found = Some((index, next));
    }
    found.ok_or_else(stale)
}

// execute_step emits the children first, followed by their parallel summary.
fn flatten_step<'a>(
    step: &'a WorkflowStep,
    next: usize,
    prefix: &mut Vec<(usize, &'a WorkflowStep)>,
) {
    if let WorkflowStep::Parallel { branches, .. } = step {
        for branch in branches {
            flatten_step(branch, next, prefix);
        }
    }
    prefix.push((next, step));
}

fn update_summaries(run: &mut WorkflowRunResult) -> CoreResult<()> {
    for index in 0..run.steps.len() {
        let (prefix, rest) = run.steps.split_at_mut(index);
        let step = &mut rest[0];
        if step.kind == "parallel" && step.status == WAIT {
            let mut data: Value = serde_json::from_str(&step.output).map_err(|_| stale())?;
            let count = data["branches"].as_array().ok_or_else(stale)?.len();
            let start = prefix.len().checked_sub(count).ok_or_else(stale)?;
            let branches = &prefix[start..];
            step.status = aggregate(branches).into();
            data["branches"] = summary_json(branches);
            step.output = data.to_string();
        }
    }
    Ok(())
}

fn stale() -> CoreError {
    CoreError::Plan("approval unavailable or stale".into())
}

fn load(state: &WorkflowState, id: &str, call: Option<&str>) -> CoreResult<WorkflowRunResult> {
    if let Some(store) = &state.persistence {
        return store.load_workflow_run(id, call)?.ok_or_else(stale);
    }
    match call {
        None => state.checkpoints.get(id),
        Some(call) => state.receipts.get(&(id.into(), call.into())),
    }
    .cloned()
    .ok_or_else(stale)
}

fn transition(
    state: &mut WorkflowState,
    expected: &WorkflowRunResult,
    next: &WorkflowRunResult,
    call_id: &str,
) -> CoreResult<bool> {
    if let Some(store) = &state.persistence {
        if !store.compare_and_set_workflow_run(expected, next, call_id)? {
            return Ok(false);
        }
    } else {
        if state.checkpoints.get(&expected.run_id) != Some(expected) {
            return Ok(false);
        }
        state.checkpoints.insert(next.run_id.clone(), next.clone());
        state
            .receipts
            .insert((next.run_id.clone(), call_id.into()), next.clone());
    }
    remember(state, next);
    Ok(true)
}

fn remember(state: &mut WorkflowState, result: &WorkflowRunResult) {
    if state.persistence.is_some() {
        return;
    }
    state.runs.retain(|r| r.run_id != result.run_id);
    state.runs.insert(0, result.clone());
    state.runs.truncate(100);
}

fn aggregate(outcomes: &[WorkflowStepOutcome]) -> &'static str {
    ["failed", "cancelled", "rejected", WAIT]
        .into_iter()
        .find(|status| outcomes.iter().any(|s| s.status == *status))
        .unwrap_or("completed")
}

fn summary_json(steps: &[WorkflowStepOutcome]) -> Value {
    Value::Array(
        steps
            .iter()
            .map(|o| json!({"step_id":o.step_id,"status":o.status}))
            .collect(),
    )
}

fn leaf(id: &str, kind: &str, output: CoreResult<String>) -> WorkflowStepOutcome {
    let (status, output) = match output {
        Ok(output) => ("completed", output),
        Err(err) if err.is_cancelled() => ("cancelled", "Execution cancelled".into()),
        Err(_) => ("failed", "Execution failed".into()),
    };
    WorkflowStepOutcome {
        step_id: id.into(),
        kind: kind.into(),
        status: status.into(),
        output,
    }
}

fn execute_step<'a>(
    step: &'a WorkflowStep,
    sid: &'a str,
    executor: &'a dyn WorkflowExecutorPort,
) -> futures::future::BoxFuture<'a, Vec<WorkflowStepOutcome>> {
    Box::pin(async move {
        match step {
            WorkflowStep::AgentPrompt {
                id,
                prompt,
                preset_id,
            } => vec![leaf(
                id,
                "agent_prompt",
                executor
                    .run_agent_prompt(sid, prompt, preset_id.as_deref())
                    .await,
            )],
            WorkflowStep::PtcScript {
                id,
                source,
                allowed_tools,
            } => vec![leaf(
                id,
                "ptc_script",
                executor
                    .run_ptc_script(sid, id, source, allowed_tools)
                    .await,
            )],
            WorkflowStep::Parallel { id, branches } => {
                let settled = futures::future::join_all(
                    branches.iter().map(|b| execute_step(b, sid, executor)),
                )
                .await;
                let mut combined: Vec<_> = settled.into_iter().flatten().collect();
                combined.push(WorkflowStepOutcome {
                    step_id: id.clone(),
                    kind: "parallel".into(),
                    status: aggregate(&combined).into(),
                    output: json!({"branches":summary_json(&combined)}).to_string(),
                });
                combined
            }
            WorkflowStep::ApprovalGate { id, prompt } => vec![WorkflowStepOutcome {
                step_id: id.clone(),
                kind: "approval_gate".into(),
                status: WAIT.into(),
                output: json!({"approval_call_id":executor.request_gate_approval(sid,id,prompt),
                    "prompt":prompt,"paused_at_ms":Utc::now().timestamp_millis()})
                .to_string(),
            }],
        }
    })
}
