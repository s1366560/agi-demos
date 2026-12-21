//! Bind Agent work to the workflow checkpoint before dispatch. On any
//! subsequent read we query that binding, even if the original reply was lost.
use super::*;

fn marker(step: &WorkflowStepOutcome) -> Option<Value> {
    if step.kind != "agent_prompt" || step.status != RESUME {
        return None;
    }
    let data: Value = serde_json::from_str(&step.output).ok()?;
    data["operation_id"]
        .as_str()?
        .strip_prefix("wfstep-")?
        .parse::<Uuid>()
        .ok()?;
    Some(data)
}

pub(super) fn tracked(run: &WorkflowRunResult) -> bool {
    run.steps.iter().any(|s| marker(s).is_some())
}

pub(super) fn validate_request(
    current: &WorkflowRunResult,
    executor: &dyn WorkflowExecutorPort,
) -> CoreResult<()> {
    let markers: Vec<_> = current.steps.iter().filter_map(marker).collect();
    if let Some(request) = executor.intervention() {
        if !request.supervision.is_object()
            || request.supervision["session_id"] != current.session_id
            || markers
                .iter()
                .filter(|m| {
                    m["current_operation_id"]
                        .as_str()
                        .or(m["operation_id"].as_str())
                        == Some(request.operation_id.as_str())
                        && m["revision"].is_u64()
                        && m["revision"] == request.supervision["expected_revision"]
                        && m["status"] == "awaiting_user"
                })
                .count()
                != 1
        {
            return Err(stale());
        }
    }
    if executor.tracks_operations() {
        let expected = current
            .steps
            .iter()
            .filter(|s| s.kind == "agent_prompt" && s.status == RESUME)
            .count();
        if markers.len() != expected || markers.is_empty() {
            return Err(stale());
        }
    } else if !markers.is_empty() {
        return Err(stale());
    }
    Ok(())
}

impl WorkflowService {
    pub(super) async fn reserve_operations(
        &self,
        current: &mut WorkflowRunResult,
        step: &WorkflowStep,
        executor: &dyn WorkflowExecutorPort,
        location: (usize, usize),
        binding: &str,
        call: Option<&str>,
    ) -> CoreResult<bool> {
        let (index, offset) = location;
        if !executor.tracks_operations() || current.steps.len() != offset {
            return Ok(false);
        }
        let mut flattened = Vec::new();
        flatten_step(step, index + 1, &mut flattened);
        if !flattened
            .iter()
            .any(|(_, s)| matches!(s, WorkflowStep::AgentPrompt { .. }))
        {
            return Ok(false);
        }
        let mut prepared = current.clone();
        for (_, child) in flattened {
            let (id, kind, status, output) = match child {
                WorkflowStep::AgentPrompt { id, .. } => (
                    id,
                    "agent_prompt",
                    RESUME,
                    json!({
                        "index":index,"binding":binding,"operation_id":format!("wfstep-{}",Uuid::new_v4()),
                        "status":"pending","actions":[],
                    }),
                ),
                WorkflowStep::ApprovalGate { id, prompt } => (
                    id,
                    "approval_gate",
                    WAIT,
                    json!({
                        "approval_call_id":executor.request_gate_approval(&current.session_id,id,prompt),
                        "prompt":prompt,"paused_at_ms":Utc::now().timestamp_millis(),"binding":binding,"next":index+1,
                    }),
                ),
                // A script without its own receipt can never be replayed after a crash.
                WorkflowStep::PtcScript { id, .. } => {
                    (id, "ptc_script", "unconfirmed", Value::Null)
                }
                WorkflowStep::Parallel { id, .. } => {
                    let start = prepared.steps.len() + 1 - width(child);
                    let children = &prepared.steps[start..];
                    (
                        id,
                        "parallel",
                        aggregate(children),
                        json!({"branches":summary_json(children)}),
                    )
                }
            };
            prepared.steps.push(WorkflowStepOutcome {
                step_id: id.clone(),
                kind: kind.into(),
                status: status.into(),
                output: output.to_string(),
            });
        }
        if prepared.checkpoint.is_some() {
            signed::seal(&mut prepared)?;
        }
        self.advance_once(current, &prepared, call).await?;
        *current = prepared;
        Ok(true)
    }
}

pub(super) async fn run(
    executor: &dyn WorkflowExecutorPort,
    sid: &str,
    prior: &WorkflowStepOutcome,
    send: bool,
    prompt: &str,
    preset_id: Option<&str>,
) -> WorkflowStepOutcome {
    let Some(mut data) = marker(prior) else {
        return prior.clone();
    };
    let op = data["operation_id"].clone();
    let current = data["current_operation_id"].as_str().or(op.as_str());
    let mut command = json!({"session_id":sid,"operation_id":op,"current_operation_id":current,"require_existing":true,"query_only":!send});
    if send {
        command["message"] = json!(prompt);
        command["preset_id"] = json!(preset_id);
    } else if let Some(input) = executor.intervention() {
        if current == Some(input.operation_id.as_str()) {
            command["supervision"] = input.supervision.clone();
        }
    } else if data["status"] == "failed"
        && data["actions"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == "resume"))
    {
        command["resume"] = json!({"session_id":sid,"request_id":Uuid::new_v4().to_string(),"expected_revision":data["revision"]});
    }
    let reply = executor
        .agent_operation(command)
        .await
        .ok()
        .filter(|v| v["operation_id"] == op && v["session_id"] == sid)
        .unwrap_or(Value::Null);
    // A remote task may have completed before its bound answer is readable.
    // Keep the operation marker so a retry only queries that exact result.
    let mut status = reply["status"].as_str().unwrap_or("unknown");
    let id = &prior.step_id;
    match status {
        "completed" => {
            if let Some(text) = reply["final_text"].as_str() {
                return leaf(id, "agent_prompt", Ok(text.into()));
            }
            status = "unknown";
        }
        "cancelled" => {
            return leaf(
                id,
                "agent_prompt",
                Err(CoreError::Cancelled("agent ended".into())),
            )
        }
        "rejected" | "failed"
            if !reply["failure"]["actions"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == "resume")) =>
        {
            return leaf(
                id,
                "agent_prompt",
                Err(CoreError::Tool("agent failed".into())),
            )
        }
        _ => {}
    }
    data["status"] = json!(status);
    data["revision"] = reply["revision"].clone();
    data["code"] = reply["failure"]["code"].clone();
    data["actions"] = json!(reply["failure"]["actions"]
        .as_array()
        .cloned()
        .unwrap_or_default());
    data["supervision_target"] = reply["supervision_target"].clone();
    data["supervision_restriction"] = reply["supervision_restriction"].clone();
    data["reserved_supervision_action"] = reply["reserved_supervision_action"].clone();
    data["current_operation_id"] = reply["current_operation_id"].clone();
    WorkflowStepOutcome {
        output: data.to_string(),
        ..prior.clone()
    }
}
