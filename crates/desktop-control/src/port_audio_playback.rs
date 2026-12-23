//! Host-managed mono PCM16 speaker playback bridge forwarding, single-owner
//! lease isolation, and Approval-Window silence enforcement for [`DesktopControlPort`].

use std::time::Duration;

use agistack_runtime::{DesktopAudioResponse, DesktopLeaseScope, RuntimeResult};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::port::audio::AudioStreamHub;
use crate::port::DesktopControlPort;

pub(crate) const MAX_PLAYBACK_PCM_BYTES: usize = 128 * 1024;
pub(crate) const MAX_PLAYBACK_BASE64_LEN: usize = MAX_PLAYBACK_PCM_BYTES.div_ceil(3) * 4 + 16;
const PLAYBACK_RPC_TIMEOUT: Duration = Duration::from_secs(3);
const PLAYBACK_STOP_TIMEOUT: Duration = Duration::from_secs(2);

fn same_owner(a: &DesktopLeaseScope, b: &DesktopLeaseScope) -> bool {
    a.plugin_id == b.plugin_id && a.generation == b.generation
}

impl AudioStreamHub {
    pub(crate) fn is_playback_active(&self) -> bool {
        self.playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    /// Atomically claims or re-confirms single-owner playback exclusivity.
    /// Returns `Ok(true)` if newly claimed, `Ok(false)` if already owned by the same
    /// `(plugin_id, generation)`, or `Err` if another plugin/generation owns playback.
    pub(crate) fn claim_playback_owner(&self, scope: &DesktopLeaseScope) -> Result<bool, String> {
        let mut guard = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            if !same_owner(existing, scope) {
                return Err(format!(
                    "desktop audio playback is already owned by {}:{}",
                    existing.plugin_id, existing.generation
                ));
            }
            return Ok(false);
        }
        *guard = Some(scope.clone());
        Ok(true)
    }

    pub(crate) fn release_playback_owner_if_matching(&self, scope: &DesktopLeaseScope) {
        let mut guard = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|cur| same_owner(cur, scope)) {
            *guard = None;
        }
    }

    /// Enforces owner match on `StopPlayback`, clearing ownership if owned by `scope`.
    pub(crate) fn clear_playback_owner_for_scope(
        &self,
        scope: &DesktopLeaseScope,
    ) -> Result<bool, String> {
        let mut guard = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        match guard.as_ref() {
            Some(existing) if !same_owner(existing, scope) => Err(format!(
                "desktop audio playback is owned by {}:{}",
                existing.plugin_id, existing.generation
            )),
            Some(_) => {
                *guard = None;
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
        let mut guard = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard
            .as_ref()
            .is_some_and(|cur| cur.plugin_id == plugin_id && cur.generation == generation)
        {
            guard.take()
        } else {
            None
        }
    }

    pub(crate) fn clear_playback_plugin(&self, plugin_id: &str) -> Option<DesktopLeaseScope> {
        let mut guard = self
            .playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.as_ref().is_some_and(|cur| cur.plugin_id == plugin_id) {
            guard.take()
        } else {
            None
        }
    }

    pub(crate) fn take_any_playback_owner(&self) -> Option<DesktopLeaseScope> {
        self.playback_owner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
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

        // Capture mute epoch BEFORE checking audio_muted so any concurrent Approval Window
        // opening mid-RPC is detected after the bridge await and silenced immediately.
        let mute_epoch = self.consent.audio_mute_epoch();
        if self.consent.audio_muted() {
            return Ok(DesktopAudioResponse::ok(json!({
                "accepted": false,
                "muted_by_consent": true,
                "sample_rate_hz": sample_rate_hz,
                "channels": channels,
            })));
        }

        let newly_claimed = match self.audio.claim_playback_owner(&scope) {
            Ok(flag) => flag,
            Err(err) => return Ok(DesktopAudioResponse::err(err)),
        };

        if !self.bridge.is_connected() {
            if newly_claimed {
                self.audio.release_playback_owner_if_matching(&scope);
            }
            return Ok(DesktopAudioResponse::err(
                "desktop_surface_bridge_disconnected",
            ));
        }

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
                if newly_claimed {
                    self.audio.release_playback_owner_if_matching(&scope);
                }
                return Ok(DesktopAudioResponse::err(err));
            }
            Err(_) => {
                if newly_claimed {
                    self.audio.release_playback_owner_if_matching(&scope);
                }
                return Ok(DesktopAudioResponse::err("audio_playback_bridge_timeout"));
            }
        };

        // Defense-in-depth: if an Approval Window opened while capture.audio_play was in flight,
        // stop speaker playback immediately and report consent suppression.
        if self.consent.audio_muted() || self.consent.audio_mute_epoch() != mute_epoch {
            self.audio.release_playback_owner_if_matching(&scope);
            self.stop_playback_on_bridge(Some(scope)).await;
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
        if !accepted && newly_claimed {
            self.audio.release_playback_owner_if_matching(&scope);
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
