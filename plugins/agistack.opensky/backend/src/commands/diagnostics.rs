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

fn normalize_permission_value(val: Option<&Value>) -> Option<String> {
    match val {
        Some(Value::Bool(true)) => Some("granted".into()),
        Some(Value::Bool(false)) => Some("denied".into()),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.eq_ignore_ascii_case("not_determined") {
                Some("not-determined".into())
            } else {
                Some(trimmed.to_ascii_lowercase())
            }
        }
        _ => None,
    }
}

fn resolve_permission_status(
    bridge_perms: Option<&Value>,
    driver_perms: Option<&Value>,
    key: &str,
) -> String {
    normalize_permission_value(bridge_perms.and_then(|obj| obj.get(key)))
        .or_else(|| normalize_permission_value(driver_perms.and_then(|obj| obj.get(key))))
        .unwrap_or_else(|| "unknown".into())
}

fn is_permission_granted(status: &str) -> bool {
    status.eq_ignore_ascii_case("granted")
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

    let raw_diag = host
        .desktop_inspect_call(principal, DesktopInspectRequest::Diagnostics)
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.data);
    let bridge_perms = raw_diag
        .as_ref()
        .and_then(|d| d.get("bridge_permissions"))
        .filter(|v| v.is_object());
    let driver_perms = raw_diag
        .as_ref()
        .and_then(|d| d.get("driver"))
        .and_then(|d| d.get("permissions"))
        .filter(|v| v.is_object());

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
            let bridge_connected = resp
                .data
                .get("surface_bridge_connected")
                .and_then(Value::as_bool)
                .unwrap_or(false);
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
                name: "surface_bridge".into(),
                ok: bridge_connected,
                skipped: false,
                detail: if bridge_connected {
                    "Desktop surface bridge connected".into()
                } else {
                    "Desktop surface bridge disconnected; OS permissions and physical consent UI unverified".into()
                },
            });

            let input_ready = input_ok && bridge_connected;
            items.push(OpenskyDiagnosticItemDto {
                name: "desktop_input".into(),
                ok: input_ready,
                skipped: false,
                detail: if input_ready {
                    "Input driver available".into()
                } else if input_ok {
                    "Input helper binary present, but surface bridge is disconnected; OS permissions and consent UI unverified".into()
                } else {
                    "Input driver unavailable".into()
                },
            });

            let ax_status = resolve_permission_status(bridge_perms, driver_perms, "accessibility");
            let ax_ready = ax_ok && bridge_connected && is_permission_granted(&ax_status);
            items.push(OpenskyDiagnosticItemDto {
                name: "accessibility".into(),
                ok: ax_ready,
                skipped: false,
                detail: if ax_ready {
                    "Accessibility control inspection ready".into()
                } else if !bridge_connected {
                    format!(
                        "Accessibility permission unverified (surface bridge disconnected; status={ax_status})"
                    )
                } else if !is_permission_granted(&ax_status) {
                    format!("Accessibility permission is not granted (status={ax_status})")
                } else {
                    "Accessibility permission or backend unavailable".into()
                },
            });

            let screen_status = resolve_permission_status(bridge_perms, driver_perms, "screen");
            let screen_ready = (cap_ok || bridge_connected)
                && bridge_connected
                && is_permission_granted(&screen_status);
            items.push(OpenskyDiagnosticItemDto {
                name: "screen_capture".into(),
                ok: screen_ready,
                skipped: false,
                detail: if screen_ready {
                    "Screen capture available".into()
                } else if !bridge_connected && cap_ok {
                    format!(
                        "Screen capture helper binary present, but surface bridge is disconnected and OS permission is {screen_status}"
                    )
                } else if !bridge_connected {
                    format!(
                        "Screen capture permission unverified (surface bridge disconnected; status={screen_status})"
                    )
                } else {
                    format!("Screen capture permission is not granted (status={screen_status})")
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
