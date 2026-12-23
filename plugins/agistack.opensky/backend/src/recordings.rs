//! Shared managed desktop recording start/stop helpers invoked by both
//! offline `LocalCommand::Record` (`POST /command`) and `/recordings`.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agistack_opensky_contracts::OpenskyRecordingDto;
use agistack_runtime::{DesktopInspectRequest, PrincipalContext};
use serde_json::{json, Value};

use crate::plugin::{OpenskyState, RecordingStopClaim};

const AUTO_FINALIZE_FLUSH_MARGIN_MS: u64 = 250;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Starts a bounded `1..=15`s silent WebM recording through the Host desktop port,
/// records it into tenant-scoped [`OpenskyState`], schedules a bounded
/// auto-finalize task so timed recordings persist automatically without manual
/// stop, and broadcasts tenant SSE status updates.
pub(crate) async fn start_managed_recording(
    state: &Arc<OpenskyState>,
    principal: &PrincipalContext,
    requested_seconds: u8,
    display_id: Option<String>,
    window_id: Option<String>,
) -> Result<OpenskyRecordingDto, (u16, String)> {
    let max_s = state.max_recording_seconds().clamp(1, 15);
    let secs = requested_seconds.clamp(1, max_s);
    let rec_id = format!("rec-{}", uuid::Uuid::new_v4().simple());
    let resolved_display = display_id.or_else(|| state.selected_display_id());
    let resolved_window = window_id.or_else(|| state.locked_window_id());

    let resp = state
        .host()
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::RecordStart {
                recording_id: Some(rec_id.clone()),
                display_id: resolved_display.clone(),
                window_id: resolved_window.clone(),
                fps: Some(15),
                max_duration_ms: Some(u64::from(secs) * 1000),
            },
        )
        .await
        .map_err(|e| (503, e.to_string()))?;

    if !resp.ok {
        return Err((
            503,
            resp.error
                .unwrap_or_else(|| "recording backend unavailable".into()),
        ));
    }

    let returned_id = resp
        .data
        .get("recording_id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&rec_id)
        .to_string();
    let output_path = resp
        .data
        .get("output_path")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let completed = resp.data.get("status").and_then(Value::as_str) == Some("completed")
        || output_path.is_some();
    let started_at_ms = resp
        .data
        .get("started_at_ms")
        .and_then(Value::as_u64)
        .unwrap_or_else(now_ms);
    let duration_seconds = resp
        .data
        .get("duration_seconds")
        .and_then(Value::as_u64)
        .map(|s| s.clamp(1, 15) as u8)
        .unwrap_or(secs);

    let dto = OpenskyRecordingDto {
        id: returned_id,
        status: if completed {
            "completed".into()
        } else {
            "recording".into()
        },
        duration_seconds,
        display_id: resolved_display,
        window_id: resolved_window,
        output_path,
        started_at_ms,
        completed_at_ms: if completed { Some(now_ms()) } else { None },
    };

    state.push_recording(&principal.tenant_id, dto.clone());
    if !completed {
        let weak_state = Arc::downgrade(state);
        let principal_owned = principal.clone();
        let rec_id_for_timer = dto.id.clone();
        let wait_duration = Duration::from_secs(u64::from(dto.duration_seconds))
            + Duration::from_millis(AUTO_FINALIZE_FLUSH_MARGIN_MS);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(wait_duration).await;
            let Some(strong_state) = weak_state.upgrade() else {
                return;
            };
            if !strong_state.host().is_current() {
                return;
            }
            let _ = stop_managed_recording_inner(
                &strong_state,
                &principal_owned,
                Some(rec_id_for_timer),
                true,
            )
            .await;
        })
        .abort_handle();
        state.set_recording_timer(&principal.tenant_id, &dto.id, handle);
    }
    state.broadcast_status_for_tenant(&principal.tenant_id);
    Ok(dto)
}

/// Stops an active desktop recording owned by `principal.tenant_id`, persists
/// the saved managed WebM path into [`OpenskyState`], and broadcasts updated
/// tenant status over SSE. Always clears active state on backend failure so
/// `recording_active` never wedges.
pub(crate) async fn stop_managed_recording(
    state: &OpenskyState,
    principal: &PrincipalContext,
    recording_id: Option<String>,
) -> Result<(String, Option<String>, Value), (u16, String)> {
    stop_managed_recording_inner(state, principal, recording_id, false).await
}

async fn stop_managed_recording_inner(
    state: &OpenskyState,
    principal: &PrincipalContext,
    recording_id: Option<String>,
    from_auto_timer: bool,
) -> Result<(String, Option<String>, Value), (u16, String)> {
    let tenant_id = principal.tenant_id.as_str();
    let Some(rec_id) = recording_id.or_else(|| state.active_recording_id(tenant_id)) else {
        return Err((404, "no active recording".into()));
    };

    match state.claim_recording_stop(tenant_id, &rec_id, from_auto_timer) {
        RecordingStopClaim::Claimed => {}
        RecordingStopClaim::AlreadyCompleted(existing) => {
            return Ok((
                existing.id.clone(),
                existing.output_path.clone(),
                json!({
                    "recording_id": existing.id,
                    "status": existing.status,
                    "output_path": existing.output_path,
                }),
            ));
        }
        RecordingStopClaim::AlreadyStopping => {
            return Err((409, "recording stop already in progress".into()));
        }
        RecordingStopClaim::NotFound => {
            return Err((404, "recording not found for tenant".into()));
        }
    }

    let call_result = state
        .host()
        .desktop_inspect_call(
            principal,
            DesktopInspectRequest::RecordStop {
                recording_id: rec_id.clone(),
            },
        )
        .await;

    let resp = match call_result {
        Ok(resp) if resp.ok => resp,
        Ok(resp) => {
            state.complete_recording(
                tenant_id,
                &rec_id,
                now_ms(),
                None,
                Some("failed"),
                !from_auto_timer,
            );
            state.broadcast_status_for_tenant(tenant_id);
            return Err((
                503,
                resp.error.unwrap_or_else(|| "recording stop failed".into()),
            ));
        }
        Err(err) => {
            state.complete_recording(
                tenant_id,
                &rec_id,
                now_ms(),
                None,
                Some("failed"),
                !from_auto_timer,
            );
            state.broadcast_status_for_tenant(tenant_id);
            return Err((503, err.to_string()));
        }
    };

    let output_path = resp
        .data
        .get("output_path")
        .and_then(Value::as_str)
        .map(str::to_owned);
    state.complete_recording(
        tenant_id,
        &rec_id,
        now_ms(),
        output_path.clone(),
        Some("completed"),
        !from_auto_timer,
    );
    state.broadcast_status_for_tenant(tenant_id);
    Ok((rec_id, output_path, resp.data))
}
