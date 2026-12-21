//! Persist the completed prefix, including all parallel siblings. A decision can
//! advance it only while the caller, session, resolved roots and definition match.
use super::*;
use agistack_workflows_contracts::WorkflowDecision;
use chrono::Utc;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

mod operations;
mod signed;
const RESUME: &str = "resumable";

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

enum Settlement {
    Replay(WorkflowRunResult),
    Applied(WorkflowRunResult, Option<usize>),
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
        let (def, binding) = self.bound_definition(workflow_id, sid, roots, identity.into())?;
        self.run_definition(&def, sid, executor, &binding, decision)
            .await
    }

    fn bound_definition(
        &self,
        workflow_id: &str,
        sid: &str,
        roots: &[std::path::PathBuf],
        identity: RunIdentity<'_>,
    ) -> CoreResult<(WorkflowDefinition, String)> {
        let owner = identity.caller;
        if [owner.0, owner.1, sid].iter().any(|s| s.trim().is_empty()) {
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
            None => match &self.writer {
                Some(writer) => {
                    serde_json::to_vec(&(owner, sid, roots, &def, &writer.session_identity))
                }
                None => serde_json::to_vec(&(owner, sid, roots, &def)),
            },
        }
        .map_err(|_| CoreError::Plan("invalid workflow context".into()))?;
        let binding = format!("{:x}", Sha256::digest(scope));
        Ok((def, binding))
    }

    pub(crate) async fn resume_as<'a>(
        &self,
        workflow_id: &str,
        sid: &str,
        roots: &[std::path::PathBuf],
        identity: impl Into<RunIdentity<'a>>,
        run_id: &str,
        executor: &dyn WorkflowExecutorPort,
    ) -> CoreResult<WorkflowRunResult> {
        let (def, binding) = self.bound_definition(workflow_id, sid, roots, identity.into())?;
        let run = self.read_run(run_id, None)?;
        if run.session_id != sid || run.checkpoint.is_some() {
            return Err(stale());
        }
        let start = retry_index(&run, &def, &binding)?;
        operations::validate_request(&run, executor)?;
        let mut owner = self.claim(run_id)?;
        let mut claimed = run.clone();
        claimed.status = "running".into();
        self.advance_once(&run, &claimed, None).await?;
        owner.arm();
        self.advance_legacy(&def, executor, &binding, claimed, start, None)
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
        // Native runs also publish a pending operation before dispatch. Keep
        // a second SQLite process from interrupting the live owner on mount.
        let id = decision.map_or_else(
            || format!("wf-{}", Uuid::new_v4().simple()),
            |d| d.run_id.clone(),
        );
        let mut owner = executor
            .tracks_operations()
            .then(|| self.claim(&id))
            .transpose()?;
        let (result, start, call) = if let Some(decision) = decision {
            let (res, start) = match self.settle(def, sid, binding, decision)? {
                // A receipt for an earlier gate is immutable. Publishing it again
                // would replace the latest shared checkpoint with stale progress.
                Settlement::Replay(receipt) => return Ok(receipt),
                Settlement::Applied(run, start) => (run, start),
            };
            let call = Some(decision.approval_call_id.as_str());
            if let Some(writer) = &self.writer {
                writer.write(&res, call).await?;
            }
            let Some(start) = start else { return Ok(res) };
            (res, start, call)
        } else {
            let first = WorkflowRunResult {
                run_id: id,
                workflow_id: def.id.clone(),
                session_id: sid.into(),
                status: if def.steps.is_empty() {
                    "completed"
                } else {
                    "running"
                }
                .into(),
                steps: vec![],
                checkpoint: None,
            };
            self.record(&first).await?;
            (first, 0, None)
        };
        if let Some(lease) = &mut owner {
            lease.arm();
        }
        self.advance_legacy(def, executor, binding, result, start, call)
            .await
    }

    async fn advance_legacy(
        &self,
        def: &WorkflowDefinition,
        executor: &dyn WorkflowExecutorPort,
        binding: &str,
        mut current: WorkflowRunResult,
        start: usize,
        call: Option<&str>,
    ) -> CoreResult<WorkflowRunResult> {
        let mut offset: usize = def.steps[..start].iter().map(width).sum();
        for (index, step) in def.steps.iter().enumerate().skip(start) {
            let send = self
                .reserve_operations(&mut current, step, executor, (index, offset), binding, call)
                .await?;
            let saved = current.steps.get(offset..).ok_or_else(stale)?;
            let mut batch = execute_step(step, &current.session_id, executor, saved, send).await;
            mark_retry(&mut batch, index, binding);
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
            let mut next = current.clone();
            next.steps.truncate(offset);
            next.steps.extend(batch);
            offset = next.steps.len();
            next.status = if status == "completed" && index + 1 < def.steps.len() {
                "running"
            } else {
                status
            }
            .into();
            self.advance_once(&current, &next, call).await?;
            current = next;
            if current.status != "running" {
                break;
            }
        }
        Ok(current)
    }

    async fn record(&self, run: &WorkflowRunResult) -> CoreResult<()> {
        if let Some(writer) = &self.writer {
            writer.write(run, None).await?;
        }
        let mut guard = self.inner.write().map_err(|_| stale())?;
        if let Some(store) = &guard.persistence {
            store.save_workflow_run(run, Utc::now().timestamp_millis())?;
        } else {
            guard.checkpoints.insert(run.run_id.clone(), run.clone());
        }
        remember(&mut guard, run);
        Ok(())
    }

    fn settle(
        &self,
        def: &WorkflowDefinition,
        sid: &str,
        binding: &str,
        decision: &WorkflowDecision,
    ) -> CoreResult<Settlement> {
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
                return Ok(Settlement::Replay(receipt));
            }
            if current.status != WAIT || current.steps[gate].status != WAIT {
                return Err(stale());
            }
            if is_approval_gate_expired(&current.steps[gate], Utc::now().timestamp_millis()) {
                return Err(CoreError::Plan("approval gate expired".into()));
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
                return Ok(Settlement::Applied(run, start));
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

fn mark_retry(batch: &mut [WorkflowStepOutcome], index: usize, binding: &str) {
    for leaf in batch
        .iter_mut()
        .filter(|s| s.kind == "agent_prompt" && s.status == RESUME)
    {
        if serde_json::from_str::<Value>(&leaf.output)
            .ok()
            .is_some_and(|d| d["operation_id"].is_string())
        {
            continue;
        }
        leaf.output = json!({"index":index,"binding":binding}).to_string();
    }
}

fn verify_batch(step: &WorkflowStep, batch: &[WorkflowStepOutcome]) -> CoreResult<()> {
    let (result, children) = batch.split_last().ok_or_else(stale)?;
    let (id, kind, allowed) = match step {
        WorkflowStep::AgentPrompt { id, .. } => (id, "agent_prompt", result.status == RESUME),
        WorkflowStep::PtcScript { id, .. } => (id, "ptc_script", false),
        WorkflowStep::ApprovalGate { id, .. } => (id, "approval_gate", result.status == WAIT),
        WorkflowStep::Parallel { id, branches } => {
            let mut offset = 0;
            for branch in branches {
                let end = offset + width(branch);
                verify_batch(branch, children.get(offset..end).ok_or_else(stale)?)?;
                offset = end;
            }
            if result.status != aggregate(children) {
                return Err(stale());
            }
            (id, "parallel", true)
        }
    };
    if &result.step_id != id || result.kind != kind || (!allowed && result.status != "completed") {
        return Err(stale());
    }
    Ok(())
}

// Only a complete, matching prefix may be used to skip prior side effects.
fn retry_index(
    run: &WorkflowRunResult,
    def: &WorkflowDefinition,
    binding: &str,
) -> CoreResult<usize> {
    if !(run.status == RESUME || (run.status == "running" && operations::tracked(run)))
        || run.workflow_id != def.id
        || aggregate(&run.steps) != RESUME
    {
        return Err(stale());
    }
    let mut offset = 0;
    for (index, step) in def.steps.iter().enumerate() {
        let end = offset + width(step);
        let batch = run.steps.get(offset..end).ok_or_else(stale)?;
        verify_batch(step, batch)?;
        if end == run.steps.len() {
            let mut markers = batch
                .iter()
                .filter(|s| s.status == RESUME && s.kind == "agent_prompt")
                .peekable();
            if markers.peek().is_none() {
                return Err(stale());
            }
            for leaf in markers {
                let data: Value = serde_json::from_str(&leaf.output).map_err(|_| stale())?;
                if data["index"] != index || data["binding"] != binding {
                    return Err(stale());
                }
            }
            return Ok(index);
        }
        if batch.iter().any(|s| s.status != "completed") {
            return Err(stale());
        }
        offset = end;
    }
    Err(stale())
}

fn width(step: &WorkflowStep) -> usize {
    match step {
        WorkflowStep::Parallel { branches, .. } => 1 + branches.iter().map(width).sum::<usize>(),
        _ => 1,
    }
}

const MAX_PARALLEL_WORKFLOW_BRANCHES: usize = 4;
const STEP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(900);
const DEFAULT_APPROVAL_GATE_TTL_MS: i64 = 24 * 60 * 60 * 1_000;

fn approval_gate_ttl_ms() -> i64 {
    std::env::var("AGISTACK_WORKFLOW_GATE_TTL_MS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&ms| ms > 0)
        .unwrap_or(DEFAULT_APPROVAL_GATE_TTL_MS)
}

pub(super) fn is_approval_gate_expired(gate: &WorkflowStepOutcome, now_ms: i64) -> bool {
    let Ok(payload) = serde_json::from_str::<Value>(&gate.output) else {
        return false;
    };
    if let Some(expires_at_ms) = payload.get("expires_at_ms").and_then(Value::as_i64) {
        return now_ms > expires_at_ms;
    }
    if let Some(paused_at_ms) = payload.get("paused_at_ms").and_then(Value::as_i64) {
        let ttl_ms = payload
            .get("gate_ttl_ms")
            .and_then(Value::as_i64)
            .filter(|&ms| ms > 0)
            .unwrap_or_else(approval_gate_ttl_ms);
        return now_ms > paused_at_ms.saturating_add(ttl_ms);
    }
    false
}

async fn run_with_step_timeout<F, T>(id: &str, label: &str, fut: F) -> CoreResult<T>
where
    F: std::future::Future<Output = CoreResult<T>>,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        match tokio::time::timeout(STEP_TIMEOUT, fut).await {
            Ok(inner) => inner,
            Err(_) => Err(CoreError::ToolTimeout(format!(
                "workflow {label} step '{id}' timed out"
            ))),
        }
    } else {
        fut.await
    }
}

fn execute_step<'a>(
    step: &'a WorkflowStep,
    sid: &'a str,
    executor: &'a dyn WorkflowExecutorPort,
    prior: &'a [WorkflowStepOutcome],
    send: bool,
) -> futures::future::BoxFuture<'a, Vec<WorkflowStepOutcome>> {
    Box::pin(async move {
        if prior.last().is_some_and(|out| {
            out.status != RESUME
                && !(send
                    && matches!(
                        step,
                        WorkflowStep::PtcScript { .. } | WorkflowStep::Parallel { .. }
                    ))
        }) {
            return prior.to_vec();
        }
        match step {
            WorkflowStep::AgentPrompt {
                prompt, preset_id, ..
            } if !prior.is_empty() && executor.tracks_operations() => vec![
                operations::run(executor, sid, &prior[0], send, prompt, preset_id.as_deref()).await,
            ],
            WorkflowStep::AgentPrompt {
                id,
                prompt,
                preset_id,
            } => {
                let res = run_with_step_timeout(
                    id,
                    "agent",
                    executor.run_agent_prompt(sid, prompt, preset_id.as_deref()),
                )
                .await;
                vec![leaf(id, "agent_prompt", res)]
            }
            WorkflowStep::PtcScript {
                id,
                source,
                allowed_tools,
            } => {
                let res = run_with_step_timeout(
                    id,
                    "ptc",
                    executor.run_ptc_script(sid, id, source, allowed_tools),
                )
                .await;
                vec![leaf(id, "ptc_script", res)]
            }
            WorkflowStep::Parallel { id, branches } => {
                use futures::StreamExt;
                let mut tasks = Vec::with_capacity(branches.len());
                let mut offset = 0usize;
                for (idx, b) in branches.iter().enumerate() {
                    let start = offset;
                    offset += width(b);
                    let slice = prior.get(start..offset).unwrap_or_default();
                    tasks.push(
                        async move { (idx, execute_step(b, sid, executor, slice, send).await) },
                    );
                }
                let mut indexed: Vec<(usize, Vec<WorkflowStepOutcome>)> =
                    futures::stream::iter(tasks)
                        .buffer_unordered(MAX_PARALLEL_WORKFLOW_BRANCHES)
                        .collect()
                        .await;
                indexed.sort_by_key(|(idx, _)| *idx);
                let mut combined: Vec<_> = indexed.into_iter().flat_map(|(_, out)| out).collect();
                combined.push(WorkflowStepOutcome {
                    step_id: id.clone(),
                    kind: "parallel".into(),
                    status: aggregate(&combined).into(),
                    output: json!({"branches":summary_json(&combined)}).to_string(),
                });
                combined
            }
            WorkflowStep::ApprovalGate { id, prompt } => {
                let paused_at_ms = Utc::now().timestamp_millis();
                let gate_ttl_ms = approval_gate_ttl_ms();
                let expires_at_ms = paused_at_ms.saturating_add(gate_ttl_ms);
                vec![WorkflowStepOutcome {
                    step_id: id.clone(),
                    kind: "approval_gate".into(),
                    status: WAIT.into(),
                    output: json!({
                        "approval_call_id": executor.request_gate_approval(sid, id, prompt),
                        "prompt": prompt,
                        "paused_at_ms": paused_at_ms,
                        "gate_ttl_ms": gate_ttl_ms,
                        "expires_at_ms": expires_at_ms,
                    })
                    .to_string(),
                }]
            }
        }
    })
}
