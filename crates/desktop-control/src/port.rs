//! Concrete [`ScopedDesktopPort`] implementation coordinating
//! [`DesktopHardwareArbiter`], [`ConsentTokenRegistry`], [`DesktopNativeDriver`],
//! and [`SurfaceBridgeTransport`].

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    DesktopAudioOpenRequest, DesktopAudioRequest, DesktopAudioResponse, DesktopAudioStream,
    DesktopBrowserRequest, DesktopBrowserResponse, DesktopConsentProposal, DesktopConsentVerdict,
    DesktopInputRequest, DesktopInputResponse, DesktopInspectRequest, DesktopInspectResponse,
    DesktopLeaseScope, DesktopSurfaceRequest, DesktopSurfaceResponse, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedDesktopPort,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::SurfaceBridgeTransport;
use crate::consent::ConsentTokenRegistry;
use crate::driver::{
    crop_captured_frame, filter_password_controls, CapturedFrame, ControlBounds,
    DesktopNativeDriver,
};

#[path = "port_audio.rs"]
mod audio;
#[path = "port_audio_playback.rs"]
mod audio_playback;
#[path = "port_browser.rs"]
mod browser;
#[path = "port_events.rs"]
pub mod events;
#[path = "port_input.rs"]
mod input;
#[path = "port_recording.rs"]
mod recording;

const DEFAULT_CONSENT_TOKEN_TTL: Duration = Duration::from_secs(30);
const MAX_CONSENT_TOKEN_TTL: Duration = Duration::from_secs(60);
const CONSENT_CANCEL_TIMEOUT: Duration = Duration::from_secs(2);

/// Unified Desktop control port attached exclusively on `HostProfile::Desktop`.
pub struct DesktopControlPort {
    pub(crate) arbiter: Arc<DesktopHardwareArbiter>,
    pub(crate) consent: Arc<ConsentTokenRegistry>,
    pub(crate) driver: Arc<dyn DesktopNativeDriver>,
    pub(crate) bridge: Arc<dyn SurfaceBridgeTransport>,
    pub(crate) audio: Arc<audio::AudioStreamHub>,
    pub(crate) browser_previews: browser::BrowserPreviewRegistry,
    pub(crate) recordings: recording::RecordingRegistry,
    pub(crate) data_dir: Option<PathBuf>,
    pub(crate) event_bridge_abort: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

impl Drop for DesktopControlPort {
    fn drop(&mut self) {
        if let Some(handle) = self
            .event_bridge_abort
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle.abort();
        }
    }
}

impl DesktopControlPort {
    pub fn new(
        arbiter: Arc<DesktopHardwareArbiter>,
        consent: Arc<ConsentTokenRegistry>,
        driver: Arc<dyn DesktopNativeDriver>,
        bridge: Arc<dyn SurfaceBridgeTransport>,
    ) -> Self {
        Self {
            arbiter,
            consent,
            driver,
            bridge,
            audio: Arc::new(audio::AudioStreamHub::new()),
            browser_previews: browser::BrowserPreviewRegistry::new(),
            recordings: recording::RecordingRegistry::new(),
            data_dir: None,
            event_bridge_abort: std::sync::Mutex::new(None),
        }
    }

    /// Configures the canonical Desktop host `data_dir` for managed plugin
    /// recording artifacts (`<data_dir>/plugins/<plugin_id>/recordings/`).
    #[must_use]
    pub fn with_data_dir(mut self, data_dir: PathBuf) -> Self {
        self.data_dir = Some(data_dir);
        self
    }

    pub fn arbiter(&self) -> &Arc<DesktopHardwareArbiter> {
        &self.arbiter
    }

    pub fn consent_registry(&self) -> &Arc<ConsentTokenRegistry> {
        &self.consent
    }

    pub fn driver(&self) -> &Arc<dyn DesktopNativeDriver> {
        &self.driver
    }

    pub fn bridge(&self) -> &Arc<dyn SurfaceBridgeTransport> {
        &self.bridge
    }

    /// Verifies and consumes a single-use consent token against the arbiter's current epoch.
    pub fn verify_consent_token(
        &self,
        plugin_id: &str,
        request_hash: &str,
        token: &str,
    ) -> Result<(), String> {
        self.consent.verify_and_consume(
            plugin_id,
            request_hash,
            self.arbiter.current_epoch(),
            token,
        )
    }

    /// Launches an allowlisted application (zero shell, `env_clear()`).
    pub async fn launch_app(
        &self,
        scope: &DesktopLeaseScope,
        app_id: &str,
        args: &[String],
    ) -> Result<Value, String> {
        self.arbiter.register_lease(scope);
        self.driver.launch_app(app_id, args).await
    }

    fn map_surface_request(request: DesktopSurfaceRequest) -> (&'static str, Value) {
        match request {
            DesktopSurfaceRequest::BindHotkeys { bindings } => {
                ("surface.bind_hotkeys", json!({ "bindings": bindings }))
            }
            DesktopSurfaceRequest::UnbindHotkeys { ids } => {
                ("surface.unbind_hotkeys", json!({ "ids": ids }))
            }
            DesktopSurfaceRequest::OpenFloatingBar {
                route,
                width,
                height,
                payload,
            } => (
                "surface.open_floating_bar",
                json!({
                    "route": route,
                    "width": width,
                    "height": height,
                    "payload": payload,
                }),
            ),
            DesktopSurfaceRequest::CloseFloatingBar => ("surface.close_floating_bar", json!({})),
            DesktopSurfaceRequest::ResizeFloatingBar { width, height } => (
                "surface.resize_floating_bar",
                json!({ "width": width, "height": height }),
            ),
            DesktopSurfaceRequest::OverlayMark {
                mark_id,
                x,
                y,
                width,
                height,
                label,
                duration_ms,
            } => (
                "surface.overlay_mark",
                json!({
                    "mark_id": mark_id,
                    "x": x,
                    "y": y,
                    "width": width,
                    "height": height,
                    "label": label,
                    "duration_ms": duration_ms,
                }),
            ),
            DesktopSurfaceRequest::OverlayClear { mark_id } => {
                ("surface.overlay_clear", json!({ "mark_id": mark_id }))
            }
            DesktopSurfaceRequest::SetTrayStatus { status, tooltip } => (
                "surface.set_tray_status",
                json!({ "status": status, "tooltip": tooltip }),
            ),
            DesktopSurfaceRequest::SetLoginItem { enabled } => {
                ("surface.set_login_item", json!({ "enabled": enabled }))
            }
            DesktopSurfaceRequest::QueryState => ("surface.query_state", json!({})),
        }
    }

    async fn resolve_effective_capture_window(
        &self,
        requested_window_id: Option<&str>,
    ) -> Result<Option<String>, String> {
        let locked = self.driver.window_lock_state().await?.locked_window_id;
        match (locked, requested_window_id) {
            (Some(lock_id), Some(req_id)) if req_id != lock_id => Err(format!(
                "window_lock_violation: requested capture window '{req_id}' does not match locked window '{lock_id}'"
            )),
            (Some(lock_id), _) => Ok(Some(lock_id)),
            (None, req) => Ok(req.map(str::to_owned)),
        }
    }

    async fn capture_frame_with_fallback(
        &self,
        scope: &DesktopLeaseScope,
        display_id: Option<&str>,
        window_id: Option<&str>,
        max_width: Option<u32>,
        format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        let effective_window = self.resolve_effective_capture_window(window_id).await?;
        let effective_window_ref = effective_window.as_deref();
        match self
            .driver
            .capture_frame(display_id, effective_window_ref, max_width, format)
            .await
        {
            Ok(frame) => Ok(frame),
            Err(native_err)
                if self.bridge.is_connected()
                    && !native_err.contains("experimental_backend_restricted")
                    && !native_err.contains("window_lock_violation") =>
            {
                let bridge_display_id = match (effective_window_ref, display_id) {
                    (None, Some(did)) => Some(self.resolve_bridge_display_id(scope, did).await?),
                    _ => display_id.map(str::to_owned),
                };
                let raw = self
                    .bridge
                    .request(
                        "capture.frame",
                        Some(scope),
                        json!({
                            "display_id": bridge_display_id,
                            "window_id": effective_window_ref,
                            "max_width": max_width,
                            "format": format,
                        }),
                    )
                    .await
                    .map_err(|bridge_err| {
                        format!(
                            "native capture failed ({native_err}); bridge failed ({bridge_err})"
                        )
                    })?;
                serde_json::from_value(raw)
                    .map_err(|e| format!("invalid bridge capture.frame payload: {e}"))
            }
            Err(native_err) => Err(native_err),
        }
    }
}

#[async_trait]
impl ScopedDesktopPort for DesktopControlPort {
    async fn surface_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopSurfaceRequest,
    ) -> RuntimeResult<DesktopSurfaceResponse> {
        self.arbiter.register_lease(&scope);
        let (method, params) = Self::map_surface_request(request);
        match self.bridge.request(method, Some(&scope), params).await {
            Ok(data) => Ok(DesktopSurfaceResponse::ok(data)),
            Err(err) => Ok(DesktopSurfaceResponse::err(err)),
        }
    }

    async fn consent_request(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        proposal: DesktopConsentProposal,
    ) -> RuntimeResult<DesktopConsentVerdict> {
        self.arbiter.register_lease(&scope);
        if proposal.request_hash.trim().is_empty() {
            return Ok(DesktopConsentVerdict {
                approved: false,
                token: None,
                reason: Some("invalid_request_hash".into()),
            });
        }

        struct ConsentCancelGuard {
            armed: bool,
            audio_mute: Option<crate::consent::AudioMuteGuard>,
            bridge: Arc<dyn SurfaceBridgeTransport>,
            scope: DesktopLeaseScope,
        }

        impl ConsentCancelGuard {
            fn disarm(&mut self) {
                self.armed = false;
            }
        }

        impl Drop for ConsentCancelGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let audio_mute = self.audio_mute.take();
                if self.bridge.is_connected() {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        let bridge = Arc::clone(&self.bridge);
                        let scope = self.scope.clone();
                        handle.spawn(async move {
                            let _keep_muted_until_closed = audio_mute;
                            let _ = tokio::time::timeout(
                                CONSENT_CANCEL_TIMEOUT,
                                bridge.request("consent.cancel", Some(&scope), json!({})),
                            )
                            .await;
                        });
                    }
                }
            }
        }

        let audio_mute = self.consent.acquire_audio_mute();
        self.stop_playback_on_bridge(self.audio.take_any_playback_owner())
            .await;
        let mut epoch_rx = self.arbiter.subscribe_epoch();
        let epoch_before = *epoch_rx.borrow_and_update();

        let params = serde_json::to_value(&proposal).map_err(|e| {
            RuntimeError::Other(format!("failed to serialize consent proposal: {e}"))
        })?;

        let mut cancel_guard = ConsentCancelGuard {
            armed: true,
            audio_mute: Some(audio_mute),
            bridge: Arc::clone(&self.bridge),
            scope: scope.clone(),
        };

        let bridge_req = self.bridge.request("consent.request", Some(&scope), params);
        tokio::pin!(bridge_req);
        let bridge_outcome = loop {
            tokio::select! {
                biased;
                changed = epoch_rx.changed() => {
                    if changed.is_err() || *epoch_rx.borrow_and_update() != epoch_before {
                        let _ = tokio::time::timeout(
                            CONSENT_CANCEL_TIMEOUT,
                            self.bridge.request("consent.cancel", Some(&scope), json!({})),
                        )
                        .await;
                        cancel_guard.disarm();
                        self.release_browser_controls_if_previewed(&scope).await;
                        return Ok(DesktopConsentVerdict {
                            approved: false,
                            token: None,
                            reason: Some("epoch_bumped".into()),
                        });
                    }
                }
                res = &mut bridge_req => {
                    cancel_guard.disarm();
                    break res;
                }
            }
        };

        let raw = match bridge_outcome {
            Ok(val) => val,
            Err(err) => {
                self.release_browser_controls_if_previewed(&scope).await;
                return Ok(DesktopConsentVerdict {
                    approved: false,
                    token: None,
                    reason: Some(err),
                });
            }
        };

        let approved = raw
            .get("approved")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let reason = raw.get("reason").and_then(Value::as_str).map(str::to_owned);

        if !approved {
            self.release_browser_controls_if_previewed(&scope).await;
            return Ok(DesktopConsentVerdict {
                approved: false,
                token: None,
                reason,
            });
        }

        if self.arbiter.current_epoch() != epoch_before {
            self.release_browser_controls_if_previewed(&scope).await;
            return Ok(DesktopConsentVerdict {
                approved: false,
                token: None,
                reason: Some("epoch_bumped".into()),
            });
        }

        let ttl = proposal
            .timeout_ms
            .map(Duration::from_millis)
            .map(|d| d.min(MAX_CONSENT_TOKEN_TTL))
            .filter(|d| !d.is_zero())
            .unwrap_or(DEFAULT_CONSENT_TOKEN_TTL);
        let host_token =
            self.consent
                .mint(&scope.plugin_id, &proposal.request_hash, epoch_before, ttl);
        self.browser_previews.bind_approved_consent(
            &scope.plugin_id,
            scope.generation,
            &proposal.action_kind,
            epoch_before,
            proposal.preview_image_base64.as_deref(),
            &proposal.request_hash,
        );

        Ok(DesktopConsentVerdict {
            approved: true,
            token: Some(host_token),
            reason,
        })
    }

    async fn input_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopInputRequest,
    ) -> RuntimeResult<DesktopInputResponse> {
        Ok(self.execute_input_call(scope, request).await)
    }

    async fn inspect_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopInspectRequest,
    ) -> RuntimeResult<DesktopInspectResponse> {
        self.arbiter.register_lease(&scope);
        let result: Result<Value, String> = match request {
            DesktopInspectRequest::Capabilities => self.driver.capabilities().await.map(|caps| {
                json!({
                    "driver": caps,
                    "surface_bridge_connected": self.bridge.is_connected(),
                    "epoch": self.arbiter.current_epoch(),
                })
            }),
            DesktopInspectRequest::Displays => match self.driver.list_displays().await {
                Ok(displays) if !displays.is_empty() => Ok(json!({ "displays": displays })),
                Err(err) if err.contains("experimental_backend_restricted") => Err(err),
                _ if self.bridge.is_connected() => {
                    let raw = self
                        .bridge
                        .request("capture.displays", Some(&scope), json!({}))
                        .await;
                    raw.and_then(events::normalize_bridge_displays)
                        .map(|displays| json!({ "displays": displays }))
                }
                Ok(displays) => Ok(json!({ "displays": displays })),
                Err(err) => Err(err),
            },
            DesktopInspectRequest::Windows { include_minimized } => {
                match self.driver.list_windows(include_minimized).await {
                    Ok(windows) if !windows.is_empty() => Ok(json!({ "windows": windows })),
                    Err(err) if err.contains("experimental_backend_restricted") => Err(err),
                    _ if self.bridge.is_connected() => {
                        self.bridge
                            .request("capture.windows", Some(&scope), json!({}))
                            .await
                    }
                    Ok(windows) => Ok(json!({ "windows": windows })),
                    Err(err) => Err(err),
                }
            }
            DesktopInspectRequest::ActiveControls {
                window_id,
                max_depth,
            } => self
                .driver
                .active_controls(window_id.as_deref(), max_depth)
                .await
                .map(|nodes| {
                    let focused_is_password = nodes
                        .iter()
                        .any(|node| node.focused && crate::driver::is_password_control(node));
                    json!({
                        "controls": filter_password_controls(nodes),
                        "focused_is_password": focused_is_password,
                    })
                }),
            DesktopInspectRequest::BackgroundControls {
                window_id,
                max_depth,
            } => self
                .driver
                .background_controls(&window_id, max_depth)
                .await
                .map(|nodes| json!({ "controls": filter_password_controls(nodes) })),
            DesktopInspectRequest::ForegroundIdentity => {
                self.driver.foreground_identity().await.map(|id| json!(id))
            }
            DesktopInspectRequest::CaptureFrame {
                display_id,
                window_id,
                max_width,
                format,
            } => self
                .capture_frame_with_fallback(
                    &scope,
                    display_id.as_deref(),
                    window_id.as_deref(),
                    max_width,
                    format.as_deref(),
                )
                .await
                .map(|frame| json!(frame)),
            DesktopInspectRequest::CaptureCrop {
                x,
                y,
                width,
                height,
                display_id,
                window_id,
                format,
            } => {
                let frame = self
                    .capture_frame_with_fallback(
                        &scope,
                        display_id.as_deref(),
                        window_id.as_deref(),
                        None,
                        format.as_deref(),
                    )
                    .await;
                frame.and_then(|f| {
                    crop_captured_frame(
                        &f,
                        ControlBounds {
                            x,
                            y,
                            width,
                            height,
                        },
                        format.as_deref(),
                    )
                    .map(|cropped| json!(cropped))
                })
            }
            DesktopInspectRequest::DirectInvoke {
                control_id,
                action,
                window_id,
                value,
            } => {
                let drv = Arc::clone(&self.driver);
                let drv_rel = Arc::clone(&self.driver);
                self.arbiter
                    .run_with_epoch_guard(
                        move |_epoch| async move {
                            if let Some(locked_id) = drv.window_lock_state().await?.locked_window_id
                            {
                                let target_window = match window_id.as_deref() {
                                    Some(wid) => wid.to_string(),
                                    None => drv.foreground_identity().await?.window_id,
                                };
                                if target_window != locked_id {
                                    return Err(format!(
                                        "window_lock_violation: target window '{target_window}' does not match locked window '{locked_id}'"
                                    ));
                                }
                            }
                            if action.eq_ignore_ascii_case("open") {
                                if let Some(app_id) = control_id.strip_prefix("app:") {
                                    return drv.launch_app(app_id, &[]).await;
                                }
                            }
                            drv.direct_invoke(&control_id, &action, window_id.as_deref(), value)
                                .await
                        },
                        move || async move {
                            let _ = drv_rel.release_all_modifiers().await;
                        },
                    )
                    .await
                    .map(|(val, _epoch)| val)
            }
            DesktopInspectRequest::WindowLock { window_id, release } => {
                let target = if release { None } else { window_id.as_deref() };
                self.driver
                    .set_window_lock(target)
                    .await
                    .map(|state| json!(state))
            }
            DesktopInspectRequest::RecordStart {
                recording_id,
                display_id,
                window_id,
                fps,
                max_duration_ms,
            } => {
                self.execute_record_start(
                    &scope,
                    recording_id,
                    display_id,
                    window_id,
                    fps,
                    max_duration_ms,
                )
                .await
            }
            DesktopInspectRequest::RecordStop { recording_id } => {
                self.execute_record_stop(&scope, recording_id).await
            }
            DesktopInspectRequest::Diagnostics => {
                let diag = self.driver.diagnostics().await;
                let bridge_perms = if self.bridge.is_connected() {
                    self.bridge
                        .request("capture.permissions", Some(&scope), json!({}))
                        .await
                        .ok()
                } else {
                    None
                };
                diag.map(|d| {
                    json!({
                        "driver": d,
                        "bridge_permissions": bridge_perms,
                        "surface_bridge_connected": self.bridge.is_connected(),
                        "epoch": self.arbiter.current_epoch(),
                        "audio_muted": self.consent.audio_muted(),
                    })
                })
            }
        };

        match result {
            Ok(data) => Ok(DesktopInspectResponse::ok(data)),
            Err(err) => Ok(DesktopInspectResponse::err(err)),
        }
    }

    async fn browser_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopBrowserRequest,
    ) -> RuntimeResult<DesktopBrowserResponse> {
        Ok(self.execute_browser_call(scope, request).await)
    }

    async fn audio_call(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopAudioRequest,
    ) -> RuntimeResult<DesktopAudioResponse> {
        self.execute_audio_call(scope, request).await
    }

    async fn open_audio_stream(
        &self,
        _principal: &PrincipalContext,
        scope: DesktopLeaseScope,
        request: DesktopAudioOpenRequest,
    ) -> RuntimeResult<Box<dyn DesktopAudioStream>> {
        self.execute_open_audio_stream(scope, request).await
    }

    async fn release_plugin_generation(
        &self,
        plugin_id: &str,
        generation: u64,
    ) -> RuntimeResult<()> {
        self.arbiter.release_generation(plugin_id, generation);
        self.browser_previews
            .clear_generation(plugin_id, generation);
        self.recordings.clear_generation(plugin_id, generation);
        let stopped_audio = self.audio.clear_generation(plugin_id, generation);
        self.stop_audio_sessions_on_bridge(stopped_audio).await;
        let stopped_playback = self.audio.clear_playback_generation(plugin_id, generation);
        self.stop_playback_on_bridge(stopped_playback).await;
        let _ = self.driver.release_all_modifiers().await;
        if self.bridge.is_connected() {
            if let Err(err) = self
                .bridge
                .request(
                    "lease.release_generation",
                    None,
                    json!({ "plugin_id": plugin_id, "generation": generation }),
                )
                .await
            {
                tracing::debug!(plugin_id, generation, error = %err, "surface bridge release_generation notice failed");
            }
        }
        Ok(())
    }

    async fn revoke_plugin(&self, plugin_id: &str) -> RuntimeResult<()> {
        self.arbiter.revoke_plugin(plugin_id);
        self.consent.revoke_plugin(plugin_id);
        self.browser_previews.clear_plugin(plugin_id);
        self.recordings.clear_plugin(plugin_id);
        let stopped_audio = self.audio.clear_plugin(plugin_id);
        self.stop_audio_sessions_on_bridge(stopped_audio).await;
        let stopped_playback = self.audio.clear_playback_plugin(plugin_id);
        self.stop_playback_on_bridge(stopped_playback).await;
        let _ = self.driver.release_all_modifiers().await;
        if self.bridge.is_connected() {
            if let Err(err) = self
                .bridge
                .request(
                    "lease.revoke_plugin",
                    None,
                    json!({ "plugin_id": plugin_id }),
                )
                .await
            {
                tracing::debug!(plugin_id, error = %err, "surface bridge revoke_plugin notice failed");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "port_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "port_browser_tests.rs"]
mod browser_tests;

#[cfg(test)]
#[path = "port_recording_tests.rs"]
mod recording_tests;

#[cfg(test)]
#[path = "port_audio_tests.rs"]
mod audio_tests;

#[cfg(test)]
#[path = "port_audio_playback_tests.rs"]
mod audio_playback_tests;

#[cfg(test)]
#[path = "port_final_fix_tests.rs"]
mod final_fix_tests;

#[cfg(test)]
#[path = "port_display_id_tests.rs"]
mod display_id_tests;
