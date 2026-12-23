//! KV-persisted Opensky desktop workflow CRUD, step compilation, and command matching.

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

/// Resolves a saved workflow for explicit `/workflow <id_or_name> [k=v ...]`
/// directives: exact ID takes precedence, then a unique case-insensitive name
/// match; ambiguous matches fail closed with `ambiguous_workflow_target`.
pub async fn find_saved_workflow(
    state: &OpenskyState,
    principal: &PrincipalContext,
    target: &str,
) -> Result<OpenskyWorkflowDto, WorkflowError> {
    let candidate = target.trim();
    if candidate.is_empty() {
        return Err(WorkflowError::NotFound(format!(
            "workflow '{target}' not found"
        )));
    }
    let workflows = list_workflows(state.host(), &principal.tenant_id).await?;
    let id_matches: Vec<&OpenskyWorkflowDto> = workflows
        .iter()
        .filter(|w| w.id.eq_ignore_ascii_case(candidate))
        .collect();
    match id_matches.as_slice() {
        [only] => return Ok((*only).clone()),
        many if many.len() > 1 => {
            return Err(WorkflowError::Execution(format!(
                "ambiguous_workflow_target: target '{target}' matched {} workflow IDs",
                many.len()
            )));
        }
        _ => {}
    }
    let norm = candidate.to_lowercase();
    let name_matches: Vec<&OpenskyWorkflowDto> = workflows
        .iter()
        .filter(|w| w.name.trim().to_lowercase() == norm)
        .collect();
    match name_matches.as_slice() {
        [only] => Ok((*only).clone()),
        [] => Err(WorkflowError::NotFound(format!(
            "workflow '{target}' not found"
        ))),
        many => {
            let ids = many
                .iter()
                .map(|w| w.id.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(WorkflowError::Execution(format!(
                "ambiguous_workflow_target: workflow name '{target}' matched {} workflows ({ids}); specify the exact workflow ID",
                many.len()
            )))
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use agistack_desktop_control::{
        ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter, DesktopNativeDriver,
        FakeDesktopDriver, FakeSurfaceBridge, SurfaceBridgeTransport,
    };
    use agistack_opensky_contracts::OpenskyCommandRequest;
    use agistack_runtime::{
        HostKernel, InMemoryScopedStorage, ScopedDesktopPort, ZeroPrivilegePlugin,
    };

    fn mk_wf(name: &str, line: &str) -> CreateWorkflowInput {
        CreateWorkflowInput {
            name: name.into(),
            description: String::new(),
            lines: Some(vec![line.into()]),
            steps: None,
        }
    }

    fn mk_rename(name: &str) -> UpdateWorkflowInput {
        UpdateWorkflowInput {
            name: Some(name.into()),
            description: None,
            lines: None,
            steps: None,
        }
    }

    #[tokio::test]
    async fn workflow_lookup_prefers_exact_id_and_rejects_ambiguous_duplicate_names() {
        let kernel = HostKernel::new("desktop");
        kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
        let port = Arc::new(DesktopControlPort::new(
            Arc::new(DesktopHardwareArbiter::new()),
            Arc::new(ConsentTokenRegistry::new()),
            Arc::new(FakeDesktopDriver::new()) as Arc<dyn DesktopNativeDriver>,
            Arc::new(FakeSurfaceBridge::new()) as Arc<dyn SurfaceBridgeTransport>,
        ));
        kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

        struct CaptureHostPlugin(Arc<std::sync::Mutex<Option<ScopedHostApi>>>);
        #[async_trait::async_trait]
        impl ZeroPrivilegePlugin for CaptureHostPlugin {
            fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
                crate::OpenskyPlugin::build_manifest()
            }
            async fn activate(&self, host: &ScopedHostApi) -> agistack_runtime::RuntimeResult<()> {
                *self.0.lock().unwrap() = Some(host.clone());
                Ok(())
            }
        }

        let slot = Arc::new(std::sync::Mutex::new(None));
        let capture = Arc::new(CaptureHostPlugin(Arc::clone(&slot)));
        let grants = capture.manifest().permissions.required.clone();
        kernel
            .mount_plugin(capture, None, Some(grants))
            .await
            .unwrap();
        let host = slot.lock().unwrap().take().unwrap();
        let state = Arc::new(OpenskyState::new(host.clone(), None));
        let principal = PrincipalContext::local_desktop();

        // 1. Exact ID must take precedence over another workflow whose name equals that ID.
        let first = create_workflow(&host, &principal.tenant_id, mk_wf("foo", "wait 1"))
            .await
            .unwrap();
        assert_eq!(first.id, "foo");
        update_workflow(&host, &principal.tenant_id, &first.id, mk_rename("z"))
            .await
            .unwrap();
        let second = create_workflow(
            &host,
            &principal.tenant_id,
            mk_wf("foo", "click NonExistentButton"),
        )
        .await
        .unwrap();
        assert_ne!(second.id, "foo");

        let cmd_req = |text: &str| OpenskyCommandRequest {
            text: text.into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        };
        let exact_id_resp =
            crate::commands::execute_command(&state, &principal, cmd_req("/workflow foo"))
                .await
                .expect("exact ID 'foo' must win over workflow named 'foo'");
        assert!(exact_id_resp.message.contains("Workflow 'z' executed"));

        // 2. Ambiguous duplicate names with no exact ID match must fail closed (HTTP 409).
        for slug in ["alpha", "beta"] {
            let wf = create_workflow(&host, &principal.tenant_id, mk_wf(slug, "wait 1"))
                .await
                .unwrap();
            update_workflow(&host, &principal.tenant_id, &wf.id, mk_rename("DailySync"))
                .await
                .unwrap();
        }
        let dup_err =
            crate::commands::execute_command(&state, &principal, cmd_req("/workflow DailySync"))
                .await
                .expect_err("duplicate workflow names must fail closed");
        assert_eq!(dup_err.0, 409);
        assert!(dup_err.1.contains("ambiguous_workflow_target"));

        // 3. Unique name match still succeeds, and unknown target returns 404.
        let unique_resp =
            crate::commands::execute_command(&state, &principal, cmd_req("/workflow z"))
                .await
                .expect("unique name 'z' should resolve cleanly");
        assert!(unique_resp.message.contains("Workflow 'z' executed"));

        let missing_err =
            crate::commands::execute_command(&state, &principal, cmd_req("/workflow missing"))
                .await
                .expect_err("unknown workflow must fail closed");
        assert_eq!(missing_err.0, 404);
    }
}
