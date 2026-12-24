//! Single-step desktop action dispatch behind the Opensky Guard.

use std::time::Duration;

use agistack_core::agent::types::MediaAttachment;
use agistack_opensky_contracts::DesktopActionDto;
use agistack_runtime::{
    DesktopInputRequest, DesktopInspectRequest, DesktopMouseButton, DesktopSurfaceRequest,
    PrincipalContext,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::plugin::OpenskyState;
use crate::policy::escape_hidden_chars;

use super::verify::{
    check_scroll_optical_flow, normalized_to_display_point, query_active_controls,
    query_capture_frame, CapturedFrameDto, ControlRefEntry, DisplayGeometry, SanitizedControlView,
};
use super::{GuardError, MAX_ZOOM_CROPS_PER_TURN};

pub(super) struct DispatchTarget<'a> {
    pub session_id: &'a str,
    pub turn_key: &'a str,
    pub display: &'a DisplayGeometry,
    pub effective_display_id: Option<&'a str>,
    pub locked_window_id: Option<&'a str>,
    pub screen_x: f64,
    pub screen_y: f64,
    pub show_overlay_marks: bool,
    pub consumed_ref: Option<&'a ControlRefEntry>,
    pub start_cancel_epoch: u64,
}

fn map_chord_to_input(chord: &str, platform: &str) -> DesktopInputRequest {
    let parts: Vec<&str> = chord.split('+').collect();
    let is_macos =
        platform.eq_ignore_ascii_case("macos") || platform.eq_ignore_ascii_case("darwin");
    let map_token = |t: &str| -> String {
        match t {
            "primary" => if is_macos { "Command" } else { "Control" }.to_string(),
            "ctrl" => "Control".to_string(),
            "alt" => if is_macos { "Option" } else { "Alt" }.to_string(),
            "shift" => "Shift".to_string(),
            "meta" => "Meta".to_string(),
            other => other.to_string(),
        }
    };
    if let Some((&key, mods)) = parts.split_last() {
        DesktopInputRequest::KeyPress {
            key: map_token(key),
            modifiers: mods.iter().map(|m| map_token(m)).collect(),
        }
    } else {
        DesktopInputRequest::KeyPress {
            key: chord.to_string(),
            modifiers: Vec::new(),
        }
    }
}

const MAX_CAPTURED_FRAME_BYTES: usize = 8 * 1024 * 1024;

fn save_media_frame(
    state: &OpenskyState,
    session_id: &str,
    frame: &CapturedFrameDto,
) -> Result<Option<MediaAttachment>, GuardError> {
    let mime = frame.mime_type.trim().to_ascii_lowercase();
    if !matches!(mime.as_str(), "image/png" | "image/jpeg") {
        return Err(GuardError::Execution(format!(
            "unsupported capture mime_type '{}': only image/png and image/jpeg are allowed",
            escape_hidden_chars(&frame.mime_type)
        )));
    }
    let trimmed = frame.data_base64.trim();
    if trimmed.len() > (MAX_CAPTURED_FRAME_BYTES / 3 + 2) * 4 {
        return Err(GuardError::Execution(
            "capture payload exceeds 8 MiB maximum size".into(),
        ));
    }
    let bytes = BASE64_STANDARD
        .decode(trimmed)
        .map_err(|e| GuardError::Execution(format!("invalid capture base64: {e}")))?;
    if bytes.is_empty() || bytes.len() > MAX_CAPTURED_FRAME_BYTES {
        return Err(GuardError::Execution(
            "capture payload must be 1 byte..=8 MiB".into(),
        ));
    }
    let guessed = image::guess_format(&bytes)
        .map_err(|e| GuardError::Execution(format!("invalid captured image payload: {e}")))?;
    let format_matches = matches!(
        (mime.as_str(), guessed),
        ("image/png", image::ImageFormat::Png) | ("image/jpeg", image::ImageFormat::Jpeg)
    );
    if !format_matches {
        return Err(GuardError::Execution(format!(
            "capture payload bytes do not match declared mime_type '{mime}'"
        )));
    }
    let Some(store) = state.image_store() else {
        return Ok(None);
    };
    let id = store(session_id, &mime, &bytes)
        .map_err(|e| GuardError::Execution(format!("failed to persist screenshot: {e}")))?;
    Ok(Some(MediaAttachment {
        artifact_path: id,
        mime_type: mime,
    }))
}

pub(super) async fn dispatch_single_action(
    state: &OpenskyState,
    principal: &PrincipalContext,
    step: &DesktopActionDto,
    target: &DispatchTarget<'_>,
    media: &mut Vec<MediaAttachment>,
    exposed_controls: &mut Option<Vec<SanitizedControlView>>,
) -> Result<Value, GuardError> {
    let host = state.host();
    match step.action.as_str() {
        "click" | "double_click" | "right_click" | "middle_click" => {
            if target.show_overlay_marks {
                let _ = host
                    .desktop_surface_call(
                        principal,
                        DesktopSurfaceRequest::OverlayMark {
                            mark_id: None,
                            x: target.screen_x,
                            y: target.screen_y,
                            width: Some(16.0),
                            height: Some(16.0),
                            label: None,
                            duration_ms: Some(450),
                        },
                    )
                    .await;
            }
            let (button, clicks) = match step.action.as_str() {
                "double_click" => (DesktopMouseButton::Left, 2),
                "right_click" => (DesktopMouseButton::Right, 1),
                "middle_click" => (DesktopMouseButton::Middle, 1),
                _ => (DesktopMouseButton::Left, 1),
            };
            let resp = host
                .desktop_input_call(
                    principal,
                    DesktopInputRequest::Click {
                        x: target.screen_x,
                        y: target.screen_y,
                        button,
                        clicks,
                        modifiers: Vec::new(),
                        takeover_threshold_px: Some(state.takeover_threshold_px()),
                    },
                )
                .await
                .map_err(|e| GuardError::Execution(e.to_string()))?;
            if !resp.ok {
                return Err(GuardError::Execution(
                    resp.error.unwrap_or_else(|| "click failed".into()),
                ));
            }
            Ok(resp.data)
        }
        "click_control" => dispatch_click_control(state, principal, target).await,
        "move" => {
            let resp = host
                .desktop_input_call(
                    principal,
                    DesktopInputRequest::Move {
                        x: target.screen_x,
                        y: target.screen_y,
                    },
                )
                .await
                .map_err(|e| GuardError::Execution(e.to_string()))?;
            if !resp.ok {
                return Err(GuardError::Execution(
                    resp.error.unwrap_or_else(|| "move failed".into()),
                ));
            }
            Ok(resp.data)
        }
        "drag" => {
            let (to_x, to_y) = normalized_to_display_point(
                step.to_x.unwrap_or(500.0),
                step.to_y.unwrap_or(500.0),
                target.display,
            );
            let resp = host
                .desktop_input_call(
                    principal,
                    DesktopInputRequest::Drag {
                        from_x: target.screen_x,
                        from_y: target.screen_y,
                        to_x,
                        to_y,
                        button: DesktopMouseButton::Left,
                        duration_ms: step.duration_ms,
                    },
                )
                .await
                .map_err(|e| GuardError::Execution(e.to_string()))?;
            if !resp.ok {
                return Err(GuardError::Execution(
                    resp.error.unwrap_or_else(|| "drag failed".into()),
                ));
            }
            Ok(resp.data)
        }
        "scroll" => dispatch_scroll(state, principal, step, target).await,
        "type" => {
            let text = step.text.clone().unwrap_or_default();
            let resp = host
                .desktop_input_call(principal, DesktopInputRequest::TypeText { text })
                .await
                .map_err(|e| GuardError::Execution(e.to_string()))?;
            if !resp.ok {
                return Err(GuardError::Execution(
                    resp.error.unwrap_or_else(|| "type failed".into()),
                ));
            }
            Ok(resp.data)
        }
        "press" => {
            let chord = step.text.as_deref().unwrap_or("");
            let input_req = map_chord_to_input(chord, std::env::consts::OS);
            let resp = host
                .desktop_input_call(principal, input_req)
                .await
                .map_err(|e| GuardError::Execution(e.to_string()))?;
            if !resp.ok {
                return Err(GuardError::Execution(
                    resp.error.unwrap_or_else(|| "key press failed".into()),
                ));
            }
            Ok(resp.data)
        }
        "key_down" | "key_up" => Err(GuardError::Invalid(format!(
            "action '{}' requires sustained held-key semantics, which are not supported; use 'press' with a modifier chord instead",
            step.action
        ))),
        "wait" => {
            let total_ms = step.duration_ms.unwrap_or(400).min(15_000);
            let mut waited = 0u64;
            while waited < total_ms {
                if state.cancel_epoch() != target.start_cancel_epoch {
                    return Err(GuardError::Aborted(
                        "aborted_by_stop: wait interrupted by emergency stop".into(),
                    ));
                }
                let slice = (total_ms - waited).min(50);
                tokio::time::sleep(Duration::from_millis(slice)).await;
                waited += slice;
            }
            Ok(json!({ "waited_ms": total_ms }))
        }
        "screenshot" => {
            dispatch_screenshot(state, principal, step, target, media, exposed_controls).await
        }
        "zoom" => dispatch_zoom(state, principal, step, target, media).await,
        "label" => {
            let label_text = step.text.clone().unwrap_or_default();
            let _ = host
                .desktop_surface_call(
                    principal,
                    DesktopSurfaceRequest::OverlayMark {
                        mark_id: None,
                        x: target.screen_x,
                        y: target.screen_y,
                        width: None,
                        height: None,
                        label: Some(escape_hidden_chars(&label_text)),
                        duration_ms: Some(3_000),
                    },
                )
                .await;
            Ok(json!({ "labeled": true, "x": target.screen_x, "y": target.screen_y }))
        }
        other => Err(GuardError::Invalid(format!("unsupported action '{other}'"))),
    }
}

async fn dispatch_click_control(
    state: &OpenskyState,
    principal: &PrincipalContext,
    target: &DispatchTarget<'_>,
) -> Result<Value, GuardError> {
    let host = state.host();
    let entry = target
        .consumed_ref
        .ok_or_else(|| GuardError::Invalid("missing consumed control_ref".into()))?;
    let can_direct = entry.actions.iter().any(|a| {
        matches!(
            a.to_ascii_lowercase().as_str(),
            "press" | "axpress" | "click" | "invoke"
        )
    });
    if can_direct {
        let resp = host
            .desktop_inspect_call(
                principal,
                DesktopInspectRequest::DirectInvoke {
                    control_id: entry.control_id.clone(),
                    action: "press".into(),
                    window_id: entry
                        .window_id
                        .clone()
                        .or_else(|| target.locked_window_id.map(str::to_owned)),
                    value: None,
                },
            )
            .await
            .map_err(|e| GuardError::Execution(e.to_string()))?;
        if !resp.ok {
            return Err(GuardError::Execution(
                resp.error.unwrap_or_else(|| "direct invoke failed".into()),
            ));
        }
        Ok(resp.data)
    } else {
        let resp = host
            .desktop_input_call(
                principal,
                DesktopInputRequest::Click {
                    x: target.screen_x,
                    y: target.screen_y,
                    button: DesktopMouseButton::Left,
                    clicks: 1,
                    modifiers: Vec::new(),
                    takeover_threshold_px: Some(state.takeover_threshold_px()),
                },
            )
            .await
            .map_err(|e| GuardError::Execution(e.to_string()))?;
        if !resp.ok {
            return Err(GuardError::Execution(
                resp.error.unwrap_or_else(|| "click_control failed".into()),
            ));
        }
        Ok(resp.data)
    }
}

async fn dispatch_scroll(
    state: &OpenskyState,
    principal: &PrincipalContext,
    step: &DesktopActionDto,
    target: &DispatchTarget<'_>,
) -> Result<Value, GuardError> {
    let host = state.host();
    let dx = step.dx.unwrap_or(0);
    let dy = step.dy.unwrap_or(0);
    let before = query_capture_frame(
        host,
        principal,
        target.effective_display_id.map(str::to_owned),
        target.locked_window_id.map(str::to_owned),
    )
    .await
    .ok();
    let resp = host
        .desktop_input_call(
            principal,
            DesktopInputRequest::Scroll {
                x: target.screen_x,
                y: target.screen_y,
                delta_x: f64::from(dx),
                delta_y: f64::from(dy),
                takeover_threshold_px: Some(state.takeover_threshold_px()),
            },
        )
        .await
        .map_err(|e| GuardError::Execution(e.to_string()))?;
    if !resp.ok {
        return Err(GuardError::Execution(
            resp.error.unwrap_or_else(|| "scroll failed".into()),
        ));
    }
    let after = query_capture_frame(
        host,
        principal,
        target.effective_display_id.map(str::to_owned),
        target.locked_window_id.map(str::to_owned),
    )
    .await
    .ok();
    let scroll_check = match (before.as_ref(), after.as_ref()) {
        (Some(b), Some(a)) => Some(check_scroll_optical_flow(b, a, dy)),
        _ => None,
    };
    Ok(json!({ "input": resp.data, "scroll_check": scroll_check }))
}

async fn capture_normalized_crop(
    state: &OpenskyState,
    principal: &PrincipalContext,
    target: &DispatchTarget<'_>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
) -> Result<CapturedFrameDto, GuardError> {
    let host = state.host();
    let base = query_capture_frame(
        host,
        principal,
        target.effective_display_id.map(str::to_owned),
        target.locked_window_id.map(str::to_owned),
    )
    .await
    .map_err(|e| GuardError::Execution(e.to_string()))?;
    let px = (x / 1000.0) * f64::from(base.width);
    let py = (y / 1000.0) * f64::from(base.height);
    let pw = ((w / 1000.0) * f64::from(base.width)).max(1.0);
    let ph = ((h / 1000.0) * f64::from(base.height)).max(1.0);
    let crop = host
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::CaptureCrop {
                x: px,
                y: py,
                width: pw,
                height: ph,
                display_id: target.effective_display_id.map(str::to_owned),
                window_id: target.locked_window_id.map(str::to_owned),
                format: Some("png".into()),
            },
        )
        .await
        .map_err(|e| GuardError::Execution(e.to_string()))?;
    if !crop.ok {
        return Err(GuardError::Execution(
            crop.error.unwrap_or_else(|| "capture crop failed".into()),
        ));
    }
    serde_json::from_value(crop.data)
        .map_err(|e| GuardError::Execution(format!("invalid crop frame: {e}")))
}

async fn dispatch_screenshot(
    state: &OpenskyState,
    principal: &PrincipalContext,
    step: &DesktopActionDto,
    target: &DispatchTarget<'_>,
    media: &mut Vec<MediaAttachment>,
    exposed_controls: &mut Option<Vec<SanitizedControlView>>,
) -> Result<Value, GuardError> {
    let host = state.host();
    let frame = if let (Some(x), Some(y), Some(w), Some(h)) = (step.x, step.y, step.w, step.h) {
        capture_normalized_crop(state, principal, target, x, y, w, h).await?
    } else {
        query_capture_frame(
            host,
            principal,
            target.effective_display_id.map(str::to_owned),
            target.locked_window_id.map(str::to_owned),
        )
        .await
        .map_err(|e| GuardError::Execution(e.to_string()))?
    };

    let attachment = save_media_frame(state, target.session_id, &frame)?;
    let artifact_path = attachment.as_ref().map(|a| a.artifact_path.clone());
    if let Some(att) = attachment {
        media.push(att);
    }

    let raw_controls =
        query_active_controls(host, principal, target.locked_window_id.map(str::to_owned))
            .await
            .unwrap_or_default();
    let issued = state.issue_control_refs(
        raw_controls,
        frame
            .window_id
            .clone()
            .or_else(|| target.locked_window_id.map(str::to_owned)),
    );
    if state.share_controls() {
        *exposed_controls = Some(issued);
    }
    Ok(json!({
        "width": frame.width,
        "height": frame.height,
        "mime_type": frame.mime_type,
        "artifact_path": artifact_path,
    }))
}

async fn dispatch_zoom(
    state: &OpenskyState,
    principal: &PrincipalContext,
    step: &DesktopActionDto,
    target: &DispatchTarget<'_>,
    media: &mut Vec<MediaAttachment>,
) -> Result<Value, GuardError> {
    state
        .consume_zoom_crop(target.turn_key, MAX_ZOOM_CROPS_PER_TURN)
        .map_err(GuardError::ZoomBudgetExceeded)?;
    let frame = capture_normalized_crop(
        state,
        principal,
        target,
        step.x.unwrap_or(0.0),
        step.y.unwrap_or(0.0),
        step.w.unwrap_or(200.0),
        step.h.unwrap_or(200.0),
    )
    .await?;
    let attachment = save_media_frame(state, target.session_id, &frame)?;
    let artifact_path = attachment.as_ref().map(|a| a.artifact_path.clone());
    if let Some(att) = attachment {
        media.push(att);
    }
    Ok(json!({
        "width": frame.width,
        "height": frame.height,
        "mime_type": frame.mime_type,
        "artifact_path": artifact_path,
    }))
}
