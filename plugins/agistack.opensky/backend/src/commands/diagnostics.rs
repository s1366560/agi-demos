//! Non-destructive Opensky desktop capability and health diagnostics.

use std::time::{SystemTime, UNIX_EPOCH};

use agistack_opensky_contracts::{OpenskyDiagnosticItemDto, OpenskyDiagnosticsDto};
use agistack_runtime::{DesktopInspectRequest, PrincipalContext};
use serde_json::Value;

use crate::guard::verify::query_displays;
use crate::plugin::OpenskyState;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Runs non-destructive desktop capability, display, and safety-policy diagnostics.
pub async fn run_diagnostics(
    state: &OpenskyState,
    principal: &PrincipalContext,
) -> OpenskyDiagnosticsDto {
    let host = state.host();
    let mut items = Vec::new();
    let mut platform = std::env::consts::OS.to_string();

    if host.runtime_profile() != "desktop" {
        items.push(OpenskyDiagnosticItemDto {
            name: "desktop_profile".into(),
            ok: false,
            skipped: true,
            detail: "Opensky diagnostics require the desktop runtime profile".into(),
        });
        return OpenskyDiagnosticsDto {
            platform,
            all_ok: false,
            items,
            checked_at_ms: now_ms(),
        };
    }

    match host
        .desktop_inspect_call(principal, DesktopInspectRequest::Capabilities)
        .await
    {
        Ok(resp) if resp.ok => {
            if let Some(p) = resp
                .data
                .get("driver")
                .and_then(|d| d.get("platform"))
                .and_then(Value::as_str)
            {
                platform = p.to_string();
            }
            let input_ok = resp
                .data
                .get("driver")
                .and_then(|d| d.get("input_available"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ax_ok = resp
                .data
                .get("driver")
                .and_then(|d| d.get("accessibility_available"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let cap_ok = resp
                .data
                .get("driver")
                .and_then(|d| d.get("capture_available"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            items.push(OpenskyDiagnosticItemDto {
                name: "desktop_input".into(),
                ok: input_ok,
                skipped: false,
                detail: if input_ok {
                    "Input driver available".into()
                } else {
                    "Input driver unavailable".into()
                },
            });
            items.push(OpenskyDiagnosticItemDto {
                name: "accessibility".into(),
                ok: ax_ok,
                skipped: false,
                detail: if ax_ok {
                    "Accessibility control inspection ready".into()
                } else {
                    "Accessibility permission or backend unavailable".into()
                },
            });
            items.push(OpenskyDiagnosticItemDto {
                name: "screen_capture".into(),
                ok: cap_ok,
                skipped: false,
                detail: if cap_ok {
                    "Screen capture available".into()
                } else {
                    "Screen capture permission or backend unavailable".into()
                },
            });
        }
        Ok(resp) => items.push(OpenskyDiagnosticItemDto {
            name: "desktop_capabilities".into(),
            ok: false,
            skipped: false,
            detail: resp
                .error
                .unwrap_or_else(|| "capabilities check failed".into()),
        }),
        Err(err) => items.push(OpenskyDiagnosticItemDto {
            name: "desktop_capabilities".into(),
            ok: false,
            skipped: false,
            detail: err.to_string(),
        }),
    }

    match query_displays(host, principal).await {
        Ok(displays) => items.push(OpenskyDiagnosticItemDto {
            name: "displays".into(),
            ok: !displays.is_empty(),
            skipped: false,
            detail: format!("{} display(s) detected", displays.len()),
        }),
        Err(err) => items.push(OpenskyDiagnosticItemDto {
            name: "displays".into(),
            ok: false,
            skipped: false,
            detail: err.to_string(),
        }),
    }

    let (review_mode, _, _) = state.guard_policy_snapshot();
    items.push(OpenskyDiagnosticItemDto {
        name: "safety_policy".into(),
        ok: true,
        skipped: false,
        detail: format!(
            "review_mode={}, share_controls={}",
            review_mode.as_str(),
            state.share_controls()
        ),
    });

    let all_ok = items.iter().all(|i| i.ok || i.skipped);
    OpenskyDiagnosticsDto {
        platform,
        all_ok,
        items,
        checked_at_ms: now_ms(),
    }
}
