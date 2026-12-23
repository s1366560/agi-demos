//! Host-managed mono PCM16 speaker playback bridge forwarding, single-owner
//! lease isolation, generation-scoped drain matching, and Approval-Window
//! silence enforcement for [`DesktopControlPort`].

use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{DesktopAudioResponse, DesktopLeaseScope, RuntimeResult};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::bridge_client::SurfaceBridgeTransport;
use crate::consent::ConsentTokenRegistry;
use crate::port::audio::AudioStreamHub;
use crate::port::DesktopControlPort;

pub(crate) const MAX_PLAYBACK_PCM_BYTES: usize = 128 * 1024;
pub(crate) const MAX_PLAYBACK_BASE64_LEN: usize = MAX_PLAYBACK_PCM_BYTES.div_ceil(3) * 4 + 16;
const PLAYBACK_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const PLAYBACK_STOP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Default)]
pub(crate) struct PlaybackHubState {
    pub(crate) next_epoch: u64,
    pub(crate) owner: Option<PlaybackOwnerState>,
}

#[derive(Debug, Clone)]
pub(crate) struct PlaybackOwnerState {
    pub(crate) epoch: u64,
    pub(crate) scope: DesktopLeaseScope,
    pub(crate) bridge_generation: Option<u64>,
    pub(crate) pending_drained_gen: Option<u64>,
    pub(crate) confirmed_accepted: bool,
    pub(crate) in_flight_plays: usize,
}

pub(crate) enum ClaimPlaybackOutcome {
    MutedByConsent,
    Claimed { epoch: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinishPlayOutcome {
    Active,
    RevokedNeedsStop,
    RevokedSuperseded,
}

fn same_owner(a: &DesktopLeaseScope, b: &DesktopLeaseScope) -> bool {
    a.plugin_id == b.plugin_id && a.generation == b.generation
}

impl AudioStreamHub {
    pub(crate) fn is_playback_active(&self) -> bool {
        self.playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .owner
            .is_some()
    }

    /// Atomically checks Approval-Window mute state and single-owner playback
    /// exclusivity inside `playback_owner`'s mutex, strictly linearizing claims
    /// against `consent_request()`'s `acquire_audio_mute() -> take_any_playback_owner()`.
    pub(crate) fn claim_playback_owner(
        &self,
        scope: &DesktopLeaseScope,
        consent: &ConsentTokenRegistry,
        mute_epoch: u64,
    ) -> Result<ClaimPlaybackOutcome, String> {
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if consent.audio_muted() || consent.audio_mute_epoch() != mute_epoch {
            return Ok(ClaimPlaybackOutcome::MutedByConsent);
        }
        if let Some(existing) = hub.owner.as_mut() {
            if !same_owner(&existing.scope, scope) {
                return Err(format!(
                    "desktop audio playback is already owned by {}:{}",
                    existing.scope.plugin_id, existing.scope.generation
                ));
            }
            existing.in_flight_plays = existing.in_flight_plays.saturating_add(1);
            return Ok(ClaimPlaybackOutcome::Claimed {
                epoch: existing.epoch,
            });
        }
        hub.next_epoch = hub.next_epoch.saturating_add(1);
        let epoch = hub.next_epoch;
        hub.owner = Some(PlaybackOwnerState {
            epoch,
            scope: scope.clone(),
            bridge_generation: None,
            pending_drained_gen: None,
            confirmed_accepted: false,
            in_flight_plays: 1,
        });
        Ok(ClaimPlaybackOutcome::Claimed { epoch })
    }

    /// Finalizes a completed `capture.audio_play` RPC, tracking Electron's
    /// monotonic playback generation and detecting mid-flight ownership
    /// revocation (`escape_hotkey`, `tray_stop`, `StopPlayback`, release/revoke).
    pub(crate) fn finish_play_pcm_ok(
        &self,
        scope: &DesktopLeaseScope,
        claim_epoch: u64,
        bridge_gen: Option<u64>,
        accepted: bool,
    ) -> FinishPlayOutcome {
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match hub.owner.as_mut() {
            Some(existing)
                if existing.epoch == claim_epoch && same_owner(&existing.scope, scope) =>
            {
                existing.in_flight_plays = existing.in_flight_plays.saturating_sub(1);
                if accepted {
                    existing.confirmed_accepted = true;
                    existing.pending_drained_gen = None;
                    if let Some(gen) = bridge_gen {
                        existing.bridge_generation =
                            Some(existing.bridge_generation.map_or(gen, |cur| cur.max(gen)));
                    }
                } else if existing.in_flight_plays == 0
                    && (!existing.confirmed_accepted
                        || (existing.pending_drained_gen.is_some()
                            && existing.pending_drained_gen == existing.bridge_generation))
                {
                    hub.owner = None;
                }
                FinishPlayOutcome::Active
            }
            Some(other) if same_owner(&other.scope, scope) => FinishPlayOutcome::RevokedSuperseded,
            _ => FinishPlayOutcome::RevokedNeedsStop,
        }
    }

    /// Finalizes an errored, timed-out, consent-muted, or cancelled `PlayPcm` call.
    /// Returns `true` when the caller should issue a bridge stop for `scope` (never
    /// returning `true` if the same `(plugin_id, generation)` has already advanced
    /// to a newer `claim_epoch`).
    pub(crate) fn finish_play_pcm_abort(
        &self,
        scope: &DesktopLeaseScope,
        claim_epoch: u64,
        force_clear: bool,
    ) -> bool {
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match hub.owner.as_mut() {
            Some(existing)
                if existing.epoch == claim_epoch && same_owner(&existing.scope, scope) =>
            {
                existing.in_flight_plays = existing.in_flight_plays.saturating_sub(1);
                let drained_while_inflight = existing.pending_drained_gen.is_some()
                    && existing.pending_drained_gen == existing.bridge_generation;
                if force_clear
                    || (existing.in_flight_plays == 0
                        && (!existing.confirmed_accepted || drained_while_inflight))
                {
                    hub.owner = None;
                }
                force_clear
            }
            Some(other) if same_owner(&other.scope, scope) => false,
            _ => force_clear,
        }
    }

    /// Clears `playback_owner` ONLY when no `PlayPcm` RPC is in flight and the
    /// Electron notification's `(generation, plugin_id, lease_generation)` matches
    /// the current owner's active playback generation. If a sibling `PlayPcm` is
    /// currently in flight for the matching generation, records `pending_drained_gen`
    /// so an immediate bridge error on that sibling does not strand ownership.
    pub(crate) fn handle_playback_drained_notification(&self, params: &Value) -> bool {
        let Some(notif_gen) = params.get("generation").and_then(Value::as_u64) else {
            return false;
        };
        let Some(notif_plugin_id) = params.get("plugin_id").and_then(Value::as_str) else {
            return false;
        };
        let Some(notif_lease_gen) = params.get("lease_generation").and_then(Value::as_u64) else {
            return false;
        };
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(state) = hub.owner.as_mut() else {
            return false;
        };
        if state.scope.plugin_id != notif_plugin_id
            || state.scope.generation != notif_lease_gen
            || state.bridge_generation != Some(notif_gen)
        {
            return false;
        }
        if state.in_flight_plays > 0 {
            state.pending_drained_gen = Some(notif_gen);
            return false;
        }
        hub.owner = None;
        true
    }

    /// Enforces owner match on `StopPlayback`, clearing ownership if owned by `scope`.
    pub(crate) fn clear_playback_owner_for_scope(
        &self,
        scope: &DesktopLeaseScope,
    ) -> Result<bool, String> {
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match hub.owner.as_ref() {
            Some(existing) if !same_owner(&existing.scope, scope) => Err(format!(
                "desktop audio playback is owned by {}:{}",
                existing.scope.plugin_id, existing.scope.generation
            )),
            Some(_) => {
                hub.owner = None;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    pub(crate) fn clear_playback_generation(
        &self,
        plugin_id: &str,
        generation: u64,
    ) -> Option<DesktopLeaseScope> {
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hub.owner.as_ref().is_some_and(|cur| {
            cur.scope.plugin_id == plugin_id && cur.scope.generation == generation
        }) {
            hub.owner.take().map(|state| state.scope)
        } else {
            None
        }
    }

    pub(crate) fn clear_playback_plugin(&self, plugin_id: &str) -> Option<DesktopLeaseScope> {
        let mut hub = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if hub
            .owner
            .as_ref()
            .is_some_and(|cur| cur.scope.plugin_id == plugin_id)
        {
            hub.owner.take().map(|state| state.scope)
        } else {
            None
        }
    }

    pub(crate) fn take_any_playback_owner(&self) -> Option<DesktopLeaseScope> {
        self.playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .owner
            .take()
            .map(|state| state.scope)
    }
}

struct PendingPlayPcmGuard {
    armed: bool,
    claim_epoch: u64,
    scope: DesktopLeaseScope,
    hub: Arc<AudioStreamHub>,
    bridge: Arc<dyn SurfaceBridgeTransport>,
}

impl PendingPlayPcmGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PendingPlayPcmGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let should_stop = self
            .hub
            .finish_play_pcm_abort(&self.scope, self.claim_epoch, true);
        if should_stop && self.bridge.is_connected() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                let bridge = Arc::clone(&self.bridge);
                let scope = self.scope.clone();
                handle.spawn(async move {
                    let _ = tokio::time::timeout(
                        PLAYBACK_STOP_TIMEOUT,
                        bridge.request("capture.audio_stop_playback", Some(&scope), json!({})),
                    )
                    .await;
                });
            }
        }
    }
}

impl DesktopControlPort {
    pub(crate) async fn execute_play_pcm(
        &self,
        scope: DesktopLeaseScope,
        sample_rate_hz: u32,
        channels: u8,
        pcm_le_base64: String,
    ) -> RuntimeResult<DesktopAudioResponse> {
        if channels != 1 || !(8_000..=48_000).contains(&sample_rate_hz) {
            return Ok(DesktopAudioResponse::err(
                "invalid_audio_playback_format: expected mono PCM16 at 8000..=48000 Hz",
            ));
        }
        let clean = pcm_le_base64.trim();
        if clean.is_empty() {
            return Ok(DesktopAudioResponse::err("empty_audio_playback_frame"));
        }
        if clean.len() > MAX_PLAYBACK_BASE64_LEN {
            return Ok(DesktopAudioResponse::err("audio_playback_frame_too_large"));
        }
        let Ok(decoded) = BASE64_STANDARD.decode(clean) else {
            return Ok(DesktopAudioResponse::err("invalid_audio_playback_base64"));
        };
        if decoded.is_empty()
            || !decoded.len().is_multiple_of(2)
            || decoded.len() > MAX_PLAYBACK_PCM_BYTES
        {
            return Ok(DesktopAudioResponse::err(
                "invalid_audio_playback_pcm16_length",
            ));
        }

        // Capture mute epoch BEFORE locking playback_owner so claim_playback_owner
        // strictly linearizes with consent_request()'s acquire_audio_mute() +
        // take_any_playback_owner() without any pre-claim TOCTOU window.
        let mute_epoch = self.consent.audio_mute_epoch();
        let claim_epoch = match self
            .audio
            .claim_playback_owner(&scope, &self.consent, mute_epoch)
        {
            Ok(ClaimPlaybackOutcome::MutedByConsent) => {
                return Ok(DesktopAudioResponse::ok(json!({
                    "accepted": false,
                    "muted_by_consent": true,
                    "sample_rate_hz": sample_rate_hz,
                    "channels": channels,
                })));
            }
            Ok(ClaimPlaybackOutcome::Claimed { epoch }) => epoch,
            Err(err) => return Ok(DesktopAudioResponse::err(err)),
        };

        if !self.bridge.is_connected() {
            let _ = self.audio.finish_play_pcm_abort(&scope, claim_epoch, false);
            return Ok(DesktopAudioResponse::err(
                "desktop_surface_bridge_disconnected",
            ));
        }

        // Arm cancel-safety guard BEFORE awaiting bridge RPC so dropping the
        // future mid-flight releases ownership and silences Electron playback.
        let mut pending_guard = PendingPlayPcmGuard {
            armed: true,
            claim_epoch,
            scope: scope.clone(),
            hub: Arc::clone(&self.audio),
            bridge: Arc::clone(&self.bridge),
        };

        // Ensure bridge notification pump is running so `capture.audio_playback_drained`
        // and `epoch.bump` notifications are handled even when mic capture is not open.
        self.audio.ensure_pump(&self.bridge, &self.consent);

        let rpc_res = tokio::time::timeout(
            PLAYBACK_RPC_TIMEOUT,
            self.bridge.request(
                "capture.audio_play",
                Some(&scope),
                json!({
                    "sample_rate_hz": sample_rate_hz,
                    "channels": 1,
                    "pcm_base64": clean,
                }),
            ),
        )
        .await;

        let bridge_data = match rpc_res {
            Ok(Ok(data)) => data,
            Ok(Err(err)) => {
                let _ = self.audio.finish_play_pcm_abort(&scope, claim_epoch, false);
                pending_guard.disarm();
                return Ok(DesktopAudioResponse::err(err));
            }
            Err(_) => {
                let should_stop = self.audio.finish_play_pcm_abort(&scope, claim_epoch, true);
                if should_stop {
                    self.stop_playback_on_bridge(Some(scope)).await;
                }
                pending_guard.disarm();
                return Ok(DesktopAudioResponse::err("audio_playback_bridge_timeout"));
            }
        };

        // Defense-in-depth: if an Approval Window opened while capture.audio_play was in flight,
        // stop speaker playback immediately and report consent suppression.
        if self.consent.audio_muted() || self.consent.audio_mute_epoch() != mute_epoch {
            let should_stop = self.audio.finish_play_pcm_abort(&scope, claim_epoch, true);
            if should_stop {
                self.stop_playback_on_bridge(Some(scope)).await;
            }
            pending_guard.disarm();
            return Ok(DesktopAudioResponse::ok(json!({
                "accepted": false,
                "muted_by_consent": true,
                "sample_rate_hz": sample_rate_hz,
                "channels": channels,
            })));
        }

        let accepted = bridge_data
            .get("accepted")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let bridge_gen = bridge_data.get("generation").and_then(Value::as_u64);
        match self
            .audio
            .finish_play_pcm_ok(&scope, claim_epoch, bridge_gen, accepted)
        {
            FinishPlayOutcome::Active => {
                pending_guard.disarm();
            }
            FinishPlayOutcome::RevokedNeedsStop => {
                if accepted {
                    self.stop_playback_on_bridge(Some(scope)).await;
                }
                pending_guard.disarm();
                return Ok(DesktopAudioResponse::ok(json!({
                    "accepted": false,
                    "stopped": true,
                    "sample_rate_hz": sample_rate_hz,
                    "channels": channels,
                })));
            }
            FinishPlayOutcome::RevokedSuperseded => {
                pending_guard.disarm();
                return Ok(DesktopAudioResponse::ok(json!({
                    "accepted": false,
                    "stopped": true,
                    "sample_rate_hz": sample_rate_hz,
                    "channels": channels,
                })));
            }
        }

        let mut payload = match bridge_data {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        payload.insert("accepted".into(), json!(accepted));
        payload.insert("sample_rate_hz".into(), json!(sample_rate_hz));
        payload.insert("channels".into(), json!(channels));
        payload.insert("byte_length".into(), json!(decoded.len()));
        Ok(DesktopAudioResponse::ok(Value::Object(payload)))
    }

    pub(crate) async fn execute_stop_playback(
        &self,
        scope: DesktopLeaseScope,
    ) -> RuntimeResult<DesktopAudioResponse> {
        let was_active = match self.audio.clear_playback_owner_for_scope(&scope) {
            Ok(flag) => flag,
            Err(err) => return Ok(DesktopAudioResponse::err(err)),
        };
        self.stop_playback_on_bridge(Some(scope)).await;
        Ok(DesktopAudioResponse::ok(json!({
            "stopped": true,
            "was_active": was_active,
        })))
    }

    pub(crate) async fn stop_playback_on_bridge(&self, scope: Option<DesktopLeaseScope>) {
        let Some(scope) = scope else {
            return;
        };
        if !self.bridge.is_connected() {
            return;
        }
        let _ = tokio::time::timeout(
            PLAYBACK_STOP_TIMEOUT,
            self.bridge
                .request("capture.audio_stop_playback", Some(&scope), json!({})),
        )
        .await;
    }
}
