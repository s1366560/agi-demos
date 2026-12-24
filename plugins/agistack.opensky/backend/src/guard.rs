//! Opensky Guard state machine: batch validation, audited agent risk review,
//! Host consent delegation with `[U+XXXX]` escaping and target crop preview,
//! post-approval focus/AX/pixel/epoch drift abort (zero automatic retries),
//! optical-flow `scrollCheck`, `WindowOnly` lock, `zoom` budget (max 3/turn),
//! and single-use `c<12hex>-<n>` control ref consumption.

use std::fmt;

use agistack_agent_runtime_contracts::validate_session_id;
use agistack_core::agent::types::MediaAttachment;
use agistack_opensky_contracts::{DesktopActionDto, OpenskyStreamEvent, RiskCostDto};
use agistack_runtime::{
    DesktopConsentProposal, EventEnvelope, PrincipalContext, RuntimeError, RuntimeResult,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod dispatch;
pub mod risk_reviewer;
mod sanitize;
pub mod verify;

use crate::learning;
use crate::plugin::OpenskyState;
use crate::policy::{
    escape_hidden_chars, validate_desktop_batch, RiskContext, RiskCost, RiskVerdict,
};
use dispatch::{dispatch_single_action, DispatchTarget};
use verify::{
    capture_target_snapshot, compute_request_hash, display_point_to_normalized,
    find_control_at_point, is_password_role, normalized_to_display_point, query_displays,
    query_foreground_identity, verify_post_approval_no_drift, ControlRefEntry, DisplayGeometry,
    SanitizedControlView, SnapshotTarget,
};

pub const MAX_ZOOM_CROPS_PER_TURN: usize = 3;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewMode {
    #[default]
    Matters,
    Every,
    Never,
}

impl ReviewMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "matters" => Some(Self::Matters),
            "every" => Some(Self::Every),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Matters => "matters",
            Self::Every => "every",
            Self::Never => "never",
        }
    }
}

#[derive(Debug, Clone)]
pub enum GuardError {
    Invalid(String),
    PermissionDenied(String),
    ConsentDenied(String),
    Drift(String),
    WindowLockViolation(String),
    ZoomBudgetExceeded(String),
    Aborted(String),
    Execution(String),
}

impl fmt::Display for GuardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(m)
            | Self::PermissionDenied(m)
            | Self::ConsentDenied(m)
            | Self::Drift(m)
            | Self::WindowLockViolation(m)
            | Self::ZoomBudgetExceeded(m)
            | Self::Aborted(m)
            | Self::Execution(m) => f.write_str(m),
        }
    }
}

impl GuardError {
    pub fn into_runtime_error(self, env: &EventEnvelope) -> RuntimeError {
        match self {
            Self::Invalid(m)
            | Self::ConsentDenied(m)
            | Self::Drift(m)
            | Self::WindowLockViolation(m)
            | Self::ZoomBudgetExceeded(m) => env.reject_tool(m),
            Self::PermissionDenied(m) => RuntimeError::PermissionDenied {
                plugin: agistack_opensky_contracts::OPENSKY_PLUGIN_ID.into(),
                capability: "desktop:input".into(),
                reason: m,
            },
            Self::Aborted(m) | Self::Execution(m) => RuntimeError::Other(m),
        }
    }
}

pub struct BatchExecutionRequest {
    pub command_id: String,
    pub session_id: String,
    pub turn_key: String,
    pub actions: Vec<DesktopActionDto>,
    pub display_id: Option<String>,
    pub window_only: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct BatchExecutionOutcome {
    pub steps: Vec<Value>,
    pub sanitized_actions: Vec<DesktopActionDto>,
    pub controls: Option<Vec<SanitizedControlView>>,
    pub media: Vec<MediaAttachment>,
    pub last_risk_cost: Option<RiskCostDto>,
    pub any_needs_hand: bool,
}

fn consent_title_for_cost(cost: RiskCost) -> &'static str {
    match cost {
        RiskCost::Pay => "Pay for this?",
        RiskCost::Delete => "Delete this?",
        RiskCost::Run => "Run this command?",
        RiskCost::Send => "Send this?",
        RiskCost::Record => "Record screen or audio?",
        RiskCost::Move => "Move or rename this?",
        RiskCost::Agree => "Accept or grant this?",
        RiskCost::Unknown | RiskCost::None => "Confirm desktop action?",
    }
}

fn is_mutating_action(action: &str) -> bool {
    matches!(
        action,
        "click"
            | "double_click"
            | "right_click"
            | "middle_click"
            | "click_control"
            | "drag"
            | "type"
            | "press"
            | "key_down"
            | "key_up"
            | "scroll"
    )
}

fn is_keyboard_action(action: &str) -> bool {
    matches!(action, "type" | "press" | "key_down" | "key_up")
}

fn is_pointer_action(action: &str) -> bool {
    matches!(
        action,
        "click" | "double_click" | "right_click" | "middle_click" | "click_control" | "drag"
    )
}

pub fn should_request_consent(
    review_mode: ReviewMode,
    verdict: &RiskVerdict,
    require_hand_for_risky: bool,
    action_kind: &str,
) -> bool {
    if !is_mutating_action(action_kind) && verdict.cost == RiskCost::None {
        return false;
    }
    if verdict.needs_hand && require_hand_for_risky {
        return true;
    }
    match review_mode {
        ReviewMode::Every => is_mutating_action(action_kind) || verdict.cost != RiskCost::None,
        ReviewMode::Matters => verdict.cost != RiskCost::None || verdict.needs_hand,
        ReviewMode::Never => false,
    }
}

fn resolve_display(displays: &[DisplayGeometry], requested: Option<&str>) -> DisplayGeometry {
    if let Some(id) = requested {
        if let Some(found) = displays.iter().find(|d| d.id == id) {
            return found.clone();
        }
    }
    displays
        .iter()
        .find(|d| d.primary)
        .or_else(|| displays.first())
        .cloned()
        .unwrap_or_default()
}

/// Executes a validated closed-set batch of desktop actions through the Opensky Guard.
pub async fn execute_batch(
    state: &OpenskyState,
    principal: &PrincipalContext,
    req: BatchExecutionRequest,
) -> Result<BatchExecutionOutcome, GuardError> {
    let host = state.host();
    if host.runtime_profile() != "desktop" {
        return Err(GuardError::PermissionDenied(
            "Opensky desktop control is only available on the desktop runtime profile".into(),
        ));
    }

    let validated =
        validate_desktop_batch(&req.actions).map_err(|e| GuardError::Invalid(e.to_string()))?;
    if let Some(unsupported) = validated
        .actions
        .iter()
        .find(|step| matches!(step.action.as_str(), "key_down" | "key_up"))
    {
        return Err(GuardError::Invalid(format!(
            "action '{}' requires sustained held-key semantics, which are not supported; use 'press' with a modifier chord instead",
            unsupported.action
        )));
    }

    let start_cancel_epoch = state.cancel_epoch();
    let displays = query_displays(host, principal).await.unwrap_or_default();
    let effective_display_id = req
        .display_id
        .clone()
        .or_else(|| state.selected_display_id());
    let display = resolve_display(&displays, effective_display_id.as_deref());
    let locked_window_id = state.locked_window_id();
    let enforce_window_only = req.window_only.unwrap_or(false)
        || state.window_only_enabled()
        || locked_window_id.is_some();
    if enforce_window_only && locked_window_id.is_none() {
        return Err(GuardError::WindowLockViolation(
            "window_lock_violation: window_only mode is active but no window is locked".into(),
        ));
    }

    let batch_is_strictly_read_only = validated
        .actions
        .iter()
        .all(|step| matches!(step.action.as_str(), "screenshot" | "wait"));

    let escape_guard = state.enter_active_escape_scope().await;

    let mut step_outputs = Vec::with_capacity(validated.actions.len());
    let mut sanitized_actions = Vec::with_capacity(validated.actions.len());
    let mut media = Vec::new();
    let mut exposed_controls: Option<Vec<SanitizedControlView>> = None;
    let mut last_risk_cost = None;
    let mut any_needs_hand = false;

    for (idx, step) in validated.actions.iter().enumerate() {
        if state.cancel_epoch() != start_cancel_epoch {
            return Err(GuardError::Aborted(
                "aborted_by_stop: execution halted by emergency stop".into(),
            ));
        }

        let fg = match query_foreground_identity(host, principal).await {
            Ok(id) => Some(id),
            Err(_) if !enforce_window_only && batch_is_strictly_read_only => None,
            Err(e) => return Err(GuardError::Execution(e.to_string())),
        };
        if enforce_window_only {
            let locked_id = locked_window_id.as_deref().ok_or_else(|| {
                GuardError::WindowLockViolation(
                    "window_lock_violation: window_only mode is active but no window is locked"
                        .into(),
                )
            })?;
            let fg_id = fg.as_ref().ok_or_else(|| {
                GuardError::Execution("foreground identity unavailable under window_only".into())
            })?;
            if fg_id.window_id != locked_id {
                return Err(GuardError::WindowLockViolation(format!(
                    "window_lock_violation: foreground '{}' does not match locked window '{locked_id}'",
                    escape_hidden_chars(&fg_id.window_id)
                )));
            }
        }

        // Single-use control_ref consumption happens atomically on click_control.
        let consumed_ref: Option<ControlRefEntry> = if step.action == "click_control" {
            let ref_id = step
                .control_ref
                .as_deref()
                .ok_or_else(|| GuardError::Invalid("click_control missing control_ref".into()))?;
            let entry = state
                .take_control_ref_once(ref_id)
                .map_err(GuardError::Invalid)?;
            if enforce_window_only {
                let locked = locked_window_id.as_deref().ok_or_else(|| {
                    GuardError::WindowLockViolation(
                        "window_lock_violation: window_only mode is active but no window is locked"
                            .into(),
                    )
                })?;
                match entry.window_id.as_deref() {
                    Some(entry_win) if entry_win == locked => {}
                    Some(entry_win) => {
                        return Err(GuardError::WindowLockViolation(format!(
                            "window_lock_violation: control ref belongs to window '{entry_win}', locked to '{locked}'"
                        )));
                    }
                    None => {
                        return Err(GuardError::WindowLockViolation(format!(
                            "window_lock_violation: control ref is not bound to locked window '{locked}'"
                        )));
                    }
                }
            }
            Some(entry)
        } else {
            None
        };

        let active_snapshot =
            verify::query_active_controls_snapshot(host, principal, locked_window_id.clone())
                .await
                .unwrap_or_default();
        let active_controls = active_snapshot.controls;

        let (
            norm_x,
            norm_y,
            screen_x,
            screen_y,
            target_control_name,
            target_control_role,
            target_is_password,
        ) = if is_keyboard_action(&step.action) {
            // Keyboard actions ALWAYS target the focused OS control regardless of coordinates.
            let (sx, sy) = normalized_to_display_point(500.0, 500.0, &display);
            let hit = active_controls.iter().find(|c| c.focused);
            let is_pw = active_snapshot.focused_is_password
                || hit.is_some_and(|c| c.is_password || is_password_role(&c.role));
            (
                500.0,
                500.0,
                sx,
                sy,
                hit.filter(|_| !is_pw).map(|c| c.name.clone()),
                hit.map(|c| c.role.clone()),
                is_pw,
            )
        } else if let Some(ref entry) = consumed_ref {
            let cx = entry.bounds.x + entry.bounds.width / 2.0;
            let cy = entry.bounds.y + entry.bounds.height / 2.0;
            let (nx, ny) = display_point_to_normalized(cx, cy, &display);
            let is_pw = is_password_role(&entry.role);
            (
                nx,
                ny,
                cx,
                cy,
                (!is_pw).then(|| entry.raw_name.clone()),
                Some(entry.role.clone()),
                is_pw,
            )
        } else if let (Some(nx), Some(ny)) = (step.x, step.y) {
            let (sx, sy) = normalized_to_display_point(nx, ny, &display);
            let hit = find_control_at_point(&active_controls, sx, sy);
            let is_pw = hit.is_some_and(|c| c.is_password || is_password_role(&c.role));
            (
                nx,
                ny,
                sx,
                sy,
                hit.filter(|_| !is_pw).map(|c| c.name.clone()),
                hit.map(|c| c.role.clone()),
                is_pw,
            )
        } else {
            let (sx, sy) = normalized_to_display_point(500.0, 500.0, &display);
            let hit = find_control_at_point(&active_controls, sx, sy);
            let is_pw = hit.is_some_and(|c| c.is_password || is_password_role(&c.role));
            (
                500.0,
                500.0,
                sx,
                sy,
                hit.filter(|_| !is_pw).map(|c| c.name.clone()),
                hit.map(|c| c.role.clone()),
                is_pw,
            )
        };

        let is_password_target =
            target_is_password || target_control_role.as_deref().is_some_and(is_password_role);
        let effective_role = if is_password_target {
            target_control_role
                .clone()
                .filter(|r| is_password_role(r))
                .or_else(|| Some("password".into()))
        } else {
            target_control_role.clone()
        };
        let risk_ctx = RiskContext {
            control_name: target_control_name.clone(),
            control_role: effective_role,
            foreground_app_id: fg.as_ref().map(|f| f.app_id.clone()),
            foreground_app_name: fg.as_ref().map(|f| f.app_id.clone()),
            foreground_window_title: fg.as_ref().map(|f| f.title.clone()),
            browser_url: None,
            platform: Some(std::env::consts::OS.to_string()),
        };
        let verdict = risk_reviewer::review_desktop_action_risk(
            state,
            principal,
            &req.command_id,
            step,
            &risk_ctx,
            start_cancel_epoch,
        )
        .await?;
        last_risk_cost = Some(verdict.cost);
        any_needs_hand |= verdict.needs_hand;

        let mut safe_step = step.clone();
        if is_password_target && safe_step.text.is_some() {
            safe_step.text = Some("[redacted]".into());
        }
        state.emit_sse_for_tenant(
            &principal.tenant_id,
            OpenskyStreamEvent::ActionProposed {
                command_id: req.command_id.clone(),
                action: safe_step.clone(),
                risk_cost: verdict.cost,
                needs_hand: verdict.needs_hand,
                proposal: verdict.sanitized_proposal.clone(),
            },
        );

        let (review_mode, require_hand, show_overlay_marks) = state.guard_policy_snapshot();
        if should_request_consent(review_mode, &verdict, require_hand, &step.action) {
            let pointer_action = is_pointer_action(&step.action);
            request_and_verify_consent(
                state,
                principal,
                ConsentCheckInput {
                    command_id: &req.command_id,
                    step,
                    verdict: &verdict,
                    effective_display_id: effective_display_id.clone(),
                    locked_window_id: locked_window_id.clone(),
                    norm_x,
                    norm_y,
                    screen_x,
                    screen_y,
                    expected_control_id: consumed_ref.as_ref().map(|e| e.control_id.clone()),
                    is_pointer_action: pointer_action,
                    require_capture: pointer_action,
                },
            )
            .await?;
        }

        if state.cancel_epoch() != start_cancel_epoch {
            return Err(GuardError::Aborted(
                "aborted_by_stop: execution halted before dispatch".into(),
            ));
        }

        let step_result = dispatch_single_action(
            state,
            principal,
            step,
            &DispatchTarget {
                session_id: &req.session_id,
                turn_key: &req.turn_key,
                display: &display,
                effective_display_id: effective_display_id.as_deref(),
                locked_window_id: locked_window_id.as_deref(),
                screen_x,
                screen_y,
                show_overlay_marks,
                consumed_ref: consumed_ref.as_ref(),
                start_cancel_epoch,
            },
            &mut media,
            &mut exposed_controls,
        )
        .await?;

        learning::record_sanitized_action(
            state,
            &principal.tenant_id,
            step,
            target_control_name.as_deref(),
            is_password_target,
        );
        state.emit_sse_for_tenant(
            &principal.tenant_id,
            OpenskyStreamEvent::ActionCompleted {
                command_id: req.command_id.clone(),
                action: step.action.clone(),
                ok: true,
                detail: None,
            },
        );
        sanitized_actions.push(safe_step);
        step_outputs.push(json!({
            "index": idx,
            "action": step.action,
            "ok": true,
            "result": step_result,
        }));
    }

    escape_guard.release().await;

    Ok(BatchExecutionOutcome {
        steps: step_outputs,
        sanitized_actions,
        controls: exposed_controls,
        media,
        last_risk_cost,
        any_needs_hand,
    })
}

struct ConsentCheckInput<'a> {
    command_id: &'a str,
    step: &'a DesktopActionDto,
    verdict: &'a RiskVerdict,
    effective_display_id: Option<String>,
    locked_window_id: Option<String>,
    norm_x: f64,
    norm_y: f64,
    screen_x: f64,
    screen_y: f64,
    expected_control_id: Option<String>,
    is_pointer_action: bool,
    require_capture: bool,
}

async fn request_and_verify_consent(
    state: &OpenskyState,
    principal: &PrincipalContext,
    input: ConsentCheckInput<'_>,
) -> Result<(), GuardError> {
    let ConsentCheckInput {
        command_id,
        step,
        verdict,
        effective_display_id,
        locked_window_id,
        norm_x,
        norm_y,
        screen_x,
        screen_y,
        expected_control_id,
        is_pointer_action,
        require_capture,
    } = input;
    let host = state.host();
    let snapshot = capture_target_snapshot(
        host,
        principal,
        SnapshotTarget {
            display_id: effective_display_id.clone(),
            window_id: locked_window_id.clone(),
            norm_x,
            norm_y,
            screen_x,
            screen_y,
            expected_control_id,
            is_pointer_action,
            require_capture,
        },
    )
    .await
    .map_err(|e| GuardError::Execution(e.to_string()))?;

    let request_id = format!("consent-{}", uuid::Uuid::new_v4());
    let title = consent_title_for_cost(verdict.cost).to_string();
    let summary = format!(
        "{} (window \"{}\")",
        verdict.sanitized_proposal,
        escape_hidden_chars(&snapshot.foreground.title)
    );
    let request_hash = compute_request_hash(
        step,
        &snapshot.foreground.identity_hash,
        snapshot.pixel_patch_hash.as_deref(),
    );

    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::ConsentRequired {
            request_id: request_id.clone(),
            title: title.clone(),
            summary: summary.clone(),
            risk_cost: verdict.cost,
            needs_hand: verdict.needs_hand,
        },
    );

    let consent_resp = host
        .desktop_consent_request(
            principal,
            DesktopConsentProposal {
                title,
                summary,
                action_kind: step.action.clone(),
                preview_image_base64: snapshot.preview_image_base64.clone(),
                request_hash,
                timeout_ms: Some(30_000),
                requires_scroll: verdict.needs_hand,
            },
        )
        .await
        .map_err(|e| GuardError::Execution(e.to_string()))?;

    let has_valid_token = consent_resp
        .token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let approved_with_token = consent_resp.approved && has_valid_token;

    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::ConsentResolved {
            request_id,
            approved: approved_with_token,
            reason: if consent_resp.approved && !has_valid_token {
                Some("missing_host_consent_token".into())
            } else {
                consent_resp.reason.clone()
            },
        },
    );

    if !approved_with_token {
        let reason = if !consent_resp.approved {
            consent_resp
                .reason
                .unwrap_or_else(|| "consent_denied".into())
        } else {
            "missing_host_consent_token".into()
        };
        state.emit_sse_for_tenant(
            &principal.tenant_id,
            OpenskyStreamEvent::ActionCompleted {
                command_id: command_id.to_string(),
                action: step.action.clone(),
                ok: false,
                detail: Some(reason.clone()),
            },
        );
        return Err(GuardError::ConsentDenied(format!(
            "desktop action denied by user or host consent: {reason}"
        )));
    }

    // Re-check epoch, foreground window identity hash, focused AX control,
    // target AX control, and target pixel patch hash AFTER approval returns.
    // Zero retries on drift!
    if let Err(drift_reason) = verify_post_approval_no_drift(
        host,
        principal,
        &snapshot,
        effective_display_id,
        locked_window_id,
    )
    .await
    {
        state.emit_sse_for_tenant(
            &principal.tenant_id,
            OpenskyStreamEvent::ActionCompleted {
                command_id: command_id.to_string(),
                action: step.action.clone(),
                ok: false,
                detail: Some(drift_reason.clone()),
            },
        );
        return Err(GuardError::Drift(drift_reason));
    }

    Ok(())
}

/// Handles `event:handle:tools.invoke.desktop` and returns `ToolResult`-compatible
/// `{ "output": "<json>", "media": Vec<MediaAttachment> }`.
pub async fn execute_desktop_tool(
    state: &OpenskyState,
    env: &EventEnvelope,
) -> RuntimeResult<Value> {
    let args = env
        .payload
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| env.payload.clone());
    let session_id = env
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("default");
    validate_session_id(session_id)
        .map_err(|_| env.reject_tool("INVALID_PARAMS: invalid session_id"))?;
    let bound_scope = state.session_turn_scope(&env.tenant_id, session_id);
    let arg_display = args
        .get("display_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let display_id = match (
        bound_scope.as_ref().and_then(|s| s.display_id.as_deref()),
        arg_display,
    ) {
        (Some(bound), Some(arg)) if arg != bound => {
            return Err(env.reject_tool(format!(
                "DISPLAY_SCOPE_VIOLATION: requested display '{arg}' does not match delegated turn display '{bound}'"
            )));
        }
        (Some(bound), _) => Some(bound.to_owned()),
        (None, arg) => arg.map(str::to_owned),
    };
    let arg_window_only = args.get("window_only").and_then(Value::as_bool);
    let bound_window_only = bound_scope.as_ref().and_then(|s| s.window_only);
    let window_only = if bound_window_only == Some(true) || arg_window_only == Some(true) {
        Some(true)
    } else {
        bound_window_only.or(arg_window_only)
    };

    let actions: Vec<DesktopActionDto> = if let Some(arr) = args.get("actions") {
        serde_json::from_value(arr.clone())
            .map_err(|e| env.reject_tool(format!("INVALID_PARAMS: invalid actions array: {e}")))?
    } else if args.get("action").is_some() {
        let single: DesktopActionDto = serde_json::from_value(args)
            .map_err(|e| env.reject_tool(format!("INVALID_PARAMS: invalid desktop action: {e}")))?;
        vec![single]
    } else {
        return Err(env.reject_tool("INVALID_PARAMS: desktop tool requires 'actions' array"));
    };

    // Share the 3-crop zoom budget across all `desktop` tool calls in the same turn/session.
    // Cleared at new turn start (`agent_turn.rs`), `emergency_stop`, and `agent.session.deleted`.
    let turn_key = OpenskyState::session_zoom_key(&env.tenant_id, session_id);
    let outcome = execute_batch(
        state,
        &env.to_principal(),
        BatchExecutionRequest {
            command_id: format!("tool-{}", uuid::Uuid::new_v4()),
            session_id: session_id.to_string(),
            turn_key,
            actions,
            display_id,
            window_only,
        },
    )
    .await
    .map_err(|err| err.into_runtime_error(env))?;

    let mut payload = json!({
        "ok": true,
        "steps": outcome.steps,
    });
    if let Some(controls) = outcome.controls {
        payload["controls"] = json!(controls);
    }
    let output_str = serde_json::to_string(&payload)
        .map_err(|e| RuntimeError::Other(format!("serialize desktop tool output: {e}")))?;
    Ok(json!({
        "output": output_str,
        "media": outcome.media,
    }))
}
