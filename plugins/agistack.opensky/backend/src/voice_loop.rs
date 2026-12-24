//! Background live multimodal voice session loop for `agistack.opensky` (`in-host` only).
//!
//! Streams Host-gated PCM16 mic frames and SHA-256 deduplicated ~1Hz screen frames
//! into a bound `RealtimeSession`, publishes throttled RMS waveform levels and
//! transcript deltas over tenant-scoped SSE, supports barge-in interrupts and
//! bounded `GoAway` resumption, and executes model `desktop` tool calls in a
//! non-blocking child task strictly through `crate::guard::execute_batch`.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agistack_llm::realtime::{
    RealtimeClientFrame, RealtimeModelBroker, RealtimeServerEvent, RealtimeSession,
    RealtimeSessionConfig,
};
use agistack_opensky_contracts::{DesktopActionDto, OpenskyStreamEvent, TOOL_DESKTOP};
use agistack_runtime::{
    DesktopAudioRequest, DesktopAudioStream, DesktopInspectRequest, PrincipalContext,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use tokio::time::MissedTickBehavior;

use crate::guard::verify::CapturedFrameDto;
use crate::guard::{execute_batch, BatchExecutionRequest};
use crate::plugin::OpenskyState;

const FRAME_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const RMS_EMIT_MIN_INTERVAL: Duration = Duration::from_millis(80);
const MAX_GO_AWAY_RECONNECTS: u8 = 2;
const MAX_PLAYBACK_PCM_BYTES: usize = 128 * 1024;

#[derive(Debug)]
pub(crate) enum VoiceLoopCommand {
    Interrupt,
    Stop,
}

pub(crate) struct VoiceLoopContext {
    pub(crate) session_id: String,
    pub(crate) state: Arc<OpenskyState>,
    pub(crate) principal: PrincipalContext,
    pub(crate) broker: Arc<dyn RealtimeModelBroker>,
    pub(crate) base_config: RealtimeSessionConfig,
    pub(crate) locale: String,
    pub(crate) display_id: Option<String>,
    pub(crate) window_only: Option<bool>,
    pub(crate) start_cancel_epoch: u64,
    pub(crate) start_rebind_epoch: u64,
    pub(crate) done_tx: watch::Sender<bool>,
    pub(crate) escape_guard: crate::plugin::ActiveEscapeGuard,
}

impl VoiceLoopContext {
    fn is_valid(&self) -> bool {
        self.state.host().is_current()
            && self.state.cancel_epoch() == self.start_cancel_epoch
            && self.state.voice().rebind_epoch() == self.start_rebind_epoch
    }
}

struct InFlightVoiceTool {
    call_id: String,
    name: String,
    abort_handle: AbortHandle,
    rx: oneshot::Receiver<Value>,
}

impl Drop for InFlightVoiceTool {
    fn drop(&mut self) {
        self.abort_handle.abort();
    }
}

pub(crate) async fn run_voice_loop(
    start_gate_rx: oneshot::Receiver<()>,
    ctx: VoiceLoopContext,
    mut session: Box<dyn RealtimeSession>,
    mut audio_stream: Box<dyn DesktopAudioStream>,
    mut cmd_rx: mpsc::Receiver<VoiceLoopCommand>,
) {
    // Wait until LiveVoiceController has inserted ActiveVoiceSession into `self.active`
    // before running or tearing down, preventing early-exit dead-task sticky state.
    if start_gate_rx.await.is_err() {
        let _ = audio_stream.close().await;
        let _ = session.close().await;
        ctx.escape_guard.release().await;
        let _ = ctx.done_tx.send(true);
        return;
    }

    let mut frame_ticker = tokio::time::interval(FRAME_SAMPLE_INTERVAL);
    frame_ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let mut last_frame_sha256: Option<[u8; 32]> = None;
    let mut last_rms_emit: Option<Instant> = None;
    let mut resumption_handle: Option<String> = None;
    let mut go_away_reconnects: u8 = 0;
    let mut in_flight_tool: Option<InFlightVoiceTool> = None;

    loop {
        if !ctx.is_valid() {
            break;
        }

        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => {
                match cmd {
                    Some(VoiceLoopCommand::Stop) | None => break,
                    Some(VoiceLoopCommand::Interrupt) => {
                        let _ = session.send(RealtimeClientFrame::Interrupt).await;
                        let _ = ctx.state.host().desktop_audio_call(
                            &ctx.principal,
                            DesktopAudioRequest::StopPlayback,
                        ).await;
                        if in_flight_tool.is_none() {
                            ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                            ctx.state.set_activity(true, "listening");
                            ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);
                        }
                    }
                }
            }
            tool_res = async {
                match in_flight_tool.as_mut() {
                    Some(tool) => (&mut tool.rx).await,
                    None => std::future::pending().await,
                }
            }, if in_flight_tool.is_some() => {
                let finished = in_flight_tool.take().expect("in_flight_tool checked as Some");
                if !ctx.is_valid() {
                    break;
                }
                let output = match tool_res {
                    Ok(val) => val,
                    Err(_) => json!({
                        "ok": false,
                        "error": "desktop action execution cancelled",
                    }),
                };
                if let Err(err) = session
                    .send(RealtimeClientFrame::ToolResponse {
                        call_id: finished.call_id.clone(),
                        name: finished.name.clone(),
                        output,
                    })
                    .await
                {
                    emit_voice_error(&ctx, "VOICE_TOOL_RESPONSE_FAILED", &err.to_string());
                    break;
                }
                ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                ctx.state.set_activity(true, "listening");
                ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);
            }
            maybe_audio = audio_stream.next_frame() => {
                let Some(frame) = maybe_audio else {
                    break;
                };
                if !ctx.is_valid() {
                    break;
                }
                let rms = if frame.rms > 0.0 && frame.rms.is_finite() {
                    frame.rms.clamp(0.0, 1.0)
                } else {
                    compute_pcm16_rms(&frame.pcm_le)
                };
                ctx.state.voice().update_session_rms(&ctx.session_id, rms);

                if let Err(err) = session
                    .send(RealtimeClientFrame::AudioPcm16 {
                        sample_rate_hz: frame.sample_rate_hz,
                        pcm_le: frame.pcm_le,
                    })
                    .await
                {
                    emit_voice_error(&ctx, "VOICE_AUDIO_SEND_FAILED", &err.to_string());
                    break;
                }

                let should_emit = last_rms_emit
                    .is_none_or(|prev| prev.elapsed() >= RMS_EMIT_MIN_INTERVAL);
                if should_emit {
                    last_rms_emit = Some(Instant::now());
                    ctx.state.emit_sse_for_tenant(
                        &ctx.principal.tenant_id,
                        OpenskyStreamEvent::VoiceLevel {
                            rms,
                            active: true,
                            muted: false,
                            timestamp_ms: now_ms(),
                        },
                    );
                }
            }
            _ = frame_ticker.tick() => {
                if !ctx.is_valid() {
                    break;
                }
                if let Some((mime_type, bytes, hash)) = sample_screen_frame(&ctx).await {
                    if last_frame_sha256 == Some(hash) {
                        continue;
                    }
                    last_frame_sha256 = Some(hash);
                    if let Err(err) = session
                        .send(RealtimeClientFrame::ImageFrame { mime_type, bytes })
                        .await
                    {
                        emit_voice_error(&ctx, "VOICE_FRAME_SEND_FAILED", &err.to_string());
                        break;
                    }
                }
            }
            maybe_event = session.next_event() => {
                match maybe_event {
                    Some(Ok(RealtimeServerEvent::Ready { resumption_handle: next_handle })) => {
                        if next_handle.is_some() {
                            resumption_handle = next_handle;
                        }
                        if in_flight_tool.is_none() {
                            ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                            ctx.state.set_activity(true, "listening");
                            ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);
                        }
                    }
                    Some(Ok(RealtimeServerEvent::TranscriptDelta { text, is_final })) => {
                        ctx.state.emit_sse_for_tenant(
                            &ctx.principal.tenant_id,
                            OpenskyStreamEvent::Transcript {
                                text,
                                is_final,
                                locale: ctx.locale.clone(),
                            },
                        );
                    }
                    Some(Ok(RealtimeServerEvent::AudioOut { sample_rate_hz, pcm_le })) => {
                        if in_flight_tool.is_none() {
                            ctx.state.voice().update_session_state(&ctx.session_id, "speaking");
                        }
                        let even_len = pcm_le.len() & !1;
                        if even_len > 0 {
                            for chunk in pcm_le[..even_len].chunks(MAX_PLAYBACK_PCM_BYTES) {
                                if !ctx.is_valid() || !cmd_rx.is_empty() {
                                    break;
                                }
                                let _ = ctx.state.host().desktop_audio_call(
                                    &ctx.principal,
                                    DesktopAudioRequest::PlayPcm {
                                        sample_rate_hz,
                                        channels: 1,
                                        pcm_le_base64: BASE64_STANDARD.encode(chunk),
                                    },
                                ).await;
                            }
                        }
                    }
                    Some(Ok(RealtimeServerEvent::Interrupted)) => {
                        let _ = ctx.state.host().desktop_audio_call(
                            &ctx.principal,
                            DesktopAudioRequest::StopPlayback,
                        ).await;
                        if in_flight_tool.is_none() {
                            ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                            ctx.state.set_activity(true, "listening");
                            ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);
                        }
                    }
                    Some(Ok(RealtimeServerEvent::ToolCallCancellation { call_ids })) => {
                        let _ = ctx.state.host().desktop_audio_call(
                            &ctx.principal,
                            DesktopAudioRequest::StopPlayback,
                        ).await;
                        let cancelled_active = in_flight_tool
                            .as_ref()
                            .is_some_and(|tool| call_ids.iter().any(|id| id == &tool.call_id));
                        if cancelled_active {
                            if let Some(tool) = in_flight_tool.take() {
                                tool.abort_handle.abort();
                            }
                        }
                        if in_flight_tool.is_none() {
                            ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                            ctx.state.set_activity(true, "listening");
                            ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);
                        }
                    }
                    Some(Ok(RealtimeServerEvent::ToolCall { call_id, name, arguments })) => {
                        if in_flight_tool.is_some() {
                            if let Err(err) = session
                                .send(RealtimeClientFrame::ToolResponse {
                                    call_id,
                                    name,
                                    output: json!({
                                        "ok": false,
                                        "error": "another desktop action is already awaiting execution",
                                    }),
                                })
                                .await
                            {
                                emit_voice_error(&ctx, "VOICE_TOOL_RESPONSE_FAILED", &err.to_string());
                                break;
                            }
                            continue;
                        }

                        ctx.state.voice().update_session_state(&ctx.session_id, "acting");
                        ctx.state.set_activity(true, "acting");
                        ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);

                        let (tx, rx) = oneshot::channel();
                        let state_clone = Arc::clone(&ctx.state);
                        let principal_clone = ctx.principal.clone();
                        let session_id_clone = ctx.session_id.clone();
                        let display_id_clone = ctx.display_id.clone();
                        let session_window_only = ctx.window_only;
                        let name_clone = name.clone();
                        let child = tokio::spawn(async move {
                            let output = execute_voice_tool_call(
                                &state_clone,
                                &principal_clone,
                                &session_id_clone,
                                display_id_clone.as_deref(),
                                session_window_only,
                                &name_clone,
                                arguments,
                            )
                            .await;
                            let _ = tx.send(output);
                        });
                        in_flight_tool = Some(InFlightVoiceTool {
                            call_id,
                            name,
                            abort_handle: child.abort_handle(),
                            rx,
                        });
                    }
                    Some(Ok(RealtimeServerEvent::GoAway { reason })) => {
                        let _ = ctx.state.host().desktop_audio_call(
                            &ctx.principal,
                            DesktopAudioRequest::StopPlayback,
                        ).await;
                        if let Some(ref handle) = resumption_handle {
                            if go_away_reconnects < MAX_GO_AWAY_RECONNECTS && ctx.is_valid() {
                                go_away_reconnects += 1;
                                ctx.state.voice().update_session_state(&ctx.session_id, "reconnecting");
                                let _ = session.close().await;
                                let mut resume_cfg = ctx.base_config.clone();
                                resume_cfg.resumption_handle = Some(handle.clone());
                                match ctx.broker.open_session(resume_cfg).await {
                                    Ok(mut next_session) => {
                                        if !ctx.is_valid() {
                                            let _ = next_session.close().await;
                                            break;
                                        }
                                        session = next_session;
                                        if in_flight_tool.is_none() {
                                            ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                                        }
                                        continue;
                                    }
                                    Err(err) => {
                                        emit_voice_error(
                                            &ctx,
                                            "VOICE_RECONNECT_FAILED",
                                            &err.to_string(),
                                        );
                                        break;
                                    }
                                }
                            }
                        }
                        ctx.state.emit_sse_for_tenant(
                            &ctx.principal.tenant_id,
                            OpenskyStreamEvent::Note {
                                text: reason.unwrap_or_else(|| "Realtime voice session closed by provider.".into()),
                                timestamp_ms: now_ms(),
                            },
                        );
                        break;
                    }
                    Some(Ok(RealtimeServerEvent::TurnComplete)) => {
                        if in_flight_tool.is_none() {
                            ctx.state.voice().update_session_state(&ctx.session_id, "listening");
                            ctx.state.set_activity(true, "listening");
                            ctx.state.broadcast_status_for_tenant(&ctx.principal.tenant_id);
                        }
                    }
                    Some(Err(err)) => {
                        emit_voice_error(&ctx, "VOICE_SESSION_ERROR", &err.to_string());
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    // Abort any in-flight tool child task FIRST so Host's ConsentCancelGuard dismisses
    // any open Approval Window before stopping playback and closing audio/WS handles.
    if let Some(tool) = in_flight_tool.take() {
        tool.abort_handle.abort();
    }
    let _ = ctx
        .state
        .host()
        .desktop_audio_call(&ctx.principal, DesktopAudioRequest::StopPlayback)
        .await;
    let _ = audio_stream.close().await;
    let _ = session.close().await;
    ctx.escape_guard.release().await;
    let was_current = ctx.state.voice().clear_if_matching(&ctx.session_id);
    if was_current {
        ctx.state.set_activity(false, "idle");
        ctx.state.emit_sse_for_tenant(
            &ctx.principal.tenant_id,
            OpenskyStreamEvent::VoiceLevel {
                rms: 0.0,
                active: false,
                muted: false,
                timestamp_ms: now_ms(),
            },
        );
        ctx.state
            .broadcast_status_for_tenant(&ctx.principal.tenant_id);
    }
    let _ = ctx.done_tx.send(true);
}

async fn sample_screen_frame(ctx: &VoiceLoopContext) -> Option<(String, Vec<u8>, [u8; 32])> {
    let locked_window_id = ctx.state.locked_window_id();
    let enforce_window_only = ctx.window_only.unwrap_or(false)
        || ctx.state.window_only_enabled()
        || locked_window_id.is_some();
    if enforce_window_only && locked_window_id.is_none() {
        return None;
    }

    let resp = ctx
        .state
        .host()
        .desktop_inspect_call(
            &ctx.principal,
            DesktopInspectRequest::CaptureFrame {
                display_id: ctx.display_id.clone(),
                window_id: locked_window_id,
                max_width: Some(1024),
                format: Some("jpeg".into()),
            },
        )
        .await
        .ok()?;
    if !resp.ok {
        return None;
    }
    let frame: CapturedFrameDto = serde_json::from_value(resp.data).ok()?;
    let bytes = BASE64_STANDARD.decode(frame.data_base64.trim()).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let digest: [u8; 32] = Sha256::digest(&bytes).into();
    let mime = if frame.mime_type.trim().is_empty() {
        "image/jpeg".to_string()
    } else {
        frame.mime_type
    };
    Some((mime, bytes, digest))
}

async fn execute_voice_tool_call(
    state: &Arc<OpenskyState>,
    principal: &PrincipalContext,
    session_id: &str,
    session_display_id: Option<&str>,
    session_window_only: Option<bool>,
    name: &str,
    arguments: Value,
) -> Value {
    if name != TOOL_DESKTOP {
        return json!({
            "ok": false,
            "error": format!("unsupported_tool: live voice only permits '{TOOL_DESKTOP}'"),
        });
    }

    let actions: Vec<DesktopActionDto> = if let Some(arr) = arguments.get("actions") {
        match serde_json::from_value(arr.clone()) {
            Ok(v) => v,
            Err(err) => {
                return json!({
                    "ok": false,
                    "error": format!("invalid_arguments: invalid actions array: {err}"),
                });
            }
        }
    } else if arguments.get("action").is_some() {
        match serde_json::from_value::<DesktopActionDto>(arguments.clone()) {
            Ok(single) => vec![single],
            Err(err) => {
                return json!({
                    "ok": false,
                    "error": format!("invalid_arguments: invalid desktop action: {err}"),
                });
            }
        }
    } else {
        return json!({
            "ok": false,
            "error": "invalid_arguments: desktop tool requires 'actions' array",
        });
    };

    if let Some(unsupported) = actions
        .iter()
        .find(|step| matches!(step.action.trim(), "zoom" | "screenshot"))
    {
        return json!({
            "ok": false,
            "error": format!(
                "unsupported_in_voice_mode: action '{}' is not supported in live voice tool calls because voice mode does not return inline tool images",
                unsupported.action.trim()
            ),
        });
    }

    let arg_display = arguments
        .get("display_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let display_id = match (session_display_id, arg_display) {
        (Some(bound), Some(arg)) if arg != bound => {
            return json!({
                "ok": false,
                "error": format!(
                    "display_scope_violation: requested display '{arg}' does not match voice session display '{bound}'"
                ),
            });
        }
        (Some(bound), _) => Some(bound.to_owned()),
        (None, arg) => arg.map(str::to_owned),
    };

    // Strictly monotonic window_only: model arguments may elevate to `true`, but NEVER
    // downgrade a session-level `window_only: true` lock to `false`.
    let arg_window_only = arguments.get("window_only").and_then(Value::as_bool);
    let window_only = if session_window_only == Some(true) || arg_window_only == Some(true) {
        Some(true)
    } else {
        session_window_only.or(arg_window_only)
    };

    let turn_key = format!("voice:{}:{}", principal.tenant_id, session_id);
    let outcome = execute_batch(
        state,
        principal,
        BatchExecutionRequest {
            command_id: format!("voice-tool-{}", uuid::Uuid::new_v4()),
            session_id: session_id.to_string(),
            turn_key: turn_key.clone(),
            actions,
            display_id,
            window_only,
        },
    )
    .await;
    state.clear_zoom_budget(&turn_key);

    match outcome {
        Ok(res) => {
            let mut out = json!({
                "ok": true,
                "steps": res.steps,
            });
            if let Some(controls) = res.controls {
                out["controls"] = json!(controls);
            }
            out
        }
        Err(err) => json!({
            "ok": false,
            "error": err.to_string(),
        }),
    }
}

fn emit_voice_error(ctx: &VoiceLoopContext, code: &str, message: &str) {
    ctx.state.emit_sse_for_tenant(
        &ctx.principal.tenant_id,
        OpenskyStreamEvent::Error {
            code: code.to_string(),
            message: message.to_string(),
        },
    );
}

fn compute_pcm16_rms(pcm_le: &[u8]) -> f32 {
    let sample_count = pcm_le.len() / 2;
    if sample_count == 0 {
        return 0.0;
    }
    let mut sum_sq: f64 = 0.0;
    for &[lo, hi] in pcm_le.as_chunks::<2>().0 {
        let s = i16::from_le_bytes([lo, hi]);
        let norm = f64::from(s) / 32_768.0;
        sum_sq += norm * norm;
    }
    (sum_sq / (sample_count as f64)).sqrt().clamp(0.0, 1.0) as f32
}

pub(crate) fn build_voice_system_prompt(locale: &str) -> String {
    format!(
        "You are Opensky Live Voice Desktop Assistant (locale: {locale}).\n\
         Operate the user's desktop strictly through the `{TOOL_DESKTOP}` tool.\n\
         Rules:\n\
         1. Emit only validated closed-set actions (1..=16 steps; excluding `zoom`, `screenshot`, `key_down`, and `key_up`) with mandatory `effect` and coordinates normalized to 0..=1000.\n\
         2. Never attempt to approve security consent prompts by voice; physical click or keyboard confirmation is always required.\n\
         3. Never retry automatically after user denial, emergency stop, or focus/pixel drift."
    )
}

pub(crate) fn voice_desktop_tool_declaration() -> Value {
    json!({
        "name": TOOL_DESKTOP,
        "description": "Execute a validated closed-set batch of desktop actions behind risk review, physical Host consent, and post-approval drift verification.",
        "parameters": {
            "type": "object",
            "required": ["actions"],
            "properties": {
                "actions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 16,
                    "items": {
                        "type": "object",
                        "required": ["action", "effect"],
                        "properties": {
                            "action": { "type": "string" },
                            "effect": { "type": "string" },
                            "x": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "y": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "to_x": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "to_y": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "w": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "h": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "dx": { "type": "integer", "minimum": -3000, "maximum": 3000 },
                            "dy": { "type": "integer", "minimum": -3000, "maximum": 3000 },
                            "text": { "type": "string" },
                            "control_ref": { "type": "string" },
                            "duration_ms": { "type": "integer", "minimum": 0, "maximum": 15000 }
                        }
                    }
                },
                "display_id": { "type": "string" },
                "window_only": { "type": "boolean" }
            }
        }
    })
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
#[path = "voice_loop_tests.rs"]
mod tests;
