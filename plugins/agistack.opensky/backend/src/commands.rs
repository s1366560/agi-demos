//! Deterministic zero-model `LocalCommands` executor.
//! Every local command runs completely offline with ZERO LLM and ZERO
//! `agistack.agent-runtime` installed.

use std::sync::Arc;

use agistack_opensky_contracts::{
    DesktopActionDto, OpenskyBadgeDto, OpenskyCommandRequest, OpenskyCommandResponse,
    OpenskyStreamEvent, OpenskyWorkflowRunRequest,
};
use agistack_runtime::{DesktopInspectRequest, DesktopSurfaceRequest, PrincipalContext};
use serde_json::{json, Value};

mod diagnostics;
pub use diagnostics::run_diagnostics;

use crate::agent_turn::run_floating_bar_agent_turn;
use crate::browser::execute_browser_command;
use crate::guard::verify::{
    display_point_to_normalized, query_active_controls, query_displays, query_foreground_identity,
    DisplayGeometry,
};
use crate::guard::{execute_batch, BatchExecutionRequest};
use crate::learning;
use crate::plugin::OpenskyState;
use crate::policy::{
    escape_hidden_chars, layout_numbered_badges, parse_local_command, ControlRect, LearningCommand,
    LocalCommand, ScrollFollowUp, MAX_NUMBERED_BADGES,
};
use crate::workflows::{run_workflow, try_match_saved_workflow};

fn empty_action(action: &str) -> DesktopActionDto {
    DesktopActionDto {
        action: action.into(),
        effect: "none".into(),
        x: None,
        y: None,
        to_x: None,
        to_y: None,
        w: None,
        h: None,
        dx: None,
        dy: None,
        text: None,
        control_ref: None,
        duration_ms: None,
    }
}

fn local_ok(
    command_id: String,
    status: &str,
    message: impl Into<String>,
    actions: Vec<DesktopActionDto>,
) -> OpenskyCommandResponse {
    OpenskyCommandResponse {
        command_id,
        handled_locally: true,
        status: status.into(),
        message: message.into(),
        risk_cost: None,
        needs_hand: false,
        actions,
    }
}

/// Zero-shell allowlisted application/folder open command dispatched via Host inspect/invoke port.
pub async fn execute_open_target(
    state: &OpenskyState,
    principal: &PrincipalContext,
    target: &str,
) -> Result<String, String> {
    let clean_target = target.trim().to_ascii_lowercase();
    if clean_target.is_empty()
        || !clean_target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("invalid application target".into());
    }

    let host = state.host();
    let windows_resp = host
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::Windows {
                include_minimized: true,
            },
        )
        .await
        .ok();
    let matching_window_id = windows_resp
        .as_ref()
        .filter(|r| r.ok)
        .and_then(|r| r.data.get("windows").and_then(Value::as_array))
        .and_then(|wins| {
            wins.iter().find_map(|w| {
                let app = w
                    .get("app_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let title = w
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if app.contains(&clean_target) || title.contains(&clean_target) {
                    w.get("id").and_then(Value::as_str).map(str::to_owned)
                } else {
                    None
                }
            })
        });

    let invoke = host
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::DirectInvoke {
                control_id: format!("app:{clean_target}"),
                action: "open".into(),
                window_id: matching_window_id.or_else(|| state.locked_window_id()),
                value: Some(json!({ "target": clean_target })),
            },
        )
        .await
        .map_err(|e| e.to_string())?;
    if !invoke.ok {
        return Err(invoke
            .error
            .unwrap_or_else(|| format!("unable to open '{clean_target}'")));
    }
    learning::record_open_target(state, &principal.tenant_id, &clean_target);
    Ok(format!("Opened {clean_target}"))
}

/// Executes a command submitted to `POST /command`, preferring deterministic
/// offline `LocalCommands` and saved workflows before delegating to the Floating
/// Bar AI bridge (`agent.command.send_message`).
pub async fn execute_command(
    state: &Arc<OpenskyState>,
    principal: &PrincipalContext,
    req: OpenskyCommandRequest,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let host = state.host();
    if host.runtime_profile() != "desktop" {
        return Err((
            403,
            "Opensky commands require the desktop runtime profile".into(),
        ));
    }

    let command_id = format!("cmd-{}", uuid::Uuid::new_v4());
    let locale = req.locale.clone().unwrap_or_else(|| state.locale());
    let follow_up_active = state.is_scroll_followup_active();

    if let Some(local) = parse_local_command(&req.text, &locale, follow_up_active) {
        return execute_local_command(state, principal, command_id, local, &req).await;
    }

    if let Some((wf, vars)) = try_match_saved_workflow(state, principal, &req.text).await {
        let run = run_workflow(
            state,
            principal,
            &wf.id,
            OpenskyWorkflowRunRequest {
                variables: vars,
                display_id: req.display_id.clone(),
                window_only: req.window_only,
            },
        )
        .await
        .map_err(|e| (400, e.to_string()))?;
        return Ok(local_ok(
            command_id,
            &run.status,
            format!(
                "Workflow '{}' executed ({} steps)",
                wf.name, run.steps_executed
            ),
            Vec::new(),
        ));
    }

    run_floating_bar_agent_turn(state, principal, command_id, &req).await
}

async fn execute_local_command(
    state: &Arc<OpenskyState>,
    principal: &PrincipalContext,
    command_id: String,
    cmd: LocalCommand,
    req: &OpenskyCommandRequest,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let host = state.host();
    match cmd {
        LocalCommand::Stop => {
            state.emergency_stop(principal).await;
            Ok(local_ok(command_id, "stopped", "Stopped", Vec::new()))
        }
        LocalCommand::Open { target } => {
            let msg = execute_open_target(state, principal, &target)
                .await
                .map_err(|e| (400, e))?;
            Ok(local_ok(command_id, "completed", msg, Vec::new()))
        }
        LocalCommand::Scroll { dy } => {
            state.record_scroll(dy);
            let mut action = empty_action("scroll");
            action.dy = Some(dy);
            run_single_guard_action(state, principal, command_id, action, req, "Scrolled").await
        }
        LocalCommand::ScrollFollowUp { kind } => {
            let base_dy = state
                .last_scroll_dy()
                .ok_or_else(|| (400, "no active scroll follow-up within 15s window".into()))?;
            let dy = match kind {
                ScrollFollowUp::More | ScrollFollowUp::Again => base_dy,
                ScrollFollowUp::Further => (base_dy.saturating_mul(2)).clamp(-3_000, 3_000),
                ScrollFollowUp::Less => {
                    let half = base_dy / 2;
                    if half == 0 {
                        -base_dy.signum() * 100
                    } else {
                        -half
                    }
                }
            };
            state.record_scroll(base_dy);
            let mut action = empty_action("scroll");
            action.dy = Some(dy);
            run_single_guard_action(
                state,
                principal,
                command_id,
                action,
                req,
                "Scrolled (follow-up)",
            )
            .await
        }
        LocalCommand::Click => {
            run_single_guard_action(
                state,
                principal,
                command_id,
                empty_action("click"),
                req,
                "Clicked",
            )
            .await
        }
        LocalCommand::DoubleClick => {
            run_single_guard_action(
                state,
                principal,
                command_id,
                empty_action("double_click"),
                req,
                "Double-clicked",
            )
            .await
        }
        LocalCommand::RightClick => {
            run_single_guard_action(
                state,
                principal,
                command_id,
                empty_action("right_click"),
                req,
                "Right-clicked",
            )
            .await
        }
        LocalCommand::Type { text } => {
            let mut action = empty_action("type");
            action.text = Some(text);
            run_single_guard_action(state, principal, command_id, action, req, "Typed text").await
        }
        LocalCommand::Press { chord } => {
            let mut action = empty_action("press");
            action.text = Some(chord.clone());
            run_single_guard_action(
                state,
                principal,
                command_id,
                action,
                req,
                &format!("Pressed {chord}"),
            )
            .await
        }
        LocalCommand::Label { text, x, y } => {
            let displays = query_displays(host, principal).await.unwrap_or_default();
            let display = displays
                .iter()
                .find(|d| d.primary)
                .or_else(|| displays.first())
                .cloned()
                .unwrap_or_else(DisplayGeometry::default);
            let controls = query_active_controls(host, principal, state.locked_window_id())
                .await
                .unwrap_or_default();
            let needle = text.trim().to_ascii_lowercase();
            let (nx, ny) = controls
                .iter()
                .find(|c| c.name.to_ascii_lowercase().contains(&needle))
                .map(|c| {
                    display_point_to_normalized(
                        c.bounds.x + c.bounds.width / 2.0,
                        c.bounds.y + c.bounds.height / 2.0,
                        &display,
                    )
                })
                .unwrap_or((x, y));
            let mut action = empty_action("label");
            action.text = Some(text);
            action.x = Some(nx);
            action.y = Some(ny);
            run_single_guard_action(state, principal, command_id, action, req, "Labeled control")
                .await
        }
        LocalCommand::ShowNumbers => execute_show_numbers(state, principal, command_id).await,
        LocalCommand::ClickNumber { number } => {
            execute_click_number(state, principal, command_id, number, req).await
        }
        LocalCommand::HideNumbers => {
            state.clear_badges();
            let _ = host
                .desktop_surface_call(
                    principal,
                    DesktopSurfaceRequest::OverlayClear { mark_id: None },
                )
                .await;
            state.emit_sse_for_tenant(
                &principal.tenant_id,
                OpenskyStreamEvent::BadgesUpdated { badges: Vec::new() },
            );
            Ok(local_ok(
                command_id,
                "completed",
                "Hidden numbered badges",
                Vec::new(),
            ))
        }
        LocalCommand::Screenshot => {
            run_single_guard_action(
                state,
                principal,
                command_id,
                empty_action("screenshot"),
                req,
                "Captured screenshot",
            )
            .await
        }
        LocalCommand::CopyRegion { x, y, w, h } => {
            let mut action = empty_action("screenshot");
            action.x = Some(x);
            action.y = Some(y);
            action.w = Some(w);
            action.h = Some(h);
            run_single_guard_action(state, principal, command_id, action, req, "Captured region")
                .await
        }
        LocalCommand::Record { seconds } => {
            if host
                .check_principal_permission(principal, "agistack.opensky:use")
                .is_err()
            {
                return Err((
                    403,
                    "permission 'agistack.opensky:use' required to record desktop video".into(),
                ));
            }
            let dto = crate::recordings::start_managed_recording(
                state,
                principal,
                seconds,
                req.display_id.clone(),
                None,
            )
            .await?;
            let msg = if dto.status == "completed" {
                format!("Saved {}s recording ({})", dto.duration_seconds, dto.id)
            } else {
                format!("Recording {}s ({})", dto.duration_seconds, dto.id)
            };
            Ok(local_ok(command_id, &dto.status, msg, Vec::new()))
        }
        LocalCommand::UseThisWindow => {
            let fg = query_foreground_identity(host, principal)
                .await
                .map_err(|e| (500, e.to_string()))?;
            let resp = host
                .desktop_inspect_call(
                    principal,
                    DesktopInspectRequest::WindowLock {
                        window_id: Some(fg.window_id.clone()),
                        release: false,
                    },
                )
                .await
                .map_err(|e| (500, e.to_string()))?;
            if !resp.ok {
                return Err((
                    500,
                    resp.error.unwrap_or_else(|| "window lock failed".into()),
                ));
            }
            state.set_window_lock(Some(fg.window_id.clone()), Some(fg.title.clone()));
            state.broadcast_status_for_tenant(&principal.tenant_id);
            Ok(local_ok(
                command_id,
                "completed",
                format!("Locked to window \"{}\"", escape_hidden_chars(&fg.title)),
                Vec::new(),
            ))
        }
        LocalCommand::CheckMyComputer => {
            let diag = run_diagnostics(state, principal).await;
            let status_word = if diag.all_ok {
                "healthy"
            } else {
                "issues found"
            };
            Ok(local_ok(
                command_id,
                "completed",
                format!(
                    "Diagnostics on {}: {} ({} checks)",
                    diag.platform,
                    status_word,
                    diag.items.len()
                ),
                Vec::new(),
            ))
        }
        LocalCommand::OpenBar => {
            let resp = state
                .open_floating_bar(principal)
                .await
                .map_err(|e| (503, e.to_string()))?;
            if !resp.ok {
                return Err((
                    503,
                    resp.error
                        .unwrap_or_else(|| "unable to open floating bar".into()),
                ));
            }
            Ok(local_ok(
                command_id,
                "completed",
                "Opened Floating Bar",
                Vec::new(),
            ))
        }
        LocalCommand::CloseBar => {
            let resp = state
                .close_floating_bar(principal)
                .await
                .map_err(|e| (503, e.to_string()))?;
            if !resp.ok {
                return Err((
                    503,
                    resp.error
                        .unwrap_or_else(|| "unable to close floating bar".into()),
                ));
            }
            Ok(local_ok(
                command_id,
                "completed",
                "Closed Floating Bar",
                Vec::new(),
            ))
        }
        LocalCommand::ToggleBar => {
            let (opened, resp) = state
                .toggle_floating_bar(principal)
                .await
                .map_err(|e| (503, e.to_string()))?;
            if !resp.ok {
                return Err((
                    503,
                    resp.error
                        .unwrap_or_else(|| "unable to toggle floating bar".into()),
                ));
            }
            Ok(local_ok(
                command_id,
                "completed",
                if opened {
                    "Opened Floating Bar"
                } else {
                    "Closed Floating Bar"
                },
                Vec::new(),
            ))
        }
        LocalCommand::Learning(lcmd) => match lcmd {
            LearningCommand::Learn { name } => {
                if host
                    .check_principal_permission(principal, "agistack.opensky:manage")
                    .is_err()
                {
                    return Err((
                        403,
                        "permission 'agistack.opensky:manage' required to start workflow learning"
                            .into(),
                    ));
                }
                let dto = learning::start_lesson(state, &principal.tenant_id, &name)
                    .map_err(|e| (400, e))?;
                Ok(local_ok(
                    command_id,
                    "learning",
                    format!(
                        "Started learning workflow '{}'",
                        dto.name.unwrap_or_default()
                    ),
                    Vec::new(),
                ))
            }
            LearningCommand::Review => {
                let dto =
                    learning::review_lesson(state, &principal.tenant_id).map_err(|e| (400, e))?;
                Ok(local_ok(
                    command_id,
                    "completed",
                    format!("Reviewed {} recorded step(s)", dto.steps.len()),
                    Vec::new(),
                ))
            }
            LearningCommand::Cancel => {
                let _ = learning::cancel_lesson(state, &principal.tenant_id);
                Ok(local_ok(
                    command_id,
                    "completed",
                    "Cancelled workflow learning",
                    Vec::new(),
                ))
            }
            LearningCommand::Invalid => Err((400, "invalid learning command syntax".into())),
        },
        LocalCommand::Browser(bcmd) => {
            execute_browser_command(state, principal, command_id, bcmd).await
        }
    }
}

async fn execute_show_numbers(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let host = state.host();
    let locked = state.locked_window_id();
    let raw_controls = query_active_controls(host, principal, locked.clone())
        .await
        .map_err(|e| (500, e.to_string()))?;
    let views = state.issue_control_refs(raw_controls, locked);
    let rects: Vec<ControlRect> = views
        .iter()
        .map(|v| ControlRect {
            control_ref: v.control_ref.clone(),
            label: v.name.clone(),
            role: v.role.clone(),
            x: v.x,
            y: v.y,
            width: v.width,
            height: v.height,
        })
        .collect();
    let laid_out = layout_numbered_badges(&rects, MAX_NUMBERED_BADGES);
    let badges: Vec<OpenskyBadgeDto> = laid_out
        .into_iter()
        .map(|b| OpenskyBadgeDto {
            number: b.number,
            control_ref: b.control_ref,
            label: b.label,
            role: b.role,
            x: b.x,
            y: b.y,
            width: b.width,
            height: b.height,
            target_x: b.target_x,
            target_y: b.target_y,
        })
        .collect();
    state.set_badges(badges.clone());
    for badge in &badges {
        let _ = host
            .desktop_surface_call(
                principal,
                DesktopSurfaceRequest::OverlayMark {
                    mark_id: Some(format!("badge-{}", badge.number)),
                    x: badge.x,
                    y: badge.y,
                    width: Some(badge.width),
                    height: Some(badge.height),
                    label: Some(badge.number.to_string()),
                    duration_ms: Some(20_000),
                },
            )
            .await;
    }
    let count = badges.len();
    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::BadgesUpdated { badges },
    );
    Ok(local_ok(
        command_id,
        "completed",
        format!("Showing {count} numbered controls (20s TTL)"),
        Vec::new(),
    ))
}

async fn execute_click_number(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
    number: u32,
    req: &OpenskyCommandRequest,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let badge = state
        .lookup_badge(number)
        .ok_or_else(|| (404, format!("badge {number} not found or 20s TTL expired")))?;
    let mut action = empty_action("click_control");
    action.control_ref = Some(badge.control_ref.clone());
    let res = run_single_guard_action(
        state,
        principal,
        command_id,
        action,
        req,
        &format!("Clicked badge {number}"),
    )
    .await?;
    state.clear_badges();
    let _ = state
        .host()
        .desktop_surface_call(
            principal,
            DesktopSurfaceRequest::OverlayClear { mark_id: None },
        )
        .await;
    state.emit_sse_for_tenant(
        &principal.tenant_id,
        OpenskyStreamEvent::BadgesUpdated { badges: Vec::new() },
    );
    Ok(res)
}

pub(crate) async fn run_single_guard_action(
    state: &OpenskyState,
    principal: &PrincipalContext,
    command_id: String,
    action: DesktopActionDto,
    req: &OpenskyCommandRequest,
    ok_message: &str,
) -> Result<OpenskyCommandResponse, (u16, String)> {
    let actions = vec![action];
    let turn_key = format!("local:{}:{command_id}", principal.tenant_id);
    let result = execute_batch(
        state,
        principal,
        BatchExecutionRequest {
            command_id: command_id.clone(),
            session_id: req
                .session_id
                .clone()
                .unwrap_or_else(|| "opensky-local".into()),
            turn_key: turn_key.clone(),
            actions: actions.clone(),
            display_id: req.display_id.clone(),
            window_only: req.window_only,
        },
    )
    .await;
    state.clear_zoom_budget(&turn_key);
    let outcome = result.map_err(|e| (400, e.to_string()))?;

    Ok(OpenskyCommandResponse {
        command_id,
        handled_locally: true,
        status: "completed".into(),
        message: ok_message.into(),
        risk_cost: outcome.last_risk_cost,
        needs_hand: outcome.any_needs_hand,
        actions,
    })
}
