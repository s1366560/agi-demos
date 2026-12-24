//! Isolated single-origin browser command coordinator for `agistack.opensky`.
//!
//! Coordinates `/browser open <https-url>` and `/browser click|type|select|in|close`
//! with 2-rAF isolated-world control locating, target preview capture, audited
//! agent risk review, mandatory `desktop:consent` hand approval, Host-verified
//! `ConsentToken` commit dispatch, and pre/post pixel & DOM mutation verification
//! without automatic retries.

mod net;

use agistack_opensky_contracts::{
    DesktopActionDto, OpenskyCommandResponse, OpenskyStreamEvent, RiskCostDto,
};
use agistack_runtime::{DesktopBrowserRequest, DesktopConsentProposal, PrincipalContext};
use serde_json::{json, Value};

use crate::guard::risk_reviewer::review_desktop_action_risk;
use crate::plugin::{BrowserSessionRecord, OpenskyState};
use crate::policy::{escape_hidden_chars, BrowserCommand, RiskContext};
use net::{
    compute_browser_request_hash, extract_https_host, is_blocked_host, validate_https_origin,
    BrowserRequestHashInput,
};

fn browser_ok(
    command_id: String,
    message: impl Into<String>,
    risk_cost: Option<RiskCostDto>,
    needs_hand: bool,
) -> OpenskyCommandResponse {
    OpenskyCommandResponse {
        command_id,
        handled_locally: true,
        status: "completed".into(),
        message: message.into(),
        risk_cost,
        needs_hand,
        actions: Vec::new(),
    }
}

fn synthetic_action_for_risk(
    action_kind: &str,
    name: &str,
    scope: Option<&str>,
    value_text: Option<&str>,
) -> DesktopActionDto {
    let effect = match scope {
        Some(s) => format!("browser in {s} > {action_kind} {name}"),
        None => format!("browser {action_kind} {name}"),
    };
    DesktopActionDto {
        action: match action_kind {
            "type" => "type".into(),
            _ => "click".into(),
        },
        effect,
        x: None,
        y: None,
        to_x: None,
        to_y: None,
        w: None,
        h: None,
        dx: None,
        dy: None,
        text: value_text.map(str::to_owned),
        control_ref: None,
        duration_ms: None,
    }
}

fn consent_title_for_browser_action(action_kind: &str) -> &'static str {
    match action_kind {
        "click" => "Confirm browser click?",
        "type" => "Confirm browser text entry?",
        "select" => "Confirm browser option selection?",
        _ => "Confirm browser action?",
    }
}

/// Executes parsed isolated browser protocol directives (`/browser open <https-url>`,
/// `/browser click|type|select|in|close`).
pub async fn execute_browser_command(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
    cmd: BrowserCommand,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    match cmd {
        BrowserCommand::Open { url } => execute_open(state, principal, command_id, url).await,
        BrowserCommand::Close => execute_close(state, principal, command_id).await,
        BrowserCommand::Click { name, scope } => {
            execute_interactive(
                state,
                principal,
                command_id,
                InteractiveBrowserStep {
                    action: "click",
                    name,
                    scope,
                    value_text: None,
                    select_option: None,
                },
            )
            .await
        }
        BrowserCommand::Type { name, text, scope } => {
            execute_interactive(
                state,
                principal,
                command_id,
                InteractiveBrowserStep {
                    action: "type",
                    name,
                    scope,
                    value_text: Some(text),
                    select_option: None,
                },
            )
            .await
        }
        BrowserCommand::Select {
            name,
            option,
            scope,
        } => {
            execute_interactive(
                state,
                principal,
                command_id,
                InteractiveBrowserStep {
                    action: "select",
                    name,
                    scope,
                    value_text: None,
                    select_option: Some(option),
                },
            )
            .await
        }
        BrowserCommand::Invalid => Err((400, "invalid isolated browser command syntax".into())),
    }
}

async fn execute_open(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
    url: String,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let Some(host_str) = extract_https_host(&url) else {
        return Err((
            400,
            "isolated browser requires a valid public https:// URL".into(),
        ));
    };
    if is_blocked_host(host_str) {
        return Err((
            403,
            "isolated browser blocks loopback and private network hosts".into(),
        ));
    }

    if let Some(existing) = state.take_active_browser_session(&principal.tenant_id) {
        let _ = state
            .host()
            .desktop_browser_call(
                principal,
                DesktopBrowserRequest::Close {
                    session_id: existing.session_id,
                },
            )
            .await;
    }

    let resp = state
        .host()
        .desktop_browser_call(
            principal,
            DesktopBrowserRequest::Open {
                url: url.clone(),
                session_id: None,
                title: None,
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;

    if !resp.ok {
        return Err((
            400,
            resp.error
                .unwrap_or_else(|| "isolated browser open failed".into()),
        ));
    }

    let session_id = resp
        .data
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            (
                502,
                "isolated browser open response missing session_id".into(),
            )
        })?;

    let Some(origin) = resp
        .data
        .get("origin")
        .and_then(Value::as_str)
        .and_then(validate_https_origin)
    else {
        let _ = state
            .host()
            .desktop_browser_call(principal, DesktopBrowserRequest::Close { session_id })
            .await;
        return Err((
            502,
            "isolated browser open response missing valid https:// origin".into(),
        ));
    };

    let final_url = resp
        .data
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or(&url)
        .to_string();

    // Close any session displaced by a concurrent open for the same tenant.
    if let Some(displaced) = state.set_active_browser_session(
        &principal.tenant_id,
        Some(BrowserSessionRecord {
            session_id,
            origin,
            url: final_url.clone(),
        }),
    ) {
        let _ = state
            .host()
            .desktop_browser_call(
                principal,
                DesktopBrowserRequest::Close {
                    session_id: displaced.session_id,
                },
            )
            .await;
    }

    Ok(browser_ok(
        command_id,
        format!(
            "Opened isolated browser at {}",
            escape_hidden_chars(&final_url)
        ),
        None,
        false,
    ))
}

async fn execute_close(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    // Strictly scoped to this tenant's own recorded session: never emit a wildcard close.
    let Some(session) = state.take_active_browser_session(&principal.tenant_id) else {
        return Ok(browser_ok(
            command_id,
            "No active isolated browser session",
            None,
            false,
        ));
    };

    let resp = state
        .host()
        .desktop_browser_call(
            principal,
            DesktopBrowserRequest::Close {
                session_id: session.session_id,
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;
    if !resp.ok {
        return Err((
            503,
            resp.error
                .unwrap_or_else(|| "isolated browser close failed".into()),
        ));
    }

    Ok(browser_ok(
        command_id,
        "Closed isolated browser",
        None,
        false,
    ))
}

struct InteractiveBrowserStep {
    action: &'static str,
    name: String,
    scope: Option<String>,
    value_text: Option<String>,
    select_option: Option<String>,
}

async fn execute_interactive(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
    step: InteractiveBrowserStep,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let host = state.host();
    let session = state
        .active_browser_session(&principal.tenant_id)
        .ok_or_else(|| {
            (
                400,
                "no active isolated browser session; run '/browser open <https-url>' first".into(),
            )
        })?;
    let start_cancel_epoch = state.cancel_epoch();

    // 1. Locate control in isolated world with 2-rAF stability verification.
    let selector = json!({
        "action": step.action,
        "scope": step.scope,
        "option": step.select_option,
    })
    .to_string();

    let locate_resp = host
        .desktop_browser_call(
            principal,
            DesktopBrowserRequest::Locate {
                session_id: session.session_id.clone(),
                query: Some(step.name.clone()),
                selector: Some(selector),
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;
    if !locate_resp.ok {
        return Err((
            409,
            locate_resp
                .error
                .unwrap_or_else(|| "isolated browser control locate failed".into()),
        ));
    }

    let stable_frames = locate_resp
        .data
        .get("stable_frames")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if stable_frames < 2 {
        return Err((
            409,
            "browser_unstable_control: control did not stabilize across 2 animation frames".into(),
        ));
    }

    let control_id = locate_resp
        .data
        .get("control_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| (502, "browser.locate response missing control_id".into()))?;
    let located_origin = locate_resp
        .data
        .get("origin")
        .and_then(Value::as_str)
        .and_then(validate_https_origin)
        .ok_or_else(|| {
            (
                403,
                "browser_origin_mismatch: isolated browser locate missing valid origin".into(),
            )
        })?;
    if located_origin != session.origin {
        return Err((
            403,
            "browser_origin_mismatch: isolated browser origin changed".into(),
        ));
    }
    let located_url = locate_resp
        .data
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or(&session.url)
        .to_string();
    let located_role = locate_resp
        .data
        .get("role")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let locate_dom_hash = locate_resp
        .data
        .get("dom_state_hash")
        .and_then(Value::as_str)
        .map(str::to_owned);

    if state.cancel_epoch() != start_cancel_epoch {
        return Err((409, "aborted_by_stop".into()));
    }

    // 2. Capture target preview crop and pre-commit pixel/DOM hashes.
    let preview_value = match (&step.value_text, &step.select_option) {
        (Some(text), _) => Some(json!({ "text": text })),
        (_, Some(opt)) => Some(json!({ "option": opt })),
        _ => None,
    };
    let preview_resp = host
        .desktop_browser_call(
            principal,
            DesktopBrowserRequest::Preview {
                session_id: session.session_id.clone(),
                control_id: Some(control_id.clone()),
                action: Some(step.action.into()),
                value: preview_value,
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;
    if !preview_resp.ok {
        return Err((
            409,
            preview_resp
                .error
                .unwrap_or_else(|| "isolated browser preview failed".into()),
        ));
    }

    let preview_b64 = preview_resp
        .data
        .get("preview_image_base64")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            (
                409,
                "browser_preview_missing_image: target preview crop required before hand consent"
                    .into(),
            )
        })?;
    let before_pixel_hash = preview_resp
        .data
        .get("pixel_hash")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let before_dom_hash = preview_resp
        .data
        .get("dom_state_hash")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(locate_dom_hash);

    if state.cancel_epoch() != start_cancel_epoch {
        return Err((409, "aborted_by_stop".into()));
    }

    // 3. Audited agent risk classification + mandatory `desktop:consent` hand approval
    // (never skipped even under review_mode=never).
    let synthetic = synthetic_action_for_risk(
        step.action,
        &step.name,
        step.scope.as_deref(),
        step.value_text.as_deref().or(step.select_option.as_deref()),
    );
    let scoped_control_name = match &step.scope {
        Some(scope) => format!("{scope} > {}", step.name),
        None => step.name.clone(),
    };
    let risk_verdict = review_desktop_action_risk(
        state,
        principal,
        &command_id,
        &synthetic,
        &RiskContext {
            control_name: Some(scoped_control_name),
            control_role: located_role,
            foreground_app_id: Some("isolated-browser".into()),
            foreground_app_name: Some("Isolated Browser".into()),
            foreground_window_title: Some(located_origin.clone()),
            browser_url: Some(located_url.clone()),
            platform: Some(std::env::consts::OS.to_string()),
        },
        start_cancel_epoch,
    )
    .await
    .map_err(|e| (409, e.to_string()))?;

    let scope_desc = step
        .scope
        .as_deref()
        .map(|s| format!(" in \"{}\"", escape_hidden_chars(s)))
        .unwrap_or_default();
    let target_desc = match (&step.value_text, &step.select_option) {
        (Some(_), _) => format!(
            "Type into \"{}\"{scope_desc} on {}",
            escape_hidden_chars(&step.name),
            escape_hidden_chars(&located_origin)
        ),
        (_, Some(opt)) => format!(
            "Select \"{}\" in \"{}\"{scope_desc} on {}",
            escape_hidden_chars(opt),
            escape_hidden_chars(&step.name),
            escape_hidden_chars(&located_origin)
        ),
        _ => format!(
            "Click \"{}\"{scope_desc} on {}",
            escape_hidden_chars(&step.name),
            escape_hidden_chars(&located_origin)
        ),
    };

    let request_hash = compute_browser_request_hash(&BrowserRequestHashInput {
        session_id: &session.session_id,
        control_id: &control_id,
        action: step.action,
        origin: &located_origin,
        name: &step.name,
        scope: step.scope.as_deref(),
        value_text: step.value_text.as_deref(),
        select_option: step.select_option.as_deref(),
        before_dom_hash: before_dom_hash.as_deref(),
        before_pixel_hash: before_pixel_hash.as_deref(),
    });

    let consent_req_id = format!("consent-{}", uuid::Uuid::new_v4());
    let title = consent_title_for_browser_action(step.action).to_string();
    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::ConsentRequired {
            request_id: consent_req_id.clone(),
            title: title.clone(),
            summary: target_desc.clone(),
            risk_cost: risk_verdict.cost,
            needs_hand: true,
        },
    );

    let consent_verdict = host
        .desktop_consent_request(
            principal,
            DesktopConsentProposal {
                title,
                summary: target_desc,
                action_kind: format!("browser_{}", step.action),
                preview_image_base64: Some(preview_b64),
                request_hash: request_hash.clone(),
                timeout_ms: Some(30_000),
                requires_scroll: true,
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;

    let token_opt = consent_verdict
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let approved_with_token = consent_verdict.approved && token_opt.is_some();

    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::ConsentResolved {
            request_id: consent_req_id,
            approved: approved_with_token,
            reason: if consent_verdict.approved && token_opt.is_none() {
                Some("missing_host_consent_token".into())
            } else {
                consent_verdict.reason.clone()
            },
        },
    );

    let Some(consent_token) = token_opt.filter(|_| consent_verdict.approved) else {
        let reason = if !consent_verdict.approved {
            consent_verdict
                .reason
                .unwrap_or_else(|| "consent_denied".into())
        } else {
            "missing_host_consent_token".into()
        };
        emit_browser_completed(
            state,
            &principal.tenant_id,
            &command_id,
            step.action,
            false,
            Some(reason.clone()),
        );
        return Err((
            403,
            format!("isolated browser action denied by user or host consent: {reason}"),
        ));
    };

    if state.cancel_epoch() != start_cancel_epoch {
        return Err((409, "aborted_by_stop".into()));
    }

    // 4. Commit with Host-minted single-use ConsentToken (Host verifies before Electron).
    let commit_resp = host
        .desktop_browser_call(
            principal,
            DesktopBrowserRequest::Commit {
                session_id: session.session_id,
                control_id,
                action: step.action.into(),
                request_hash,
                consent_token,
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;

    if !commit_resp.ok {
        let reason = commit_resp
            .error
            .unwrap_or_else(|| "isolated browser commit failed".into());
        emit_browser_completed(
            state,
            &principal.tenant_id,
            &command_id,
            step.action,
            false,
            Some(reason.clone()),
        );
        return Err((409, reason));
    }

    // 5. Verify pre/post DOM & pixel mutation WITHOUT automatic retries.
    let committed = commit_resp
        .data
        .get("committed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let confirmed = commit_resp.data.get("confirmed").and_then(Value::as_bool);
    let after_dom_hash = commit_resp
        .data
        .get("after_dom_hash")
        .and_then(Value::as_str);
    let after_pixel_hash = commit_resp
        .data
        .get("after_pixel_hash")
        .and_then(Value::as_str);

    let dom_mutated = commit_resp
        .data
        .get("dom_changed")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || before_dom_hash
            .as_deref()
            .zip(after_dom_hash)
            .is_some_and(|(before, after)| before != after);
    let pixel_mutated = commit_resp
        .data
        .get("pixel_changed")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || before_pixel_hash
            .as_deref()
            .zip(after_pixel_hash)
            .is_some_and(|(before, after)| before != after);

    let mutation_verified = match step.action {
        "type" | "select" => dom_mutated,
        _ => dom_mutated || pixel_mutated,
    };

    if !committed || confirmed == Some(false) || !mutation_verified {
        let detail = "browser_post_commit_unverified: no DOM or pixel mutation confirmed after commit (zero automatic retries)".to_string();
        emit_browser_completed(
            state,
            &principal.tenant_id,
            &command_id,
            step.action,
            false,
            Some(detail.clone()),
        );
        return Err((409, detail));
    }

    emit_browser_completed(
        state,
        &principal.tenant_id,
        &command_id,
        step.action,
        true,
        None,
    );
    Ok(browser_ok(
        command_id,
        format!(
            "Browser {} \"{}\" verified",
            step.action,
            escape_hidden_chars(&step.name)
        ),
        Some(risk_verdict.cost),
        true,
    ))
}

fn emit_browser_completed(
    state: &OpenskyState,
    tenant_id: &str,
    command_id: &str,
    action: &str,
    ok: bool,
    detail: Option<String>,
) {
    state.emit_sse_for_tenant(
        tenant_id,
        OpenskyStreamEvent::ActionCompleted {
            command_id: command_id.to_string(),
            action: format!("browser_{action}"),
            ok,
            detail,
        },
    );
}
