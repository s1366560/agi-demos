//! Host-managed mono PCM16 audio capture streaming and hard approval mute lock
//! for [`DesktopControlPort`].
//!
//! Security invariant (Review Focus #2):
//! Whenever ANY Approval Window is open (`ConsentTokenRegistry::audio_muted() == true`),
//! Host unconditionally drops ALL inbound mic PCM16 frames BEFORE they can reach
//! any plugin `DesktopAudioStream` channel or `llm:realtime` session. Each queued
//! frame is tagged with `ConsentTokenRegistry::audio_mute_epoch()`, and
//! `HostDesktopAudioStream::next_frame()` discards any pre-buffered frame whose
//! epoch no longer matches the current mute epoch so pre-approval audio can never
//! flush after an Approval Window closes.

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::{
    DesktopAudioFrame, DesktopAudioOpenRequest, DesktopAudioRequest, DesktopAudioResponse,
    DesktopAudioStream, DesktopLeaseScope, RuntimeError, RuntimeResult,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::bridge_client::{SurfaceBridgeNotification, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::port::audio_playback::PlaybackHubState;
use crate::port::DesktopControlPort;

const AUDIO_STREAM_CHANNEL_CAPACITY: usize = 64;
const MAX_AUDIO_FRAME_BYTES: usize = 64 * 1024;
const MAX_AUDIO_BASE64_LEN: usize = MAX_AUDIO_FRAME_BYTES.div_ceil(3) * 4 + 16;
const MIN_AUDIO_FRAME_MS: u16 = 10;
const MAX_AUDIO_FRAME_MS: u16 = 100;
const DEFAULT_AUDIO_FRAME_MS: u16 = 20;

type AudioFrameTx = mpsc::Sender<(u64, DesktopAudioFrame)>;
type AudioDispatchTarget = (String, String, AudioFrameTx);

struct ActiveAudioEntry {
    scope: DesktopLeaseScope,
    tx: AudioFrameTx,
}

/// Computes normalized root-mean-square energy `[0.0, 1.0]` for little-endian PCM16 audio.
pub(crate) fn compute_pcm16_rms(pcm_le: &[u8]) -> f32 {
    let sample_count = pcm_le.len() / 2;
    if sample_count == 0 {
        return 0.0;
    }
    let mut sum_sq: f64 = 0.0;
    for &[lo, hi] in pcm_le.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes([lo, hi]);
        let norm = f64::from(sample) / 32_768.0;
        sum_sq += norm * norm;
    }
    (sum_sq / (sample_count as f64)).sqrt().clamp(0.0, 1.0) as f32
}

/// Host-owned router delivering bounded PCM16 mic frames to active plugin streams
/// strictly behind the [`ConsentTokenRegistry::audio_muted`] + `audio_mute_epoch`
/// drop gate and single-owner lease isolation.
pub(crate) struct AudioStreamHub {
    streams: StdMutex<HashMap<String, ActiveAudioEntry>>,
    soft_muted_plugins: StdMutex<HashMap<String, bool>>,
    pub(crate) playback_owner: StdMutex<PlaybackHubState>,
    pump_task: StdMutex<Option<JoinHandle<()>>>,
}

impl Default for AudioStreamHub {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioStreamHub {
    fn drop(&mut self) {
        if let Some(handle) = self
            .pump_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            handle.abort();
        }
    }
}

impl AudioStreamHub {
    pub(crate) fn new() -> Self {
        Self {
            streams: StdMutex::new(HashMap::new()),
            soft_muted_plugins: StdMutex::new(HashMap::new()),
            playback_owner: StdMutex::new(PlaybackHubState::default()),
            pump_task: StdMutex::new(None),
        }
    }

    pub(crate) fn is_plugin_soft_muted(&self, plugin_id: &str) -> bool {
        self.soft_muted_plugins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id)
            .copied()
            .unwrap_or(false)
    }

    pub(crate) fn set_plugin_soft_muted(&self, plugin_id: &str, muted: bool) {
        let mut guard = self
            .soft_muted_plugins
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if muted {
            guard.insert(plugin_id.to_string(), true);
        } else {
            guard.remove(plugin_id);
        }
    }

    pub(crate) fn active_count(&self) -> usize {
        self.streams.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Atomically checks single-owner lease exclusivity, removes any prior stream(s)
    /// owned by the *same* `(plugin_id, generation)`, and registers the new stream.
    /// Rejects fail-closed if another plugin or generation holds an active stream.
    pub(crate) fn register_exclusive(
        &self,
        session_id: String,
        scope: DesktopLeaseScope,
        tx: mpsc::Sender<(u64, DesktopAudioFrame)>,
    ) -> Result<Vec<(String, DesktopLeaseScope)>, String> {
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, entry| !entry.tx.is_closed());
        for entry in guard.values() {
            if entry.scope.plugin_id != scope.plugin_id
                || entry.scope.generation != scope.generation
            {
                return Err(format!(
                    "desktop audio capture stream is already owned by {}:{}",
                    entry.scope.plugin_id, entry.scope.generation
                ));
            }
        }
        let replaced: Vec<(String, DesktopLeaseScope)> =
            guard.drain().map(|(id, entry)| (id, entry.scope)).collect();
        guard.insert(session_id, ActiveAudioEntry { scope, tx });
        Ok(replaced)
    }

    pub(crate) fn remove(&self, session_id: &str) -> bool {
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id)
            .is_some()
    }

    pub(crate) fn clear_generation(
        &self,
        plugin_id: &str,
        generation: u64,
    ) -> Vec<(String, DesktopLeaseScope)> {
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let removed: Vec<(String, DesktopLeaseScope)> = guard
            .iter()
            .filter(|(_, entry)| {
                entry.scope.plugin_id == plugin_id && entry.scope.generation == generation
            })
            .map(|(id, entry)| (id.clone(), entry.scope.clone()))
            .collect();
        for (id, _) in &removed {
            guard.remove(id);
        }
        removed
    }

    pub(crate) fn clear_plugin(&self, plugin_id: &str) -> Vec<(String, DesktopLeaseScope)> {
        self.soft_muted_plugins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(plugin_id);
        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        let removed: Vec<(String, DesktopLeaseScope)> = guard
            .iter()
            .filter(|(_, entry)| entry.scope.plugin_id == plugin_id)
            .map(|(id, entry)| (id.clone(), entry.scope.clone()))
            .collect();
        for (id, _) in &removed {
            guard.remove(id);
        }
        removed
    }

    /// Hard Host mute gate: drops all inbound mic PCM16 frames whenever any Approval
    /// Window is open (`consent.audio_muted() == true`), tags surviving frames with
    /// `consent.audio_mute_epoch()`, and enforces per-plugin soft mute isolation.
    pub(crate) fn dispatch_inbound_pcm_frame(
        &self,
        consent: &ConsentTokenRegistry,
        session_id: Option<&str>,
        sample_rate_hz: u32,
        pcm_le: Vec<u8>,
    ) -> usize {
        // Capture mute epoch BEFORE checking `audio_muted()` so a concurrent Approval
        // Window opening either trips `audio_muted()` here or invalidates the epoch on dequeue.
        let mute_epoch = consent.audio_mute_epoch();
        if consent.audio_muted() {
            return 0;
        }
        if pcm_le.is_empty()
            || !pcm_le.len().is_multiple_of(2)
            || pcm_le.len() > MAX_AUDIO_FRAME_BYTES
            || !(8_000..=48_000).contains(&sample_rate_hz)
        {
            return 0;
        }

        let rms = compute_pcm16_rms(&pcm_le);
        let targets: Vec<AudioDispatchTarget> = {
            let guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(sid) = session_id {
                if sid.trim().is_empty() {
                    return 0;
                }
                guard
                    .get(sid)
                    .map(|entry| {
                        vec![(
                            sid.to_string(),
                            entry.scope.plugin_id.clone(),
                            entry.tx.clone(),
                        )]
                    })
                    .unwrap_or_default()
            } else {
                guard
                    .iter()
                    .map(|(id, entry)| {
                        (id.clone(), entry.scope.plugin_id.clone(), entry.tx.clone())
                    })
                    .collect()
            }
        };

        if targets.is_empty() {
            return 0;
        }

        let frame = DesktopAudioFrame {
            sample_rate_hz,
            pcm_le,
            rms,
        };
        let mut delivered = 0usize;
        let mut closed_ids = Vec::new();

        for (id, plugin_id, tx) in targets {
            // Re-check hard consent mute, mute epoch, and per-plugin soft mute immediately before send.
            if consent.audio_muted() || consent.audio_mute_epoch() != mute_epoch {
                break;
            }
            if self.is_plugin_soft_muted(&plugin_id) {
                continue;
            }
            match tx.try_send((mute_epoch, frame.clone())) {
                Ok(()) => delivered += 1,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    // Bounded backpressure: drop newest frame instead of growing Host RSS.
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    closed_ids.push(id);
                }
            }
        }

        if !closed_ids.is_empty() {
            let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
            for id in closed_ids {
                guard.remove(&id);
            }
        }
        delivered
    }

    /// Processes an inbound bridge notification and returns any active mic capture
    /// sessions and playback owner that must be stopped immediately on Electron.
    pub(crate) fn handle_bridge_notification(
        &self,
        consent: &ConsentTokenRegistry,
        notif: &SurfaceBridgeNotification,
    ) -> (Vec<(String, DesktopLeaseScope)>, Option<DesktopLeaseScope>) {
        match notif.method.as_str() {
            "capture.audio_frame" => {
                // Fast-path drop BEFORE base64 decoding while any Approval Window is open.
                if consent.audio_muted() {
                    return (Vec::new(), None);
                }
                // Fail-closed: require an explicit non-empty session_id; never broadcast to all streams.
                let Some(session_id) = notif
                    .params
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                else {
                    return (Vec::new(), None);
                };
                let Some(sample_rate_hz) = notif
                    .params
                    .get("sample_rate_hz")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                else {
                    return (Vec::new(), None);
                };
                let Some(pcm_b64) = notif.params.get("pcm_base64").and_then(Value::as_str) else {
                    return (Vec::new(), None);
                };
                let clean = pcm_b64.trim();
                if clean.is_empty() || clean.len() > MAX_AUDIO_BASE64_LEN {
                    return (Vec::new(), None);
                }
                let Ok(pcm_le) = BASE64_STANDARD.decode(clean) else {
                    return (Vec::new(), None);
                };
                let _ = self.dispatch_inbound_pcm_frame(
                    consent,
                    Some(session_id),
                    sample_rate_hz,
                    pcm_le,
                );
                (Vec::new(), None)
            }
            "capture.audio_stopped" => {
                if let Some(sid) = notif.params.get("session_id").and_then(Value::as_str) {
                    self.remove(sid);
                }
                (Vec::new(), None)
            }
            "capture.audio_playback_drained" => {
                let _ = self.handle_playback_drained_notification(&notif.params);
                (Vec::new(), None)
            }
            "epoch.bump" => {
                let reason = notif.params.get("reason").and_then(Value::as_str);
                if matches!(
                    reason,
                    Some("escape_hotkey" | "tray_stop" | "host_disconnect")
                ) {
                    let sessions = {
                        let mut guard = self.streams.lock().unwrap_or_else(|e| e.into_inner());
                        guard.drain().map(|(id, entry)| (id, entry.scope)).collect()
                    };
                    let playback = self.take_any_playback_owner();
                    return (sessions, playback);
                }
                (Vec::new(), None)
            }
            _ => (Vec::new(), None),
        }
    }

    pub(crate) fn ensure_pump(
        self: &Arc<Self>,
        bridge: &Arc<dyn SurfaceBridgeTransport>,
        consent: &Arc<ConsentTokenRegistry>,
    ) {
        let mut guard = self.pump_task.lock().unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let mut rx = bridge.subscribe_notifications();
        let hub = Arc::clone(self);
        let bridge = Arc::clone(bridge);
        let consent = Arc::clone(consent);
        let task = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(notif) => {
                        let (to_stop, stop_playback) =
                            hub.handle_bridge_notification(&consent, &notif);
                        if bridge.is_connected() {
                            for (session_id, scope) in to_stop {
                                let b = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = b
                                        .request(
                                            "capture.audio_stop",
                                            Some(&scope),
                                            json!({ "session_id": session_id }),
                                        )
                                        .await;
                                });
                            }
                            if let Some(scope) = stop_playback {
                                let b = Arc::clone(&bridge);
                                tokio::spawn(async move {
                                    let _ = tokio::time::timeout(
                                        Duration::from_secs(2),
                                        b.request(
                                            "capture.audio_stop_playback",
                                            Some(&scope),
                                            json!({}),
                                        ),
                                    )
                                    .await;
                                });
                            }
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                }
            }
        });
        *guard = Some(task);
    }
}

struct HostDesktopAudioStream {
    session_id: String,
    scope: DesktopLeaseScope,
    hub: Arc<AudioStreamHub>,
    consent: Arc<ConsentTokenRegistry>,
    bridge: Arc<dyn SurfaceBridgeTransport>,
    rx: mpsc::Receiver<(u64, DesktopAudioFrame)>,
    closed: bool,
}

impl Drop for HostDesktopAudioStream {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.hub.remove(&self.session_id);
        self.rx.close();
        if self.bridge.is_connected() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let bridge = Arc::clone(&self.bridge);
                let scope = self.scope.clone();
                let session_id = self.session_id.clone();
                handle.spawn(async move {
                    let _ = bridge
                        .request(
                            "capture.audio_stop",
                            Some(&scope),
                            json!({ "session_id": session_id }),
                        )
                        .await;
                });
            }
        }
    }
}

#[async_trait]
impl DesktopAudioStream for HostDesktopAudioStream {
    async fn next_frame(&mut self) -> Option<DesktopAudioFrame> {
        loop {
            let (frame_mute_epoch, frame) = self.rx.recv().await?;
            // Defense-in-depth + stale-frame purge: drop any frame if Approval Window is open,
            // plugin is soft-muted, or an Approval Window opened/closed since this frame was queued.
            if self.consent.audio_muted()
                || self.hub.is_plugin_soft_muted(&self.scope.plugin_id)
                || frame_mute_epoch != self.consent.audio_mute_epoch()
            {
                continue;
            }
            return Some(frame);
        }
    }

    async fn close(&mut self) -> RuntimeResult<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.hub.remove(&self.session_id);
        self.rx.close();
        if self.bridge.is_connected() {
            let _ = self
                .bridge
                .request(
                    "capture.audio_stop",
                    Some(&self.scope),
                    json!({ "session_id": self.session_id }),
                )
                .await;
        }
        Ok(())
    }
}

impl DesktopControlPort {
    /// Injects an inbound PCM16 audio frame through the exact Host approval mute
    /// gate (`ConsentTokenRegistry::audio_muted()` + `audio_mute_epoch()`) for tests.
    pub fn inject_inbound_audio_frame(
        &self,
        session_id: Option<&str>,
        sample_rate_hz: u32,
        pcm_le: Vec<u8>,
    ) -> usize {
        self.audio
            .dispatch_inbound_pcm_frame(&self.consent, session_id, sample_rate_hz, pcm_le)
    }

    pub(crate) async fn execute_audio_call(
        &self,
        scope: DesktopLeaseScope,
        request: DesktopAudioRequest,
    ) -> RuntimeResult<DesktopAudioResponse> {
        self.arbiter.register_lease(&scope);
        let soft_muted = self.audio.is_plugin_soft_muted(&scope.plugin_id);
        match request {
            DesktopAudioRequest::QueryMuteState => Ok(DesktopAudioResponse::ok(json!({
                "muted": self.consent.audio_muted() || soft_muted,
                "consent_muted": self.consent.audio_muted(),
                "soft_muted": soft_muted,
                "active_streams": self.audio.active_count(),
                "playback_active": self.audio.is_playback_active(),
            }))),
            DesktopAudioRequest::SetMuted { muted } => {
                self.audio.set_plugin_soft_muted(&scope.plugin_id, muted);
                Ok(DesktopAudioResponse::ok(json!({
                    "muted": self.consent.audio_muted() || muted,
                    "consent_muted": self.consent.audio_muted(),
                    "soft_muted": muted,
                })))
            }
            DesktopAudioRequest::QueryDevices => Ok(DesktopAudioResponse::ok(json!({
                "input": [{
                    "id": "default",
                    "name": "System Default Microphone",
                    "channels": 1,
                    "sample_rates_hz": [16_000, 24_000],
                }],
                "output": [{
                    "id": "default",
                    "name": "System Default Speaker",
                    "channels": 1,
                    "sample_rates_hz": [8_000, 16_000, 24_000, 48_000],
                }],
                "active_streams": self.audio.active_count(),
                "playback_active": self.audio.is_playback_active(),
                "bridge_connected": self.bridge.is_connected(),
            }))),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz,
                channels,
                pcm_le_base64,
            } => {
                self.execute_play_pcm(scope, sample_rate_hz, channels, pcm_le_base64)
                    .await
            }
            DesktopAudioRequest::StopPlayback => self.execute_stop_playback(scope).await,
        }
    }

    pub(crate) async fn execute_open_audio_stream(
        &self,
        scope: DesktopLeaseScope,
        request: DesktopAudioOpenRequest,
    ) -> RuntimeResult<Box<dyn DesktopAudioStream>> {
        self.arbiter.register_lease(&scope);
        if request.channels != 1 {
            return Err(RuntimeError::Other(
                "only mono (channels = 1) PCM16 audio capture is supported".into(),
            ));
        }
        if !matches!(request.sample_rate_hz, 16_000 | 24_000) {
            return Err(RuntimeError::Other(
                "unsupported audio sample_rate_hz (expected 16000 or 24000)".into(),
            ));
        }
        let frame_ms = if request.frame_ms == 0 {
            DEFAULT_AUDIO_FRAME_MS
        } else {
            request
                .frame_ms
                .clamp(MIN_AUDIO_FRAME_MS, MAX_AUDIO_FRAME_MS)
        };
        if !self.bridge.is_connected() {
            return Err(RuntimeError::Other(
                "desktop surface bridge is not connected for audio capture".into(),
            ));
        }

        // Start bridge notification pump BEFORE opening capture so no initial frame is missed.
        self.audio.ensure_pump(&self.bridge, &self.consent);

        struct PendingAudioStartGuard {
            armed: bool,
            session_id: String,
            scope: DesktopLeaseScope,
            hub: Arc<AudioStreamHub>,
            bridge: Arc<dyn SurfaceBridgeTransport>,
        }

        impl PendingAudioStartGuard {
            fn disarm(&mut self) {
                self.armed = false;
            }
        }

        impl Drop for PendingAudioStartGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                self.hub.remove(&self.session_id);
                if self.bridge.is_connected() {
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        let bridge = Arc::clone(&self.bridge);
                        let scope = self.scope.clone();
                        let session_id = self.session_id.clone();
                        handle.spawn(async move {
                            let _ = tokio::time::timeout(
                                Duration::from_secs(2),
                                bridge.request(
                                    "capture.audio_stop",
                                    Some(&scope),
                                    json!({ "session_id": session_id }),
                                ),
                            )
                            .await;
                        });
                    }
                }
            }
        }

        let session_id = format!("aud-{}", uuid::Uuid::new_v4().simple());
        let (tx, rx) = mpsc::channel(AUDIO_STREAM_CHANNEL_CAPACITY);
        let replaced = self
            .audio
            .register_exclusive(session_id.clone(), scope.clone(), tx)
            .map_err(RuntimeError::Other)?;

        let mut pending_guard = PendingAudioStartGuard {
            armed: true,
            session_id: session_id.clone(),
            scope: scope.clone(),
            hub: Arc::clone(&self.audio),
            bridge: Arc::clone(&self.bridge),
        };

        if !replaced.is_empty() {
            self.stop_audio_sessions_on_bridge(replaced).await;
        }

        let start_res = self
            .bridge
            .request(
                "capture.audio_start",
                Some(&scope),
                json!({
                    "session_id": session_id,
                    "sample_rate_hz": request.sample_rate_hz,
                    "channels": 1,
                    "frame_ms": frame_ms,
                }),
            )
            .await;

        if let Err(err) = start_res {
            self.audio.remove(&session_id);
            pending_guard.disarm();
            return Err(RuntimeError::Other(format!(
                "failed to start hidden capture audio stream: {err}"
            )));
        }

        pending_guard.disarm();
        Ok(Box::new(HostDesktopAudioStream {
            session_id,
            scope,
            hub: Arc::clone(&self.audio),
            consent: Arc::clone(&self.consent),
            bridge: Arc::clone(&self.bridge),
            rx,
            closed: false,
        }))
    }

    pub(crate) async fn stop_audio_sessions_on_bridge(
        &self,
        sessions: Vec<(String, DesktopLeaseScope)>,
    ) {
        if sessions.is_empty() || !self.bridge.is_connected() {
            return;
        }
        for (session_id, scope) in sessions {
            let _ = self
                .bridge
                .request(
                    "capture.audio_stop",
                    Some(&scope),
                    json!({ "session_id": session_id }),
                )
                .await;
        }
    }
}
