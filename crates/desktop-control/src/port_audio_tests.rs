//! Security and lifecycle tests for [`DesktopControlPort`] audio streaming
//! and the hard Host approval mute lock (Review Focus #2).

use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    DesktopAudioOpenRequest, DesktopAudioRequest, DesktopConsentProposal, DesktopLeaseScope,
    PrincipalContext, ScopedDesktopPort,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::json;
use tokio::sync::Notify;

use super::DesktopControlPort;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::DesktopNativeDriver;
use crate::driver_fake::FakeDesktopDriver;

fn audio_scope(plugin_id: &str, generation: u64) -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: plugin_id.into(),
        generation,
        lease_id: format!("{plugin_id}:{generation}:audio"),
    }
}

fn make_pcm16_frame(amplitude: i16, samples: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples * 2);
    for i in 0..samples {
        let sample = if i % 2 == 0 { amplitude } else { -amplitude };
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn make_test_port() -> (
    Arc<DesktopControlPort>,
    Arc<ConsentTokenRegistry>,
    Arc<FakeSurfaceBridge>,
) {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let port = Arc::new(DesktopControlPort::new(
        arbiter,
        Arc::clone(&consent),
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));
    (port, consent, bridge)
}

fn mono_req(sample_rate_hz: u32) -> DesktopAudioOpenRequest {
    DesktopAudioOpenRequest {
        sample_rate_hz,
        channels: 1,
        frame_ms: 20,
    }
}

#[tokio::test]
async fn host_drops_all_mic_pcm_frames_while_approval_window_is_open() {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());

    let consent_entered = Arc::new(Notify::new());
    let consent_release = Arc::new(Notify::new());
    let entered_for_bridge = Arc::clone(&consent_entered);
    let release_for_bridge = Arc::clone(&consent_release);

    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "capture.audio_start" => Ok(json!({
            "ok": true,
            "session_id": params.get("session_id").cloned().unwrap_or_else(|| json!("aud-test")),
            "status": "streaming",
        })),
        "capture.audio_stop" => Ok(json!({ "ok": true, "stopped": true })),
        "consent.request" => {
            entered_for_bridge.notify_one();
            // Block inside a dedicated std thread waiter? No: FakeSurfaceBridge handler is sync,
            // so we use a condvar/channel or handle async consent separately below.
            let _ = &release_for_bridge;
            Ok(json!({ "approved": true }))
        }
        _ => Ok(json!({ "ok": true })),
    }));

    // Use a real async-blocking bridge wrapper so consent_request stays actively open across awaits!
    struct BlockingConsentBridge {
        inner: Arc<FakeSurfaceBridge>,
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl SurfaceBridgeTransport for BlockingConsentBridge {
        async fn request(
            &self,
            method: &str,
            scope: Option<&DesktopLeaseScope>,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            if method == "consent.request" {
                self.entered.notify_one();
                self.release.notified().await;
                return Ok(json!({ "approved": true, "reason": "physical_click" }));
            }
            self.inner.request(method, scope, params).await
        }

        fn subscribe_notifications(
            &self,
        ) -> tokio::sync::broadcast::Receiver<crate::bridge_client::SurfaceBridgeNotification>
        {
            self.inner.subscribe_notifications()
        }

        fn is_connected(&self) -> bool {
            self.inner.is_connected()
        }
    }

    let blocking_bridge = Arc::new(BlockingConsentBridge {
        inner: Arc::clone(&bridge),
        entered: Arc::clone(&consent_entered),
        release: Arc::clone(&consent_release),
    });

    let port = Arc::new(DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::clone(&consent),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&blocking_bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));

    let principal = PrincipalContext::local_desktop();
    let scope = audio_scope("agistack.opensky", 1);

    let mut stream = port
        .open_audio_stream(
            &principal,
            scope.clone(),
            DesktopAudioOpenRequest {
                sample_rate_hz: 16_000,
                channels: 1,
                frame_ms: 20,
            },
        )
        .await
        .expect("open_audio_stream must succeed");

    let start_call = bridge
        .recorded_calls()
        .into_iter()
        .find(|c| c.method == "capture.audio_start")
        .expect("capture.audio_start must be dispatched to surface bridge");
    let session_id = start_call.params["session_id"]
        .as_str()
        .expect("capture.audio_start must include session_id")
        .to_string();

    // Baseline: before Approval Window opens, inbound mic frame is delivered cleanly.
    let pre_pcm = make_pcm16_frame(8_000, 320);
    bridge.emit_notification(
        "capture.audio_frame",
        json!({
            "session_id": session_id,
            "sample_rate_hz": 16_000,
            "pcm_base64": BASE64_STANDARD.encode(&pre_pcm),
            "timestamp_ms": 1_000,
        }),
    );
    let pre_frame = tokio::time::timeout(Duration::from_secs(2), stream.next_frame())
        .await
        .expect("baseline audio frame timed out")
        .expect("audio stream unexpectedly closed");
    assert_eq!(pre_frame.sample_rate_hz, 16_000);
    assert_eq!(pre_frame.pcm_le, pre_pcm);
    assert!(pre_frame.rms > 0.1, "expected non-zero RMS for active tone");

    // Open Approval Window (consent_request holds AudioMuteGuard until resolved).
    let port_for_consent = Arc::clone(&port);
    let principal_for_consent = principal.clone();
    let scope_for_consent = scope.clone();
    let consent_task = tokio::spawn(async move {
        port_for_consent
            .consent_request(
                &principal_for_consent,
                scope_for_consent,
                DesktopConsentProposal {
                    title: "Delete file?".into(),
                    summary: "Click Delete button".into(),
                    action_kind: "click".into(),
                    preview_image_base64: None,
                    request_hash: "sha256:delete-1".into(),
                    timeout_ms: Some(24_000),
                    requires_scroll: true,
                },
            )
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), consent_entered.notified())
        .await
        .expect("consent.request did not open Approval Window");
    assert!(
        port.consent_registry().audio_muted(),
        "Host MUST hold audio_muted() == true while Approval Window is open"
    );

    let mute_resp = port
        .audio_call(
            &principal,
            scope.clone(),
            DesktopAudioRequest::QueryMuteState,
        )
        .await
        .expect("QueryMuteState must succeed");
    assert_eq!(mute_resp.data["muted"], json!(true));

    // Inject 10 PCM16 frames while Approval Window is open (both bridge notifications and direct injection).
    for i in 0..10u16 {
        let pcm = make_pcm16_frame(12_000 + (i as i16) * 100, 320);
        bridge.emit_notification(
            "capture.audio_frame",
            json!({
                "session_id": session_id,
                "sample_rate_hz": 16_000,
                "pcm_base64": BASE64_STANDARD.encode(&pcm),
                "timestamp_ms": 2_000 + u64::from(i) * 20,
            }),
        );
    }

    // Give the bridge notification pump time to process all 10 frames, then assert ZERO delivered.
    let maybe_leaked = tokio::time::timeout(Duration::from_millis(120), stream.next_frame()).await;
    assert!(
        maybe_leaked.is_err(),
        "SECURITY VIOLATION: mic PCM frame leaked to plugin while Approval Window was open: {maybe_leaked:?}"
    );

    // Resolve the Approval Window -> AudioMuteGuard drops -> audio_muted() becomes false.
    consent_release.notify_one();
    let verdict = consent_task
        .await
        .expect("consent task panicked")
        .expect("consent_request returned error");
    assert!(verdict.approved);
    assert!(verdict.token.is_some());
    assert!(
        !port.consent_registry().audio_muted(),
        "audio_muted() must return to false after Approval Window closes"
    );

    // Inject the next PCM16 frame -> delivery resumes cleanly with ZERO stale muted frames ahead of it!
    let post_pcm = make_pcm16_frame(16_000, 320);
    bridge.emit_notification(
        "capture.audio_frame",
        json!({
            "session_id": session_id,
            "sample_rate_hz": 16_000,
            "pcm_base64": BASE64_STANDARD.encode(&post_pcm),
            "timestamp_ms": 5_000,
        }),
    );

    let resumed = tokio::time::timeout(Duration::from_secs(2), stream.next_frame())
        .await
        .expect("resumed audio frame timed out after Approval Window closed")
        .expect("audio stream closed unexpectedly after approval");
    assert_eq!(resumed.sample_rate_hz, 16_000);
    assert_eq!(
        resumed.pcm_le, post_pcm,
        "first delivered frame after approval must be the fresh post-approval frame, not a buffered muted frame"
    );

    stream.close().await.expect("close audio stream");
    let stop_called = bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "capture.audio_stop" && c.params["session_id"] == json!(session_id));
    assert!(
        stop_called,
        "closing DesktopAudioStream must send capture.audio_stop to Electron"
    );
}

#[tokio::test]
async fn host_audio_soft_unmute_cannot_override_approval_lock_and_rejects_malformed_frames() {
    let (port, consent, _bridge) = make_test_port();
    let principal = PrincipalContext::local_desktop();
    let scope = audio_scope("agistack.opensky", 1);

    // Reject unsupported channel counts and sample rates fail-closed.
    let stereo_req = DesktopAudioOpenRequest {
        sample_rate_hz: 16_000,
        channels: 2,
        frame_ms: 20,
    };
    assert!(port
        .open_audio_stream(&principal, scope.clone(), stereo_req)
        .await
        .is_err());
    assert!(port
        .open_audio_stream(&principal, scope.clone(), mono_req(44_100))
        .await
        .is_err());

    let mut stream = port
        .open_audio_stream(&principal, scope.clone(), mono_req(24_000))
        .await
        .expect("24kHz mono audio stream should open");

    // Hold hard Host Approval Window mute guard, then attempt soft unmute -> MUST remain muted!
    let mute_guard = consent.acquire_audio_mute();
    let unmute_resp = port
        .audio_call(
            &principal,
            scope.clone(),
            DesktopAudioRequest::SetMuted { muted: false },
        )
        .await
        .expect("SetMuted call should succeed");
    assert_eq!(unmute_resp.data["consent_muted"], json!(true));
    assert_eq!(unmute_resp.data["muted"], json!(true));
    assert_eq!(
        port.inject_inbound_audio_frame(None, 24_000, make_pcm16_frame(10_000, 480)),
        0,
        "plugin SetMuted(false) MUST NOT bypass active Host consent mute lock"
    );
    drop(mute_guard);

    // Malformed frames (odd byte length, empty, invalid rate, oversized) are rejected cleanly.
    assert_eq!(port.inject_inbound_audio_frame(None, 24_000, vec![]), 0);
    assert_eq!(
        port.inject_inbound_audio_frame(None, 24_000, vec![1, 2, 3]),
        0
    );
    assert_eq!(
        port.inject_inbound_audio_frame(None, 96_000, make_pcm16_frame(1_000, 160)),
        0
    );
    assert_eq!(
        port.inject_inbound_audio_frame(None, 24_000, vec![0u8; 70 * 1024]),
        0
    );

    // Bounded channel backpressure: sending 100 valid frames caps cleanly at channel capacity (64).
    let mut delivered = 0usize;
    for _ in 0..100 {
        delivered += port.inject_inbound_audio_frame(None, 24_000, make_pcm16_frame(4_000, 480));
    }
    assert_eq!(
        delivered, 64,
        "bounded audio stream channel must drop overflow without OOM"
    );

    let first = tokio::time::timeout(Duration::from_secs(1), stream.next_frame())
        .await
        .expect("queued frame timeout")
        .expect("expected valid frame");
    assert_eq!(first.sample_rate_hz, 24_000);
    stream.close().await.expect("close stream");
}

#[tokio::test]
async fn host_audio_release_generation_sends_scoped_stop_and_escape_epoch_closes_stream() {
    let (port, _consent, bridge) = make_test_port();
    let principal = PrincipalContext::local_desktop();
    let scope_g1 = audio_scope("agistack.opensky", 1);
    let scope_g2 = audio_scope("agistack.opensky", 2);

    let mut stream_g1 = port
        .open_audio_stream(&principal, scope_g1.clone(), mono_req(16_000))
        .await
        .expect("open g1 stream");

    // Different generation cannot hijack g1's active stream.
    assert!(
        port.open_audio_stream(&principal, scope_g2.clone(), mono_req(16_000))
            .await
            .is_err(),
        "different generation must not hijack active audio stream"
    );

    // Releasing generation 1 closes g1's stream and sends capture.audio_stop with g1's scope.
    port.release_plugin_generation("agistack.opensky", 1)
        .await
        .expect("release_plugin_generation must succeed");
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream_g1.next_frame())
            .await
            .expect("g1 close timeout")
            .is_none(),
        "released generation audio stream must close immediately"
    );
    assert!(
        bridge.recorded_calls().iter().any(|c| {
            c.method == "capture.audio_stop" && c.scope.as_ref().is_some_and(|s| s.generation == 1)
        }),
        "release_plugin_generation must pass generation scope to capture.audio_stop"
    );

    // Generation 2 can now open cleanly.
    let mut stream_g2 = port
        .open_audio_stream(&principal, scope_g2.clone(), mono_req(16_000))
        .await
        .expect("open g2 stream after g1 release");

    // `bar_focus` epoch bump must NOT kill active live voice stream g2.
    bridge.emit_notification("epoch.bump", json!({ "reason": "bar_focus", "epoch": 2 }));
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        port.inject_inbound_audio_frame(None, 16_000, make_pcm16_frame(6_000, 320)),
        1,
        "bar_focus must keep live voice audio stream active"
    );
    let g2_frame = tokio::time::timeout(Duration::from_secs(1), stream_g2.next_frame())
        .await
        .expect("g2 frame timeout")
        .expect("g2 stream should remain open after bar_focus");
    assert_eq!(g2_frame.sample_rate_hz, 16_000);

    // `escape_hotkey` epoch bump MUST immediately terminate active audio stream g2 AND
    // dispatch capture.audio_stop to Electron even before stream_g2.close() is called.
    bridge.emit_notification(
        "epoch.bump",
        json!({ "reason": "escape_hotkey", "epoch": 3 }),
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream_g2.next_frame())
            .await
            .expect("escape close timeout")
            .is_none(),
        "escape_hotkey epoch bump must terminate active audio stream"
    );
    let mut saw_g2_stop = false;
    for _ in 0..40 {
        if bridge.recorded_calls().iter().any(|c| {
            c.method == "capture.audio_stop" && c.scope.as_ref().is_some_and(|s| s.generation == 2)
        }) {
            saw_g2_stop = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        saw_g2_stop,
        "escape_hotkey must immediately dispatch capture.audio_stop for active audio stream"
    );
}

#[tokio::test]
async fn host_purges_pre_buffered_pcm_frames_queued_before_approval_window_opened() {
    let (port, consent, _bridge) = make_test_port();
    let principal = PrincipalContext::local_desktop();
    let mut stream = port
        .open_audio_stream(
            &principal,
            audio_scope("agistack.opensky", 1),
            mono_req(16_000),
        )
        .await
        .expect("open audio stream");

    // Enqueue 3 PCM16 frames BEFORE Approval Window opens (without consuming them yet!).
    for i in 0..3i16 {
        let stale = make_pcm16_frame(2_000 + i * 500, 320);
        assert_eq!(port.inject_inbound_audio_frame(None, 16_000, stale), 1);
    }

    // Approval Window opens and then closes -> bumps audio_mute_epoch.
    let epoch_before = consent.audio_mute_epoch();
    let mute_guard = consent.acquire_audio_mute();
    assert!(consent.audio_mute_epoch() > epoch_before);
    drop(mute_guard);
    assert!(!consent.audio_muted());

    // Enqueue a fresh post-approval frame.
    let fresh = make_pcm16_frame(22_000, 320);
    assert_eq!(
        port.inject_inbound_audio_frame(None, 16_000, fresh.clone()),
        1
    );

    // First frame returned MUST be the fresh post-approval frame; all 3 stale pre-buffered
    // frames MUST be purged cleanly.
    let next = tokio::time::timeout(Duration::from_secs(1), stream.next_frame())
        .await
        .expect("fresh frame timeout")
        .expect("stream unexpectedly closed");
    assert_eq!(
        next.pcm_le, fresh,
        "pre-buffered frames queued before Approval Window opened MUST be discarded"
    );
    stream.close().await.expect("close stream");
}

#[tokio::test]
async fn host_consent_request_drop_guard_cancels_approval_window_and_holds_mute_until_closed() {
    struct CancelTrackingBridge {
        consent_entered: Arc<Notify>,
        cancel_entered: Arc<Notify>,
        cancel_release: Arc<Notify>,
    }

    #[async_trait::async_trait]
    impl SurfaceBridgeTransport for CancelTrackingBridge {
        async fn request(
            &self,
            method: &str,
            _scope: Option<&DesktopLeaseScope>,
            _params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            match method {
                "consent.request" => {
                    self.consent_entered.notify_one();
                    std::future::pending::<Result<serde_json::Value, String>>().await
                }
                "consent.cancel" => {
                    self.cancel_entered.notify_one();
                    self.cancel_release.notified().await;
                    Ok(json!({ "cancelled": true }))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }

        fn subscribe_notifications(
            &self,
        ) -> tokio::sync::broadcast::Receiver<crate::bridge_client::SurfaceBridgeNotification>
        {
            tokio::sync::broadcast::channel(8).1
        }

        fn is_connected(&self) -> bool {
            true
        }
    }

    let consent_entered = Arc::new(Notify::new());
    let cancel_entered = Arc::new(Notify::new());
    let cancel_release = Arc::new(Notify::new());
    let bridge = Arc::new(CancelTrackingBridge {
        consent_entered: Arc::clone(&consent_entered),
        cancel_entered: Arc::clone(&cancel_entered),
        cancel_release: Arc::clone(&cancel_release),
    });

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let port = Arc::new(DesktopControlPort::new(
        arbiter,
        Arc::clone(&consent),
        driver as Arc<dyn DesktopNativeDriver>,
        bridge as Arc<dyn SurfaceBridgeTransport>,
    ));

    let port_for_task = Arc::clone(&port);
    let task = tokio::spawn(async move {
        let _ = port_for_task
            .consent_request(
                &PrincipalContext::local_desktop(),
                audio_scope("agistack.opensky", 1),
                DesktopConsentProposal {
                    title: "Confirm delete".into(),
                    summary: "Delete item".into(),
                    action_kind: "click".into(),
                    preview_image_base64: None,
                    request_hash: "sha256:cancel-drop".into(),
                    timeout_ms: Some(24_000),
                    requires_scroll: true,
                },
            )
            .await;
    });

    tokio::time::timeout(Duration::from_secs(2), consent_entered.notified())
        .await
        .expect("consent.request did not start");
    assert!(consent.audio_muted());

    // Abort consent_request mid-await -> drop guard must dispatch consent.cancel AND hold mute lock!
    task.abort();
    let _ = task.await;

    tokio::time::timeout(Duration::from_secs(2), cancel_entered.notified())
        .await
        .expect("ConsentCancelGuard must dispatch consent.cancel when dropped mid-await");
    assert!(
        consent.audio_muted(),
        "audio_muted() MUST stay true until Electron finishes dismissing Approval Window"
    );

    cancel_release.notify_one();
    for _ in 0..40 {
        if !consent.audio_muted() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    assert!(
        !consent.audio_muted(),
        "audio_muted() must release cleanly after consent.cancel completes"
    );
}

#[tokio::test]
async fn host_audio_enforces_cross_plugin_exclusivity_per_plugin_soft_mute_and_drops_missing_session_id(
) {
    let (port, _consent, bridge) = make_test_port();
    let principal = PrincipalContext::local_desktop();
    let scope_a = audio_scope("agistack.opensky", 1);
    let scope_b = audio_scope("agistack.other", 1);

    let mut stream_a1 = port
        .open_audio_stream(&principal, scope_a.clone(), mono_req(16_000))
        .await
        .expect("plugin A open stream");
    let sid_a1 = bridge
        .recorded_calls()
        .into_iter()
        .find(|c| c.method == "capture.audio_start")
        .unwrap()
        .params["session_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Cross-plugin hijack is rejected fail-closed.
    assert!(
        port.open_audio_stream(&principal, scope_b.clone(), mono_req(16_000))
            .await
            .is_err(),
        "plugin B must not hijack plugin A active audio stream"
    );

    // 2. Plugin B SetMuted(true) MUST NOT mute Plugin A's audio stream!
    let mute_b = port
        .audio_call(
            &principal,
            scope_b.clone(),
            DesktopAudioRequest::SetMuted { muted: true },
        )
        .await
        .expect("plugin B SetMuted");
    assert_eq!(mute_b.data["soft_muted"], json!(true));
    let query_a = port
        .audio_call(
            &principal,
            scope_a.clone(),
            DesktopAudioRequest::QueryMuteState,
        )
        .await
        .expect("plugin A QueryMuteState");
    assert_eq!(query_a.data["soft_muted"], json!(false));

    // 3. Bridge capture.audio_frame missing session_id (or empty) MUST be dropped fail-closed!
    let bogus = make_pcm16_frame(14_000, 320);
    bridge.emit_notification(
        "capture.audio_frame",
        json!({
            "sample_rate_hz": 16_000,
            "pcm_base64": BASE64_STANDARD.encode(&bogus),
        }),
    );
    bridge.emit_notification(
        "capture.audio_frame",
        json!({
            "session_id": "   ",
            "sample_rate_hz": 16_000,
            "pcm_base64": BASE64_STANDARD.encode(&bogus),
        }),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(80), stream_a1.next_frame())
            .await
            .is_err(),
        "capture.audio_frame without non-empty session_id must be dropped fail-closed"
    );

    // Valid frame for sid_a1 IS delivered despite plugin B soft mute.
    let valid_pcm = make_pcm16_frame(9_000, 320);
    bridge.emit_notification(
        "capture.audio_frame",
        json!({
            "session_id": sid_a1,
            "sample_rate_hz": 16_000,
            "pcm_base64": BASE64_STANDARD.encode(&valid_pcm),
        }),
    );
    let got = tokio::time::timeout(Duration::from_secs(1), stream_a1.next_frame())
        .await
        .expect("plugin A valid frame timeout")
        .expect("plugin A stream unexpectedly closed");
    assert_eq!(got.pcm_le, valid_pcm);

    // 4. Same-owner replacement cleanly closes prior stream_a1 and opens stream_a2.
    let mut stream_a2 = port
        .open_audio_stream(&principal, scope_a.clone(), mono_req(24_000))
        .await
        .expect("same-owner replacement must succeed");
    assert!(
        tokio::time::timeout(Duration::from_secs(1), stream_a1.next_frame())
            .await
            .expect("replaced stream close timeout")
            .is_none(),
        "replaced same-owner stream must close cleanly instead of hanging"
    );
    stream_a2.close().await.expect("close stream_a2");
}

#[tokio::test]
async fn host_audio_open_drop_mid_await_cleans_up_hub_and_sends_capture_audio_stop() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct PendingStartBridge {
        starts: AtomicUsize,
        start_entered: Arc<Notify>,
        stop_seen: Arc<Notify>,
    }
    #[async_trait::async_trait]
    impl SurfaceBridgeTransport for PendingStartBridge {
        async fn request(
            &self,
            method: &str,
            _scope: Option<&DesktopLeaseScope>,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            match method {
                "capture.audio_start" if self.starts.fetch_add(1, Ordering::SeqCst) == 0 => {
                    self.start_entered.notify_one();
                    std::future::pending::<Result<serde_json::Value, String>>().await
                }
                "capture.audio_stop" => {
                    self.stop_seen.notify_one();
                    Ok(json!({ "ok": true, "stopped": true }))
                }
                _ => Ok(json!({ "ok": true, "session_id": params["session_id"] })),
            }
        }
        fn subscribe_notifications(
            &self,
        ) -> tokio::sync::broadcast::Receiver<crate::bridge_client::SurfaceBridgeNotification>
        {
            tokio::sync::broadcast::channel(8).1
        }
        fn is_connected(&self) -> bool {
            true
        }
    }
    let start_entered = Arc::new(Notify::new());
    let stop_seen = Arc::new(Notify::new());
    let bridge = Arc::new(PendingStartBridge {
        starts: AtomicUsize::new(0),
        start_entered: Arc::clone(&start_entered),
        stop_seen: Arc::clone(&stop_seen),
    });
    let port = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(FakeDesktopDriver::new()) as Arc<dyn DesktopNativeDriver>,
        bridge as Arc<dyn SurfaceBridgeTransport>,
    ));
    let port_task = Arc::clone(&port);
    let task = tokio::spawn(async move {
        let _ = port_task
            .open_audio_stream(
                &PrincipalContext::local_desktop(),
                audio_scope("agistack.opensky", 1),
                mono_req(16_000),
            )
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), start_entered.notified())
        .await
        .expect("capture.audio_start did not start");
    task.abort();
    let _ = task.await;
    tokio::time::timeout(Duration::from_secs(2), stop_seen.notified())
        .await
        .expect("PendingAudioStartGuard must send capture.audio_stop when dropped mid-await");
    let mut next = port
        .open_audio_stream(
            &PrincipalContext::local_desktop(),
            audio_scope("agistack.other", 1),
            mono_req(16_000),
        )
        .await
        .expect("another plugin must open audio cleanly after cancelled start");
    next.close().await.expect("close next stream");
}
