//! Persist the completed prefix, including all parallel siblings. A decision can
//! advance it only while the caller, session, resolved roots and definition match.
use super::*;
use agistack_workflows_contracts::WorkflowDecision;
use chrono::Utc;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const RESUME: &str = "resumable";
const WAIT: &str = "awaiting_approval";

impl WorkflowService {
    pub(crate) async fn run_as(
        &self,
        workflow_id: &str,
        sid: &str,
        roots: &[std::path::PathBuf],
        owner: (&str, &str),
        decision: Option<&WorkflowDecision>,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let (def, binding) = self.bound_definition(workflow_id, sid, roots, owner)?;
        self.run_definition(&def, sid, executor, &binding, decision)
            .await
    }

    fn bound_definition(
        &self,
        workflow_id: &str,
        sid: &str,
        roots: &[std::path::PathBuf],
        owner: (&str, &str),
    ) -> CoreResult<(WorkflowDefinition, String)> {
        let def = self
            .scoped_definitions(roots)
            .into_iter()
            .find(|d| d.id == workflow_id)
            .ok_or_else(|| CoreError::Plan("workflow unavailable".into()))?;
        let scope = if let Some(writer) = &self.writer {
            serde_json::to_vec(&(owner, sid, roots, &def, &writer.session_identity))
        } else {
            serde_json::to_vec(&(owner, sid, roots, &def))
        }
        .map_err(|_| CoreError::Plan("invalid workflow context".into()))?;
        let binding = format!("{:x}", Sha256::digest(scope));
        Ok((def, binding))
    }

    pub(crate) async fn resume_as(
        &self,
        workflow_id: &str,
        sid: &str,
        roots: &[std::path::PathBuf],
        owner: (&str, &str),
        run_id: &str,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let (def, binding) = self.bound_definition(workflow_id, sid, roots, owner)?;
        let (mut run, start) = {
            let mut state = self.inner.write().map_err(|_| stale())?;
            let mut run = state
                .runs
                .iter()
                .find(|r| {
                    r.run_id == run_id
                        && r.workflow_id == workflow_id
                        && r.session_id == sid
                        && r.status == RESUME
                })
                .cloned()
                .ok_or_else(stale)?;
            let marker = run
                .steps
                .iter()
                .find(|s| s.status == RESUME && s.kind == "agent_prompt")
                .ok_or_else(stale)?;
            let data: Value = serde_json::from_str(&marker.output).map_err(|_| stale())?;
            if data["binding"] != binding {
                return Err(stale());
            }
            let index = data["index"]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .filter(|i| *i < def.steps.len())
                .ok_or_else(stale)?;
            run.status = "running".into();
            persist(&mut state, &run)?;
            (run, index)
        };
        let first = run
            .steps
            .len()
            .checked_sub(width(&def.steps[start]))
            .ok_or_else(stale)?;
        let prior = run.steps.split_off(first);
        self.advance(&def, executor, &binding, run, start, &prior)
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
        let (result, start) = if let Some(decision) = decision {
            let (res, start) = self.settle(def, sid, binding, decision)?;
            if res.status != "running" {
                if let Some(writer) = &self.writer {
                    writer.write(&res).await?;
                }
                return Ok(res);
            }
            (res, start)
        } else {
            (
                WorkflowRunResult {
                    run_id: format!("wf-{}", Uuid::new_v4().simple()),
                    workflow_id: def.id.clone(),
                    session_id: sid.into(),
                    status: "running".into(),
                    steps: vec![],
                },
                0,
            )
        };
        self.advance(def, executor, binding, result, start, &[])
            .await
    }

    async fn advance(
        &self,
        def: &WorkflowDefinition,
        executor: &dyn WorkflowExecutorPort,
        binding: &str,
        mut result: WorkflowRunResult,
        start: usize,
        prior: &[WorkflowStepOutcome],
    ) -> CoreResult<WorkflowRunResult> {
        for (index, step) in def.steps.iter().enumerate().skip(start) {
            let saved = if index == start { prior } else { &[] };
            result.steps.extend_from_slice(saved);
            self.record(&result).await?;
            result.steps.truncate(result.steps.len() - saved.len());
            let mut batch = execute_step(step, &result.session_id, executor, saved).await;
            for leaf in batch
                .iter_mut()
                .filter(|s| s.kind == "agent_prompt" && s.status == RESUME)
            {
                leaf.output = json!({"index":index,"binding":binding}).to_string();
            }
            let status = aggregate(&batch);
            if status == WAIT || status == RESUME {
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
                self.record(&result).await?;
                return Ok(result);
            }
        }
        result.status = "completed".into();
        self.record(&result).await?;
        Ok(result)
    }

    async fn record(&self, run: &WorkflowRunResult) -> CoreResult<()> {
        if let Some(writer) = &self.writer {
            writer.write(run).await?;
        }
        let mut guard = self.inner.write().map_err(|_| stale())?;
        persist(&mut guard, run)
    }

    fn settle(
        &self,
        def: &WorkflowDefinition,
        sid: &str,
        binding: &str,
        decision: &WorkflowDecision,
    ) -> CoreResult<(WorkflowRunResult, usize)> {
        let mut guard = self.inner.write().map_err(|_| stale())?;
        let mut run = guard
            .runs
            .iter()
            .find(|r| {
                r.run_id == decision.run_id
                    && r.session_id == sid
                    && r.workflow_id == def.id
                    && r.status == WAIT
            })
            .cloned()
            .ok_or_else(stale)?;
        let mut next = None;
        for gate in run
            .steps
            .iter_mut()
            .filter(|s| s.kind == "approval_gate" && s.status == WAIT)
        {
            let data: Value = serde_json::from_str(&gate.output).map_err(|_| stale())?;
            if data["binding"] != binding || data["approval_call_id"] != decision.approval_call_id {
                continue;
            }
            next = data["next"]
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .filter(|&i| i > 0 && i <= def.steps.len());
            gate.status = if decision.approve {
                "completed"
            } else {
                "rejected"
            }
            .into();
            break;
        }
        let next = next.ok_or_else(stale)?;
        let mut summary = Vec::new();
        for step in &mut run.steps {
            if step.kind == "parallel" && step.status == WAIT {
                let mut data: Value = serde_json::from_str(&step.output).map_err(|_| stale())?;
                let count = data["branches"].as_array().ok_or_else(stale)?.len();
                let start = summary.len().checked_sub(count).ok_or_else(stale)?;
                let branches = &summary[start..];
                step.status = aggregate(branches).into();
                data["branches"] = summary_json(branches);
                step.output = data.to_string();
            }
            summary.push(step.clone());
        }
        run.status = if !decision.approve {
            "rejected"
        } else if run.steps.iter().any(|s| s.status == WAIT) {
            WAIT
        } else {
            "running"
        }
        .into();
        // Persist consumption before running dependent work, also on restart.
        persist(&mut guard, &run)?;
        Ok((run, next))
    }
}

fn stale() -> CoreError {
    CoreError::Plan("approval unavailable or stale".into())
}

fn persist(state: &mut WorkflowState, result: &WorkflowRunResult) -> CoreResult<()> {
    if let Some(store) = &state.persistence {
        store.save_workflow_run(result, Utc::now().timestamp_millis())?;
    }
    state.runs.retain(|r| r.run_id != result.run_id);
    state.runs.insert(0, result.clone());
    state.runs.truncate(100);
    Ok(())
}

fn aggregate(outcomes: &[WorkflowStepOutcome]) -> &'static str {
    ["failed", "cancelled", "rejected", RESUME, WAIT]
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
        Err(CoreError::ToolRejected(_)) if kind == "agent_prompt" => (RESUME, String::new()),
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

fn width(step: &WorkflowStep) -> usize {
    match step {
        WorkflowStep::Parallel { branches, .. } => 1 + branches.iter().map(width).sum::<usize>(),
        _ => 1,
    }
}

fn execute_step<'a>(
    step: &'a WorkflowStep,
    sid: &'a str,
    executor: &'a dyn WorkflowExecutorPort,
    prior: &'a [WorkflowStepOutcome],
) -> futures::future::BoxFuture<'a, Vec<WorkflowStepOutcome>> {
    Box::pin(async move {
        if prior.last().is_some_and(|out| out.status != RESUME) {
            return prior.to_vec();
        }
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
                let settled = futures::future::join_all(branches.iter().scan(0, |offset, b| {
                    let start = *offset;
                    *offset += width(b);
                    Some(execute_step(
                        b,
                        sid,
                        executor,
                        prior.get(start..*offset).unwrap_or_default(),
                    ))
                }))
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
