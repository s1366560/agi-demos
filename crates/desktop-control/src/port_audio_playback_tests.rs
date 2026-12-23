use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    DesktopAudioRequest, DesktopConsentProposal, DesktopLeaseScope, PrincipalContext,
    ScopedDesktopPort,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};

use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeNotification, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::DesktopNativeDriver;
use crate::driver_fake::FakeDesktopDriver;
use crate::port::DesktopControlPort;

fn make_scope(plugin: &str, generation: u64, seq: u64) -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: plugin.into(),
        generation,
        lease_id: format!("{plugin}:{generation}:{seq}"),
    }
}

fn sample_pcm_b64(sample_count: usize) -> String {
    let mut pcm = Vec::with_capacity(sample_count * 2);
    for i in 0..sample_count {
        let s: i16 = if i % 2 == 0 { 1200 } else { -1200 };
        pcm.extend_from_slice(&s.to_le_bytes());
    }
    BASE64_STANDARD.encode(&pcm)
}

#[tokio::test]
async fn play_pcm_forwards_validated_pcm16_to_bridge_and_rejects_bad_format_or_cross_plugin_hijack()
{
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    bridge.set_handler(Arc::new(|method, _scope, _params| match method {
        "capture.audio_play" => Ok(json!({ "ok": true, "accepted": true, "generation": 1 })),
        _ => Ok(json!({ "ok": true, "stopped": true })),
    }));
    let port = DesktopControlPort::new(
        arbiter,
        consent,
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );

    let principal = PrincipalContext::local_desktop();
    let scope_a = make_scope("agistack.opensky", 1, 1);
    let scope_a_g2 = make_scope("agistack.opensky", 2, 1);
    let scope_b = make_scope("agistack.other", 1, 1);

    // 1. Invalid base64, odd byte length, empty payload, and bad rate/channels fail closed without touching bridge.
    let bad_b64 = port
        .audio_call(
            &principal,
            scope_a.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: "%%%not-base64%%%".into(),
            },
        )
        .await
        .expect("bad base64 response");
    assert!(!bad_b64.ok);

    let odd_pcm = port
        .audio_call(
            &principal,
            scope_a.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: BASE64_STANDARD.encode([1u8, 2, 3]),
            },
        )
        .await
        .expect("odd pcm response");
    assert!(!odd_pcm.ok);

    let empty_pcm = port
        .audio_call(
            &principal,
            scope_a.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: "   ".into(),
            },
        )
        .await
        .expect("empty pcm response");
    assert!(!empty_pcm.ok);

    assert!(
        bridge.recorded_calls().is_empty(),
        "rejected playback formats must never invoke Electron bridge"
    );

    // 2. Valid 24kHz mono PCM16 forwards `capture.audio_play` with lease scope.
    let pcm_b64 = sample_pcm_b64(480);
    let ok_res = port
        .audio_call(
            &principal,
            scope_a.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: pcm_b64.clone(),
            },
        )
        .await
        .expect("valid play response");
    assert!(ok_res.ok, "valid PlayPcm must succeed: {:?}", ok_res.error);
    assert_eq!(ok_res.data["accepted"], json!(true));
    assert_eq!(ok_res.data["sample_rate_hz"], json!(24_000));

    let play_call = bridge
        .recorded_calls()
        .into_iter()
        .find(|c| c.method == "capture.audio_play")
        .expect("Host must forward capture.audio_play to SurfaceBridge");
    assert_eq!(play_call.params["sample_rate_hz"], json!(24_000));
    assert_eq!(play_call.params["channels"], json!(1));
    assert_eq!(play_call.params["pcm_base64"], json!(pcm_b64));
    assert_eq!(
        play_call.scope.as_ref().map(|s| s.plugin_id.as_str()),
        Some("agistack.opensky")
    );

    // 3. QueryDevices advertises output speaker and playback_active == true.
    let devices = port
        .audio_call(
            &principal,
            scope_a.clone(),
            DesktopAudioRequest::QueryDevices,
        )
        .await
        .expect("query devices");
    assert!(devices.ok);
    assert!(devices.data["output"]
        .as_array()
        .is_some_and(|a| !a.is_empty()));
    assert_eq!(devices.data["playback_active"], json!(true));

    // 4. Cross-plugin AND cross-generation PlayPcm/StopPlayback fail closed while Plugin A gen 1 owns playback.
    let hijack_play = port
        .audio_call(
            &principal,
            scope_b.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(160),
            },
        )
        .await
        .expect("hijack play response");
    assert!(!hijack_play.ok, "cross-plugin PlayPcm must be denied");

    let hijack_gen_play = port
        .audio_call(
            &principal,
            scope_a_g2,
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(160),
            },
        )
        .await
        .expect("cross-gen play response");
    assert!(
        !hijack_gen_play.ok,
        "cross-generation PlayPcm must be denied"
    );

    let hijack_stop = port
        .audio_call(
            &principal,
            scope_b.clone(),
            DesktopAudioRequest::StopPlayback,
        )
        .await
        .expect("hijack stop response");
    assert!(!hijack_stop.ok, "cross-plugin StopPlayback must be denied");

    // 5. Bridge `capture.audio_playback_drained` clears playback owner ONLY when metadata matches.
    bridge.emit_notification(
        "capture.audio_playback_drained",
        json!({
            "generation": 1,
            "plugin_id": "agistack.opensky",
            "lease_generation": 1,
        }),
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let dev = port
            .audio_call(
                &principal,
                scope_b.clone(),
                DesktopAudioRequest::QueryDevices,
            )
            .await
            .expect("query devices");
        if dev.data["playback_active"] == json!(false) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "playback_active did not clear after capture.audio_playback_drained"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let ok_b = port
        .audio_call(
            &principal,
            scope_b.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 16_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(160),
            },
        )
        .await
        .expect("plugin B play after drain");
    assert!(ok_b.ok);
}

#[tokio::test]
async fn stale_drained_notification_cannot_clear_newer_generation_or_bypass_consent_stop() {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let gen_counter = Arc::new(AtomicU64::new(0));
    let gen_clone = Arc::clone(&gen_counter);
    bridge.set_handler(Arc::new(move |method, _scope, _params| match method {
        "capture.audio_play" => {
            let gen = gen_clone.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(json!({ "ok": true, "accepted": true, "generation": gen }))
        }
        "consent.request" => Ok(json!({ "approved": false, "reason": "user_denied" })),
        _ => Ok(json!({ "ok": true, "stopped": true })),
    }));
    let port = DesktopControlPort::new(
        arbiter,
        consent,
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );

    let principal = PrincipalContext::local_desktop();
    let scope = make_scope("agistack.opensky", 1, 1);

    // Chunk 1 -> generation 1; Chunk 2 -> generation 2.
    assert!(
        port.audio_call(
            &principal,
            scope.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(240),
            },
        )
        .await
        .expect("chunk 1")
        .ok
    );
    assert!(
        port.audio_call(
            &principal,
            scope.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(240),
            },
        )
        .await
        .expect("chunk 2")
        .ok
    );

    // Stale generation-1 drained notification AND malformed/missing-owner drained notification MUST be ignored.
    bridge.emit_notification(
        "capture.audio_playback_drained",
        json!({ "generation": 1, "plugin_id": "agistack.opensky", "lease_generation": 1 }),
    );
    bridge.emit_notification("capture.audio_playback_drained", json!({ "generation": 2 }));
    bridge.emit_notification(
        "capture.audio_playback_drained",
        json!({ "generation": 2, "plugin_id": "agistack.other", "lease_generation": 1 }),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;

    let dev = port
        .audio_call(&principal, scope.clone(), DesktopAudioRequest::QueryDevices)
        .await
        .expect("query devices");
    assert_eq!(
        dev.data["playback_active"],
        json!(true),
        "stale or mismatched drained notifications must never clear active playback owner"
    );

    // Because playback_owner stayed intact, consent_request MUST still dispatch capture.audio_stop_playback before consent.request.
    let _ = port
        .consent_request(
            &principal,
            scope,
            DesktopConsentProposal {
                title: "Confirm action?".into(),
                summary: "Click button".into(),
                action_kind: "click".into(),
                preview_image_base64: None,
                request_hash: "hash-stale-drain".into(),
                timeout_ms: Some(5_000),
                requires_scroll: true,
            },
        )
        .await
        .expect("consent verdict");

    let calls = bridge.recorded_calls();
    let stop_idx = calls
        .iter()
        .position(|c| c.method == "capture.audio_stop_playback")
        .expect(
            "consent_request must still dispatch capture.audio_stop_playback after stale drain",
        );
    let consent_idx = calls
        .iter()
        .position(|c| c.method == "consent.request")
        .expect("consent.request recorded");
    assert!(stop_idx < consent_idx);
}

#[tokio::test]
async fn play_pcm_suppressed_and_active_playback_stopped_immediately_when_approval_window_opens() {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    bridge.set_handler(Arc::new(|method, _scope, _params| match method {
        "consent.request" => Ok(json!({ "approved": false, "reason": "user_denied" })),
        _ => Ok(json!({ "ok": true, "accepted": true, "generation": 1, "stopped": true })),
    }));
    let port = DesktopControlPort::new(
        arbiter,
        Arc::clone(&consent),
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );

    let principal = PrincipalContext::local_desktop();
    let scope = make_scope("agistack.opensky", 1, 2);

    // Start speaker playback while no Approval Window is open.
    let first = port
        .audio_call(
            &principal,
            scope.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(480),
            },
        )
        .await
        .expect("initial play");
    assert!(first.ok);
    assert_eq!(first.data["accepted"], json!(true));

    // Opening an Approval Window via consent_request must stop active playback immediately.
    let _verdict = port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Delete file?".into(),
                summary: "Click Delete button".into(),
                action_kind: "click".into(),
                preview_image_base64: None,
                request_hash: "hash-playback-silence".into(),
                timeout_ms: Some(5_000),
                requires_scroll: true,
            },
        )
        .await
        .expect("consent verdict");

    let calls = bridge.recorded_calls();
    let stop_idx = calls
        .iter()
        .position(|c| c.method == "capture.audio_stop_playback")
        .expect("consent_request must immediately dispatch capture.audio_stop_playback");
    let consent_idx = calls
        .iter()
        .position(|c| c.method == "consent.request")
        .expect("consent.request recorded");
    assert!(
        stop_idx < consent_idx,
        "capture.audio_stop_playback must be dispatched before awaiting consent.request"
    );

    // While an Approval Window mute guard is held, PlayPcm is suppressed inside Host without touching bridge.
    let play_calls_before = bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.audio_play")
        .count();
    let mute_guard = consent.acquire_audio_mute();
    let suppressed = port
        .audio_call(
            &principal,
            scope.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(480),
            },
        )
        .await
        .expect("suppressed play response");
    assert!(suppressed.ok);
    assert_eq!(suppressed.data["accepted"], json!(false));
    assert_eq!(suppressed.data["muted_by_consent"], json!(true));
    let play_calls_during = bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.audio_play")
        .count();
    assert_eq!(
        play_calls_before, play_calls_during,
        "PlayPcm must never reach Electron while Approval Window is open"
    );

    // After Approval Window closes, playback resumes cleanly.
    drop(mute_guard);
    let resumed = port
        .audio_call(
            &principal,
            scope,
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(480),
            },
        )
        .await
        .expect("resumed play response");
    assert!(resumed.ok);
    assert_eq!(resumed.data["accepted"], json!(true));
}

struct BlockingPlayBridge {
    inner: Arc<FakeSurfaceBridge>,
    play_entered: Arc<Notify>,
    play_release: Arc<Notify>,
}

#[async_trait]
impl SurfaceBridgeTransport for BlockingPlayBridge {
    async fn request(
        &self,
        method: &str,
        scope: Option<&DesktopLeaseScope>,
        params: Value,
    ) -> Result<Value, String> {
        let res = self.inner.request(method, scope, params).await;
        if method == "capture.audio_play" {
            self.play_entered.notify_waiters();
            self.play_release.notified().await;
            return Ok(json!({ "ok": true, "accepted": true, "generation": 1 }));
        }
        res
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.inner.subscribe_notifications()
    }
}

fn make_test_port(
    bridge: Arc<dyn SurfaceBridgeTransport>,
) -> (Arc<ConsentTokenRegistry>, Arc<DesktopControlPort>) {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let port = Arc::new(DesktopControlPort::new(
        arbiter,
        Arc::clone(&consent),
        driver as Arc<dyn DesktopNativeDriver>,
        bridge,
    ));
    (consent, port)
}

#[tokio::test]
async fn cancelled_play_pcm_future_releases_owner_and_dispatches_bridge_stop() {
    let inner = Arc::new(FakeSurfaceBridge::new());
    let play_entered = Arc::new(Notify::new());
    let play_release = Arc::new(Notify::new());
    let bridge = Arc::new(BlockingPlayBridge {
        inner: Arc::clone(&inner),
        play_entered: Arc::clone(&play_entered),
        play_release: Arc::clone(&play_release),
    });
    let (_consent, port) = make_test_port(bridge as Arc<dyn SurfaceBridgeTransport>);

    let principal = PrincipalContext::local_desktop();
    let scope_a = make_scope("agistack.opensky", 1, 1);
    let scope_b = make_scope("agistack.other", 1, 1);

    let entered = play_entered.notified();
    tokio::pin!(entered);
    let port_clone = Arc::clone(&port);
    let p_clone = principal.clone();
    let s_clone = scope_a.clone();
    let task = tokio::spawn(async move {
        let _ = port_clone
            .audio_call(
                &p_clone,
                s_clone,
                DesktopAudioRequest::PlayPcm {
                    sample_rate_hz: 24_000,
                    channels: 1,
                    pcm_le_base64: sample_pcm_b64(480),
                },
            )
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), entered)
        .await
        .expect("capture.audio_play reached bridge");

    // Cancel the in-flight PlayPcm future mid-await: PendingPlayPcmGuard must release ownership
    // and dispatch capture.audio_stop_playback automatically.
    task.abort();
    let _ = task.await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if inner
            .recorded_calls()
            .iter()
            .filter(|c| c.method == "capture.audio_stop_playback")
            .count()
            >= 1
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "PendingPlayPcmGuard must dispatch capture.audio_stop_playback on drop"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let dev = port
        .audio_call(&principal, scope_b, DesktopAudioRequest::QueryDevices)
        .await
        .expect("query after cancel");
    assert_eq!(
        dev.data["playback_active"],
        json!(false),
        "cancelled PlayPcm must release playback ownership cleanly"
    );
}

#[tokio::test]
async fn escape_hotkey_racing_in_flight_play_pcm_dispatches_defense_stop() {
    let inner = Arc::new(FakeSurfaceBridge::new());
    let play_entered = Arc::new(Notify::new());
    let play_release = Arc::new(Notify::new());
    let bridge = Arc::new(BlockingPlayBridge {
        inner: Arc::clone(&inner),
        play_entered: Arc::clone(&play_entered),
        play_release: Arc::clone(&play_release),
    });
    let (_consent, port) = make_test_port(bridge as Arc<dyn SurfaceBridgeTransport>);

    let principal = PrincipalContext::local_desktop();
    let scope = make_scope("agistack.opensky", 1, 1);

    let entered = play_entered.notified();
    tokio::pin!(entered);
    let port_clone = Arc::clone(&port);
    let p_clone = principal.clone();
    let s_clone = scope.clone();
    let play_task = tokio::spawn(async move {
        port_clone
            .audio_call(
                &p_clone,
                s_clone,
                DesktopAudioRequest::PlayPcm {
                    sample_rate_hz: 24_000,
                    channels: 1,
                    pcm_le_base64: sample_pcm_b64(480),
                },
            )
            .await
            .expect("play response")
    });
    tokio::time::timeout(Duration::from_secs(2), entered)
        .await
        .expect("capture.audio_play entered bridge");

    // Trigger escape_hotkey while capture.audio_play is still in flight; pump clears owner and sends stop #1.
    inner.emit_notification(
        "epoch.bump",
        json!({ "reason": "escape_hotkey", "epoch": 2 }),
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while inner
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.audio_stop_playback")
        .count()
        < 1
    {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Now let the racing capture.audio_play resolve accepted=true; Host MUST detect claim_epoch revocation,
    // dispatch defense-in-depth capture.audio_stop_playback (#2), and report accepted=false, stopped=true.
    play_release.notify_waiters();
    let resp = play_task.await.expect("join play task");
    assert!(resp.ok);
    assert_eq!(resp.data["accepted"], json!(false));
    assert_eq!(resp.data["stopped"], json!(true));
    assert!(
        inner
            .recorded_calls()
            .iter()
            .filter(|c| c.method == "capture.audio_stop_playback")
            .count()
            >= 2,
        "revoked in-flight PlayPcm must send defense-in-depth capture.audio_stop_playback"
    );
}

#[tokio::test]
async fn stop_playback_escape_release_and_revoke_teardown_active_playback_on_bridge() {
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let (_consent, port) = make_test_port(Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>);

    let principal = PrincipalContext::local_desktop();
    let scope_g1 = make_scope("agistack.opensky", 1, 1);

    // 1. Explicit StopPlayback forwards capture.audio_stop_playback.
    let res = port
        .audio_call(
            &principal,
            scope_g1.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(240),
            },
        )
        .await
        .expect("play g1");
    assert!(res.ok);

    let stopped = port
        .audio_call(
            &principal,
            scope_g1.clone(),
            DesktopAudioRequest::StopPlayback,
        )
        .await
        .expect("stop g1");
    assert!(stopped.ok);
    assert_eq!(stopped.data["stopped"], json!(true));
    assert_eq!(
        bridge
            .recorded_calls()
            .iter()
            .filter(|c| c.method == "capture.audio_stop_playback")
            .count(),
        1
    );

    // 2. Escape epoch.bump stops active playback immediately.
    let res2 = port
        .audio_call(
            &principal,
            scope_g1.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(240),
            },
        )
        .await
        .expect("play before escape");
    assert!(res2.ok);
    bridge.emit_notification(
        "epoch.bump",
        json!({ "reason": "escape_hotkey", "epoch": 2 }),
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if bridge
            .recorded_calls()
            .iter()
            .filter(|c| c.method == "capture.audio_stop_playback")
            .count()
            >= 2
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "escape_hotkey must dispatch capture.audio_stop_playback"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // 3. release_plugin_generation clears playback owner and stops playback for matching generation.
    let scope_g2 = make_scope("agistack.opensky", 2, 1);
    assert!(
        port.audio_call(
            &principal,
            scope_g2.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(240),
            },
        )
        .await
        .expect("play g2")
        .ok
    );
    port.release_plugin_generation("agistack.opensky", 2)
        .await
        .expect("release g2");
    let dev_after_rel = port
        .audio_call(&principal, scope_g2, DesktopAudioRequest::QueryDevices)
        .await
        .expect("query after release");
    assert_eq!(dev_after_rel.data["playback_active"], json!(false));

    // 4. revoke_plugin clears playback owner and stops playback.
    let scope_g3 = make_scope("agistack.opensky", 3, 1);
    assert!(
        port.audio_call(
            &principal,
            scope_g3.clone(),
            DesktopAudioRequest::PlayPcm {
                sample_rate_hz: 24_000,
                channels: 1,
                pcm_le_base64: sample_pcm_b64(240),
            },
        )
        .await
        .expect("play g3")
        .ok
    );
    port.revoke_plugin("agistack.opensky")
        .await
        .expect("revoke plugin");
    let dev_after_rev = port
        .audio_call(&principal, scope_g3, DesktopAudioRequest::QueryDevices)
        .await
        .expect("query after revoke");
    assert_eq!(dev_after_rev.data["playback_active"], json!(false));
    assert!(
        bridge
            .recorded_calls()
            .iter()
            .filter(|c| c.method == "capture.audio_stop_playback")
            .count()
            >= 4
    );
}
