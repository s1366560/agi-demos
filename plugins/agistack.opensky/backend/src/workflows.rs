//! KV-persisted Opensky desktop workflow CRUD, step compilation, and command matching.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use agistack_opensky_contracts::{OpenskyWorkflowDto, OpenskyWorkflowStepDto};
use agistack_runtime::{PrincipalContext, ScopedHostApi};
use serde::Deserialize;
use serde_json::{json, Value};

mod runner;
pub use runner::run_workflow;

use crate::plugin::OpenskyState;
use crate::policy::compile_workflow_step;

const WORKFLOW_KEY_PREFIX: &str = "opensky:workflow:";
const MAX_WORKFLOW_STEPS: usize = 64;

#[derive(Debug, Clone)]
pub enum WorkflowError {
    Invalid(String),
    NotFound(String),
    Execution(String),
    Storage(String),
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m) | Self::NotFound(m) | Self::Execution(m) | Self::Storage(m) => {
                f.write_str(m)
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateWorkflowInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub lines: Option<Vec<String>>,
    #[serde(default)]
    pub steps: Option<Vec<OpenskyWorkflowStepDto>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpdateWorkflowInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub lines: Option<Vec<String>>,
    #[serde(default)]
    pub steps: Option<Vec<OpenskyWorkflowStepDto>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn workflow_key(id: &str) -> String {
    format!("{WORKFLOW_KEY_PREFIX}{id}")
}

fn sanitize_workflow_id(raw: &str) -> Result<String, WorkflowError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(WorkflowError::Invalid(
            "workflow id must be 1..=64 ASCII alphanumeric, '-', or '_' characters".into(),
        ));
    }
    Ok(trimmed.to_string())
}

fn slugify_name(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in name.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        format!("wf-{}", &uuid::Uuid::new_v4().simple().to_string()[..8])
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn is_valid_placeholder_ident(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_alphabetic()
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

fn reject_extra_fields(has_extra: bool, action: &str) -> Result<(), WorkflowError> {
    if has_extra {
        return Err(WorkflowError::Invalid(format!(
            "workflow step '{action}' contains unsupported fields"
        )));
    }
    Ok(())
}

fn validate_structured_workflow_step(
    step: OpenskyWorkflowStepDto,
) -> Result<OpenskyWorkflowStepDto, WorkflowError> {
    const MAX_STEP_TEXT_CHARS: usize = 5_000;
    const MAX_WAIT_MS: u64 = 15_000;
    const VALID_CONDITIONS: &[&str] = &[
        "selected",
        "unselected",
        "checked",
        "unchecked",
        "expanded",
        "collapsed",
    ];

    if let Some(ref p) = step.placeholder {
        if !is_valid_placeholder_ident(p) {
            return Err(WorkflowError::Invalid(format!(
                "invalid workflow placeholder identifier '{p}'"
            )));
        }
    }
    if let Some(ref text) = step.text {
        if text.chars().count() > MAX_STEP_TEXT_CHARS {
            return Err(WorkflowError::Invalid(
                "workflow step text exceeds 5000 characters".into(),
            ));
        }
        if text.contains('\n') || text.contains('\r') {
            return Err(WorkflowError::Invalid(
                "workflow step text must not contain newlines".into(),
            ));
        }
    }

    let action = step.action.trim().to_ascii_lowercase();
    match action.as_str() {
        "wait" => {
            reject_extra_fields(
                step.text.is_some()
                    || step.placeholder.is_some()
                    || step.condition.is_some()
                    || step.dy.is_some()
                    || step.x.is_some()
                    || step.y.is_some(),
                "wait",
            )?;
            let ms = step.duration_ms.unwrap_or(400);
            if ms > MAX_WAIT_MS {
                return Err(WorkflowError::Invalid(
                    "wait duration exceeds 15000ms".into(),
                ));
            }
            compile_workflow_step(&format!("wait {ms}"), true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))
        }
        "wait_for" | "expect" | "click" => {
            reject_extra_fields(
                step.dy.is_some() || step.x.is_some() || step.y.is_some(),
                &action,
            )?;
            if action != "wait_for" && step.duration_ms.is_some() {
                return Err(WorkflowError::Invalid(format!(
                    "workflow step '{action}' does not accept duration_ms"
                )));
            }
            if let Some(ms) = step.duration_ms {
                if ms > MAX_WAIT_MS {
                    return Err(WorkflowError::Invalid(
                        "wait_for duration exceeds 15000ms".into(),
                    ));
                }
            }
            let cond_prefix = if let Some(ref cond) = step.condition {
                if action == "click" {
                    return Err(WorkflowError::Invalid(
                        "click step does not accept a condition".into(),
                    ));
                }
                let normalized = cond.trim().to_ascii_lowercase();
                if !VALID_CONDITIONS.contains(&normalized.as_str()) {
                    return Err(WorkflowError::Invalid(format!(
                        "unsupported workflow condition '{cond}'"
                    )));
                }
                format!("{normalized} ")
            } else {
                String::new()
            };
            let target = match (&step.placeholder, step.text.as_deref().map(str::trim)) {
                (Some(p), Some(t)) => {
                    let expected = format!("{{{{{p}}}}}");
                    if t != expected {
                        return Err(WorkflowError::Invalid(
                            "workflow step text must match declared placeholder".into(),
                        ));
                    }
                    expected
                }
                (Some(p), None) => format!("{{{{{p}}}}}"),
                (None, Some(t)) if !t.is_empty() => t.to_string(),
                (None, _) => {
                    return Err(WorkflowError::Invalid(format!(
                        "{action} requires a target control name"
                    )));
                }
            };
            let line = match action.as_str() {
                "wait_for" => format!("wait for {cond_prefix}{target}"),
                "expect" => format!("expect {cond_prefix}{target}"),
                _ => format!("click {target}"),
            };
            let mut compiled = compile_workflow_step(&line, true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
            if action == "wait_for" {
                compiled.duration_ms = step.duration_ms;
            }
            Ok(compiled)
        }
        "type" => {
            reject_extra_fields(
                step.condition.is_some()
                    || step.dy.is_some()
                    || step.x.is_some()
                    || step.y.is_some()
                    || step.duration_ms.is_some(),
                "type",
            )?;
            let text = match (&step.placeholder, step.text.as_deref()) {
                (Some(p), Some(t)) => {
                    let expected = format!("{{{{{p}}}}}");
                    if t.trim() != expected {
                        return Err(WorkflowError::Invalid(
                            "type step text must match declared placeholder".into(),
                        ));
                    }
                    expected
                }
                (Some(p), None) => format!("{{{{{p}}}}}"),
                (None, Some(t)) if !t.trim().is_empty() => t.to_string(),
                (None, _) => {
                    return Err(WorkflowError::Invalid(
                        "type step requires non-empty text or placeholder".into(),
                    ));
                }
            };
            compile_workflow_step(&format!("type {text}"), true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))
        }
        "open" => {
            reject_extra_fields(
                step.placeholder.is_some()
                    || step.condition.is_some()
                    || step.dy.is_some()
                    || step.x.is_some()
                    || step.y.is_some()
                    || step.duration_ms.is_some(),
                "open",
            )?;
            let target = step.text.as_deref().map(str::trim).unwrap_or("");
            if target.is_empty() {
                return Err(WorkflowError::Invalid(
                    "open step requires a target application".into(),
                ));
            }
            compile_workflow_step(&format!("open {target}"), true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))
        }
        "scroll" => {
            reject_extra_fields(
                step.text.is_some()
                    || step.placeholder.is_some()
                    || step.condition.is_some()
                    || step.x.is_some()
                    || step.y.is_some()
                    || step.duration_ms.is_some(),
                "scroll",
            )?;
            let dy = step.dy.unwrap_or(0);
            if dy == 0 || !(-3_000..=3_000).contains(&dy) {
                return Err(WorkflowError::Invalid(
                    "scroll step requires non-zero dy within -3000..=3000".into(),
                ));
            }
            let line = if dy > 0 {
                format!("scroll down {dy}")
            } else {
                format!("scroll up {}", dy.saturating_abs())
            };
            compile_workflow_step(&line, true).map_err(|e| WorkflowError::Invalid(e.to_string()))
        }
        "press" => {
            reject_extra_fields(
                step.placeholder.is_some()
                    || step.condition.is_some()
                    || step.dy.is_some()
                    || step.x.is_some()
                    || step.y.is_some()
                    || step.duration_ms.is_some(),
                "press",
            )?;
            let chord = step.text.as_deref().map(str::trim).unwrap_or("");
            if chord.is_empty() {
                return Err(WorkflowError::Invalid(
                    "press step requires a valid shortcut chord".into(),
                ));
            }
            compile_workflow_step(&format!("press {chord}"), true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))
        }
        "label" => {
            reject_extra_fields(
                step.placeholder.is_some()
                    || step.condition.is_some()
                    || step.dy.is_some()
                    || step.duration_ms.is_some(),
                "label",
            )?;
            let text = step.text.as_deref().map(str::trim).unwrap_or("");
            if text.is_empty() {
                return Err(WorkflowError::Invalid(
                    "label step requires non-empty text".into(),
                ));
            }
            let mut compiled = compile_workflow_step(&format!("label {text}"), true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
            match (step.x, step.y) {
                (Some(x), Some(y)) => {
                    if !x.is_finite()
                        || !y.is_finite()
                        || !(0.0..=1000.0).contains(&x)
                        || !(0.0..=1000.0).contains(&y)
                    {
                        return Err(WorkflowError::Invalid(
                            "label coordinates must be finite and within 0..=1000".into(),
                        ));
                    }
                    compiled.x = Some(x);
                    compiled.y = Some(y);
                }
                (None, None) => {}
                _ => {
                    return Err(WorkflowError::Invalid(
                        "label coordinates must specify both x and y".into(),
                    ));
                }
            }
            Ok(compiled)
        }
        other => Err(WorkflowError::Invalid(format!(
            "unsupported workflow step action '{other}'"
        ))),
    }
}

fn compile_steps_from_input(
    lines: Option<Vec<String>>,
    steps: Option<Vec<OpenskyWorkflowStepDto>>,
) -> Result<Vec<OpenskyWorkflowStepDto>, WorkflowError> {
    let compiled = if let Some(raw_lines) = lines {
        let mut out = Vec::with_capacity(raw_lines.len());
        for line in raw_lines {
            let step = compile_workflow_step(&line, true)
                .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
            out.push(step);
        }
        out
    } else if let Some(raw_steps) = steps {
        let mut out = Vec::with_capacity(raw_steps.len());
        for step in raw_steps {
            if !step.raw_line.trim().is_empty() {
                let mut verified = compile_workflow_step(&step.raw_line, true)
                    .map_err(|e| WorkflowError::Invalid(e.to_string()))?;
                if verified.action == "wait_for" {
                    if let Some(ms) = step.duration_ms {
                        if ms > 15_000 {
                            return Err(WorkflowError::Invalid(
                                "wait_for duration exceeds 15000ms".into(),
                            ));
                        }
                        verified.duration_ms = Some(ms);
                    }
                }
                out.push(verified);
            } else {
                out.push(validate_structured_workflow_step(step)?);
            }
        }
        out
    } else {
        return Err(WorkflowError::Invalid(
            "workflow requires non-empty 'lines' or 'steps'".into(),
        ));
    };

    if compiled.is_empty() || compiled.len() > MAX_WORKFLOW_STEPS {
        return Err(WorkflowError::Invalid(format!(
            "workflow must contain 1..={MAX_WORKFLOW_STEPS} steps"
        )));
    }
    Ok(compiled)
}

fn extract_workflow_variables(steps: &[OpenskyWorkflowStepDto]) -> Vec<String> {
    let mut vars = Vec::new();
    for step in steps {
        if let Some(ref p) = step.placeholder {
            if !vars.contains(p) {
                vars.push(p.clone());
            }
        }
        if let Some(ref text) = step.text {
            let mut rest = text.as_str();
            while let Some(open) = rest.find("{{") {
                let after = &rest[open + 2..];
                let Some(close) = after.find("}}") else {
                    break;
                };
                let name = after[..close].to_string();
                if !name.is_empty() && !vars.contains(&name) {
                    vars.push(name);
                }
                rest = &after[close + 2..];
            }
        }
    }
    vars
}

pub async fn list_workflows(
    host: &ScopedHostApi,
    tenant_id: &str,
) -> Result<Vec<OpenskyWorkflowDto>, WorkflowError> {
    let keys = host
        .storage_list(tenant_id, WORKFLOW_KEY_PREFIX)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
    let mut workflows = Vec::new();
    for key in keys {
        if let Some(val) = host
            .storage_get(tenant_id, &key)
            .await
            .map_err(|e| WorkflowError::Storage(e.to_string()))?
        {
            if let Ok(wf) = serde_json::from_value::<OpenskyWorkflowDto>(val) {
                workflows.push(wf);
            }
        }
    }
    workflows.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    Ok(workflows)
}

pub async fn get_workflow(
    host: &ScopedHostApi,
    tenant_id: &str,
    id: &str,
) -> Result<Option<OpenskyWorkflowDto>, WorkflowError> {
    let clean_id = sanitize_workflow_id(id)?;
    let val = host
        .storage_get(tenant_id, &workflow_key(&clean_id))
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
    match val {
        Some(v) => serde_json::from_value(v)
            .map(Some)
            .map_err(|e| WorkflowError::Storage(format!("corrupt workflow entry: {e}"))),
        None => Ok(None),
    }
}

pub async fn create_workflow(
    host: &ScopedHostApi,
    tenant_id: &str,
    input: CreateWorkflowInput,
) -> Result<OpenskyWorkflowDto, WorkflowError> {
    let name = input.name.trim().to_string();
    if name.is_empty() || name.len() > 80 {
        return Err(WorkflowError::Invalid(
            "workflow name must be 1..=80 characters".into(),
        ));
    }
    let steps = compile_steps_from_input(input.lines, input.steps)?;
    let variables = extract_workflow_variables(&steps);
    let base_id = slugify_name(&name);
    let id = if host
        .storage_get(tenant_id, &workflow_key(&base_id))
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?
        .is_some()
    {
        format!(
            "{base_id}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        )
    } else {
        base_id
    };
    let ts = now_ms();
    let dto = OpenskyWorkflowDto {
        id: id.clone(),
        name,
        description: input.description.trim().to_string(),
        version: 1,
        steps,
        variables,
        created_at_ms: ts,
        updated_at_ms: ts,
    };
    let value = serde_json::to_value(&dto).map_err(|e| WorkflowError::Storage(e.to_string()))?;
    host.storage_set(tenant_id, &workflow_key(&id), value)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
    Ok(dto)
}

pub async fn update_workflow(
    host: &ScopedHostApi,
    tenant_id: &str,
    id: &str,
    input: UpdateWorkflowInput,
) -> Result<OpenskyWorkflowDto, WorkflowError> {
    let clean_id = sanitize_workflow_id(id)?;
    let mut existing = get_workflow(host, tenant_id, &clean_id)
        .await?
        .ok_or_else(|| WorkflowError::NotFound(format!("workflow '{clean_id}' not found")))?;
    if let Some(name) = input.name {
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() || trimmed.len() > 80 {
            return Err(WorkflowError::Invalid(
                "workflow name must be 1..=80 characters".into(),
            ));
        }
        existing.name = trimmed;
    }
    if let Some(desc) = input.description {
        existing.description = desc.trim().to_string();
    }
    if input.lines.is_some() || input.steps.is_some() {
        let steps = compile_steps_from_input(input.lines, input.steps)?;
        existing.variables = extract_workflow_variables(&steps);
        existing.steps = steps;
    }
    existing.version = existing.version.saturating_add(1);
    existing.updated_at_ms = now_ms();
    let value =
        serde_json::to_value(&existing).map_err(|e| WorkflowError::Storage(e.to_string()))?;
    host.storage_set(tenant_id, &workflow_key(&clean_id), value)
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))?;
    Ok(existing)
}

pub async fn delete_workflow(
    host: &ScopedHostApi,
    tenant_id: &str,
    id: &str,
) -> Result<bool, WorkflowError> {
    let clean_id = sanitize_workflow_id(id)?;
    host.storage_delete(tenant_id, &workflow_key(&clean_id))
        .await
        .map_err(|e| WorkflowError::Storage(e.to_string()))
}

/// Attempts to match a user command against a saved workflow (`run workflow <name> [k=v ...]`).
pub async fn try_match_saved_workflow(
    state: &OpenskyState,
    principal: &PrincipalContext,
    raw_text: &str,
) -> Option<(OpenskyWorkflowDto, BTreeMap<String, String>)> {
    let trimmed = raw_text.trim();
    let lower = trimmed.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("run workflow ")
        .map(|_| trimmed[13..].trim())
        .unwrap_or(trimmed);
    let mut parts = rest.split_whitespace();
    let candidate = parts.next()?;
    let mut vars = BTreeMap::new();
    for token in parts {
        if let Some((k, v)) = token.split_once('=') {
            vars.insert(k.trim().to_string(), v.trim().to_string());
        } else {
            return None;
        }
    }

    let workflows = list_workflows(state.host(), &principal.tenant_id)
        .await
        .ok()?;
    let found = workflows
        .into_iter()
        .find(|w| w.id.eq_ignore_ascii_case(candidate) || w.name.eq_ignore_ascii_case(candidate))?;
    Some((found, vars))
}

pub fn workflow_error_json(err: &WorkflowError) -> (u16, Value) {
    match err {
        WorkflowError::Invalid(m) => (400, json!({ "error": "INVALID_WORKFLOW", "message": m })),
        WorkflowError::NotFound(m) => (404, json!({ "error": "WORKFLOW_NOT_FOUND", "message": m })),
        WorkflowError::Execution(m) => (
            409,
            json!({ "error": "WORKFLOW_EXECUTION_FAILED", "message": m }),
        ),
        WorkflowError::Storage(m) => (
            500,
            json!({ "error": "WORKFLOW_STORAGE_ERROR", "message": m }),
        ),
    }
}
