//! Floating Bar AI bridge routing non-local commands to a dedicated Desktop
//! Assistant session via `agent.command.send_message` with `bypass_execution_router: true`,
//! narrowed `allowed_tools_override: ["desktop"]`, Opensky system prompt, and
//! inline screenshot attachment.

use std::time::{SystemTime, UNIX_EPOCH};

use agistack_agent_runtime_contracts::{validate_session_id, TOPIC_AGENT_CMD_SEND};
use agistack_opensky_contracts::{
    OpenskyCommandRequest, OpenskyCommandResponse, OpenskyStreamEvent, TOOL_DESKTOP,
};
use agistack_runtime::{PrincipalContext, RuntimeError};
use serde_json::{json, Value};

use crate::guard::verify::{
    clean_name, query_active_controls, query_capture_frame, query_foreground_identity,
    SanitizedControlView,
};
use crate::plugin::OpenskyState;

const TOPIC_AGENT_CMD_CANCEL: &str = "agent.command.cancel";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sanitize_session_segment(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "user".into()
    } else {
        trimmed.chars().take(40).collect()
    }
}

fn sanitize_prompt_field(raw: &str, max_chars: usize, strip_brackets: bool) -> String {
    let cleaned = clean_name(raw);
    let single_line: String = cleaned
        .chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' | '\u{000B}' | '\u{000C}' | '\u{0085}' | '\u{2028}' | '\u{2029}' => {
                ' '
            }
            '"' => '\'',
            '[' | ']' if strip_brackets => ' ',
            other => other,
        })
        .collect();
    let collapsed = single_line.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max_chars).collect()
}

fn resolve_desktop_session_id(
    state: &OpenskyState,
    principal: &PrincipalContext,
    requested: Option<&str>,
) -> String {
    let user_key = format!(
        "{}:{}",
        principal.tenant_id,
        sanitize_session_segment(&principal.user_id)
    );
    let user_slug = sanitize_session_segment(&principal.user_id);

    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.eq_ignore_ascii_case("new") || raw.eq_ignore_ascii_case("reset") {
            let short = &uuid::Uuid::new_v4().simple().to_string()[..8];
            let fresh = format!("opensky-desktop-{user_slug}-{short}");
            state.set_desktop_session_id(&user_key, fresh.clone());
            return fresh;
        }
        if validate_session_id(raw).is_ok() {
            state.set_desktop_session_id(&user_key, raw.to_string());
            return raw.to_string();
        }
    }

    if let Some(existing) = state.desktop_session_id(&user_key) {
        return existing;
    }
    let default_id = format!("opensky-desktop-{user_slug}");
    state.set_desktop_session_id(&user_key, default_id.clone());
    default_id
}

fn build_desktop_system_prompt(
    locale: &str,
    fg_title: &str,
    fg_app: &str,
    controls: Option<&[SanitizedControlView]>,
) -> String {
    let safe_locale = sanitize_prompt_field(locale, 32, true);
    let safe_title = sanitize_prompt_field(fg_title, 160, false);
    let safe_app = sanitize_prompt_field(fg_app, 96, false);
    let mut prompt = format!(
        "You are Opensky Desktop Assistant (locale: {safe_locale}).\n\
         Operate the user's desktop strictly through the `{TOOL_DESKTOP}` tool.\n\
         Rules:\n\
         1. Emit only validated closed-set actions (click, double_click, right_click, middle_click, move, drag, scroll, type, press, wait, screenshot, label, zoom, click_control), max 16 per batch.\n\
         2. Every action MUST include a non-empty `effect` string and coordinates normalized to 0..=1000.\n\
         3. Prefer single-use `click_control` refs when available; never reuse an expired ref.\n\
         4. Limit `zoom` close-ups to at most 3 crops per turn.\n\
         5. Never retry automatically after user denial, emergency stop, or focus/pixel drift.\n\
         Current foreground window: \"{safe_title}\" (app: {safe_app})."
    );

    if let Some(list) = controls {
        if !list.is_empty() {
            prompt.push_str("\nVisible sanitized controls (single-use refs):");
            for c in list.iter().take(48) {
                let safe_ref = sanitize_prompt_field(&c.control_ref, 64, true);
                let safe_role = sanitize_prompt_field(&c.role, 48, true);
                let safe_name = sanitize_prompt_field(&c.name, 160, false);
                prompt.push_str(&format!("\n- {safe_ref} [{safe_role}] \"{safe_name}\""));
            }
        }
    }
    prompt
}

fn fail_agent_turn(
    state: &OpenskyState,
    principal: &PrincipalContext,
    status: u16,
    msg: String,
) -> (u16, String) {
    state.set_activity(false, "trouble");
    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::Error {
            code: "AGENT_UNAVAILABLE".into(),
            message: msg.clone(),
        },
    );
    state.broadcast_status_for_tenant(&principal.tenant_id);
    (status, msg)
}

/// Dispatches a non-local Floating Bar command to `agistack.agent-runtime`
/// strictly narrowed to the `desktop` tool with an inline screenshot attachment.
pub async fn run_floating_bar_agent_turn(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
    req: &OpenskyCommandRequest,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let host = state.host();
    if host.runtime_profile() != "desktop" {
        return Err((
            403,
            "Opensky desktop assistant requires the desktop runtime profile".into(),
        ));
    }

    let locked_window_id = state.locked_window_id();
    let enforce_window_only = req.window_only.unwrap_or(false)
        || state.window_only_enabled()
        || locked_window_id.is_some();
    if enforce_window_only && locked_window_id.is_none() {
        return Err((
            400,
            "window_lock_violation: window_only mode is active but no window is locked".into(),
        ));
    }

    // Fail closed BEFORE capturing any screen pixels, foreground metadata, or
    // accessibility controls when agent-turn delegation is unauthorized or absent.
    let send_capability = format!("event:request:{TOPIC_AGENT_CMD_SEND}");
    if let Err(err) = host.require_capability(&principal.tenant_id, &send_capability) {
        return Err(fail_agent_turn(
            state,
            principal,
            403,
            format!("permission_denied: {err}"),
        ));
    }
    if host
        .providers_for_capability("capability:agent-runtime")
        .is_empty()
    {
        return Err(fail_agent_turn(
            state,
            principal,
            503,
            "agent_runtime_unavailable: no active agent-runtime provider".into(),
        ));
    }

    let session_id = resolve_desktop_session_id(state, principal, req.session_id.as_deref());
    // Reset per-turn zoom crop budget for this desktop session when a new turn begins.
    state.clear_session_zoom_budget(&principal.tenant_id, &session_id);

    let display_id = req
        .display_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| state.selected_display_id());

    let fg = query_foreground_identity(host, principal).await.ok();
    let fg_title = fg
        .as_ref()
        .map(|f| f.title.as_str())
        .unwrap_or("Unknown Window");
    let fg_app = fg.as_ref().map(|f| f.app_id.as_str()).unwrap_or("unknown");

    let frame = query_capture_frame(
        host,
        principal,
        display_id.clone(),
        locked_window_id.clone(),
    )
    .await
    .ok();
    let mut inline_attachments = Vec::new();
    if let Some(ref f) = frame {
        inline_attachments.push(json!({
            "media_type": f.mime_type,
            "data_base64": f.data_base64,
            "filename": "opensky-screen.png",
        }));
    }

    let issued_controls = if state.share_controls() {
        let raw_controls = query_active_controls(host, principal, locked_window_id.clone())
            .await
            .unwrap_or_default();
        Some(state.issue_control_refs(raw_controls, locked_window_id))
    } else {
        None
    };
    let shared_controls = issued_controls.as_deref();

    let locale = req.locale.clone().unwrap_or_else(|| state.locale());
    let system_prompt = build_desktop_system_prompt(&locale, fg_title, fg_app, shared_controls);

    state.set_activity(true, "acting");
    state.broadcast_status_for_tenant(&principal.tenant_id);
    let _turn_scope_guard = state.enter_session_turn_scope(
        &principal.tenant_id,
        &session_id,
        display_id,
        req.window_only,
    );
    let escape_guard = state.enter_active_escape_scope().await;

    let payload = json!({
        "session_id": session_id,
        "message": req.text,
        "bypass_execution_router": true,
        "allowed_tools_override": [TOOL_DESKTOP],
        "system_prompt_override": system_prompt,
        "inline_attachments": inline_attachments,
    });

    let reply = host
        .events_request(principal, TOPIC_AGENT_CMD_SEND, payload)
        .await;
    escape_guard.release().await;

    match reply {
        Ok(val) => {
            let reason = val
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("completed")
                .to_string();
            let final_text = val
                .get("final_text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            state.set_activity(false, "reply");
            state.emit_sse_for_tenant(
                &principal.tenant_id,
                OpenskyStreamEvent::Note {
                    text: final_text.clone(),
                    timestamp_ms: now_ms(),
                },
            );
            state.broadcast_status_for_tenant(&principal.tenant_id);
            Ok(OpenskyCommandResponse {
                command_id,
                handled_locally: false,
                status: reason,
                message: final_text,
                risk_cost: None,
                needs_hand: false,
                actions: Vec::new(),
            })
        }
        Err(err) => {
            let (status, msg) = match err {
                RuntimeError::PermissionDenied { .. } => (403, format!("permission_denied: {err}")),
                other => (503, format!("agent_runtime_unavailable: {other}")),
            };
            Err(fail_agent_turn(state, principal, status, msg))
        }
    }
}

/// Best-effort cancellation of any active Opensky desktop agent session on Emergency Stop.
pub async fn cancel_active_desktop_session(state: &OpenskyState, principal: &PrincipalContext) {
    let user_key = format!(
        "{}:{}",
        principal.tenant_id,
        sanitize_session_segment(&principal.user_id)
    );
    let Some(session_id) = state.desktop_session_id(&user_key) else {
        return;
    };
    let _ = state
        .host()
        .events_request(
            principal,
            TOPIC_AGENT_CMD_CANCEL,
            json!({
                "session_id": session_id,
                "bypass_execution_router": true,
            }),
        )
        .await;
}

/// Best-effort cancellation of all tracked Opensky desktop agent sessions across tenants
/// when an OS-wide Escape or Tray Stop epoch bump arrives.
pub async fn cancel_all_desktop_sessions(state: &OpenskyState, principal: &PrincipalContext) {
    for session_id in state.all_desktop_session_ids() {
        let _ = state
            .host()
            .events_request(
                principal,
                TOPIC_AGENT_CMD_CANCEL,
                json!({
                    "session_id": session_id,
                    "bypass_execution_router": true,
                }),
            )
            .await;
    }
}
