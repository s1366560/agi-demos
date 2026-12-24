#![cfg(feature = "in-host")]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_desktop_control::{
    ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter, DesktopNativeDriver,
    FakeDesktopDriver, FakeSurfaceBridge, SurfaceBridgeNotification, SurfaceBridgeTransport,
};
use agistack_llm::realtime::{
    LlmResult, RealtimeClientFrame, RealtimeModelBroker, RealtimeServerEvent, RealtimeSession,
    RealtimeSessionConfig,
};
use agistack_llm_router_contracts::BoundRealtimeBrokerHandle;
use agistack_opensky_plugin::OpenskyFactory;
use agistack_runtime::{
    DesktopLeaseScope, HostKernel, InMemoryScopedStorage, PluginFactory, PluginManifestV2,
    PluginRuntimeKind, RuntimeResult, ScopedDesktopPort, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, Notify};

use support::{
    call_route, make_control, memory_image_store, parse_json, setup_opensky, solid_png_frame,
};

struct MockPlaybackSession {
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    inbound_rx: mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>,
}

#[async_trait]
impl RealtimeSession for MockPlaybackSession {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
        self.outbound.lock().unwrap().push(frame);
        Ok(())
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        self.inbound_rx.recv().await
    }

    async fn close(&mut self) -> LlmResult<()> {
        Ok(())
    }
}

struct MultiSessionBroker {
    provider: String,
    model: String,
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    sessions: Mutex<Vec<mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>>>,
}

#[async_trait]
impl RealtimeModelBroker for MultiSessionBroker {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn open_session(
        &self,
        _req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        let mut guard = self.sessions.lock().unwrap();
        let rx = if guard.is_empty() {
            mpsc::unbounded_channel().1
        } else {
            guard.remove(0)
        };
        Ok(Box::new(MockPlaybackSession {
            outbound: Arc::clone(&self.outbound),
            inbound_rx: rx,
        }))
    }
}

struct MockRealtimeBinderPlugin {
    provider: String,
    model: String,
    broker: Arc<dyn RealtimeModelBroker>,
}

#[async_trait]
impl ZeroPrivilegePlugin for MockRealtimeBinderPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "agistack.llm-router",
            "Mock Realtime Router",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["llm:bind".into()];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let handle = Arc::new(BoundRealtimeBrokerHandle(Arc::clone(&self.broker)));
        host.realtime_model_bind(&self.provider, &self.model, None, handle)
    }
}

fn pattern_pcm16(byte_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(byte_len);
    for i in 0..(byte_len / 2) {
        let sample = ((i % 256) as i16 - 128) * 64;
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

async fn wait_for_bridge_count(
    bridge: &FakeSurfaceBridge,
    method: &str,
    min_count: usize,
    label: &str,
) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let count = bridge
            .recorded_calls()
            .iter()
            .filter(|c| c.method == method)
            .count();
        if count >= min_count {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {label}: expected >= {min_count} '{method}' calls, got {count}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn live_voice_streams_chunked_audio_out_to_capture_audio_play_and_stops_on_barge_in_go_away_and_stop(
) {
    let h = setup_opensky(None, &["llm:realtime"]).await;
    let outbound = Arc::new(Mutex::new(Vec::new()));
    let (tx1, rx1) = mpsc::unbounded_channel();
    let (tx2, rx2) = mpsc::unbounded_channel();
    let broker = Arc::new(MultiSessionBroker {
        provider: "gemini".into(),
        model: "gemini-2.5-flash-live".into(),
        outbound: Arc::clone(&outbound),
        sessions: Mutex::new(vec![rx1, rx2]),
    });

    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinderPlugin {
                provider: "gemini".into(),
                model: "gemini-2.5-flash-live".into(),
                broker,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount mock realtime binder");

    let start = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start.status, 200);
    assert_eq!(parse_json::<Value>(&start)["active"], json!(true));

    // 1. Emit Ready with resumption handle + oversized 150 KiB AudioOut burst (> 128 KiB single chunk cap).
    let burst_len = 150 * 1024;
    let burst = pattern_pcm16(burst_len);
    tx1.send(Ok(RealtimeServerEvent::Ready {
        resumption_handle: Some("resume-play-1".into()),
    }))
    .unwrap();
    tx1.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: burst.clone(),
    }))
    .unwrap();

    wait_for_bridge_count(&h.bridge, "capture.audio_play", 2, "chunked 150 KiB burst").await;
    let play_calls: Vec<_> = h
        .bridge
        .recorded_calls()
        .into_iter()
        .filter(|c| c.method == "capture.audio_play")
        .collect();
    assert_eq!(
        play_calls.len(),
        2,
        "150 KiB PCM16 burst must split cleanly into 2 chunks (128 KiB + 22 KiB)"
    );
    let mut reconstructed = Vec::new();
    for call in &play_calls {
        assert_eq!(call.params["sample_rate_hz"], json!(24_000));
        assert_eq!(call.params["channels"], json!(1));
        let b64 = call.params["pcm_base64"].as_str().expect("pcm_base64");
        let bytes = BASE64_STANDARD.decode(b64).expect("valid base64");
        assert!(bytes.len() <= 128 * 1024);
        assert_eq!(bytes.len() % 2, 0);
        reconstructed.extend_from_slice(&bytes);
    }
    assert_eq!(
        reconstructed, burst,
        "reconstructed PCM16 bytes must match original AudioOut burst exactly"
    );

    // 2. Server-side VAD Interrupted must immediately send capture.audio_stop_playback.
    tx1.send(Ok(RealtimeServerEvent::Interrupted)).unwrap();
    wait_for_bridge_count(
        &h.bridge,
        "capture.audio_stop_playback",
        1,
        "VAD Interrupted",
    )
    .await;

    // 3. Explicit user barge-in (`POST /voice { action: "interrupt" }`) must stop playback.
    tx1.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: pattern_pcm16(960),
    }))
    .unwrap();
    wait_for_bridge_count(&h.bridge, "capture.audio_play", 3, "audio before interrupt").await;
    let intr = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "interrupt" })),
    )
    .await;
    assert_eq!(intr.status, 200);
    wait_for_bridge_count(
        &h.bridge,
        "capture.audio_stop_playback",
        2,
        "user interrupt",
    )
    .await;

    // 4. GoAway reconnect must stop stale speaker playback before opening resumed session.
    tx1.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: pattern_pcm16(960),
    }))
    .unwrap();
    wait_for_bridge_count(&h.bridge, "capture.audio_play", 4, "audio before GoAway").await;
    tx1.send(Ok(RealtimeServerEvent::GoAway {
        reason: Some("server_restart".into()),
    }))
    .unwrap();
    wait_for_bridge_count(&h.bridge, "capture.audio_stop_playback", 3, "GoAway").await;

    // 5. After reconnect on session 2, explicit Stop must also send capture.audio_stop_playback on loop teardown.
    tx2.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: pattern_pcm16(960),
    }))
    .unwrap();
    wait_for_bridge_count(
        &h.bridge,
        "capture.audio_play",
        5,
        "audio on resumed session",
    )
    .await;
    let stop = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(stop.status, 200);
    assert_eq!(parse_json::<Value>(&stop)["active"], json!(false));
    wait_for_bridge_count(
        &h.bridge,
        "capture.audio_stop_playback",
        4,
        "voice stop teardown",
    )
    .await;
}

struct BlockingConsentPlaybackBridge {
    inner: Arc<FakeSurfaceBridge>,
    consent_entered: Arc<Notify>,
    consent_release: Arc<Notify>,
}

#[async_trait]
impl SurfaceBridgeTransport for BlockingConsentPlaybackBridge {
    async fn request(
        &self,
        method: &str,
        scope: Option<&DesktopLeaseScope>,
        params: Value,
    ) -> Result<Value, String> {
        let res = self.inner.request(method, scope, params).await;
        if method == "consent.request" {
            self.consent_entered.notify_waiters();
            self.consent_release.notified().await;
            return Ok(json!({ "approved": false, "reason": "user_denied" }));
        }
        res
    }

    fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
        self.inner.subscribe_notifications()
    }
}

#[tokio::test]
async fn live_voice_audio_out_stops_and_suppresses_when_approval_window_opens() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_capture_frame(solid_png_frame(40, 80, 120));
    driver.set_controls(vec![make_control(
        "btn-del",
        "button",
        "Delete Account",
        300.0,
        200.0,
    )]);
    let inner_bridge = Arc::new(FakeSurfaceBridge::new());
    let consent_entered = Arc::new(Notify::new());
    let consent_release = Arc::new(Notify::new());
    let bridge = Arc::new(BlockingConsentPlaybackBridge {
        inner: Arc::clone(&inner_bridge),
        consent_entered: Arc::clone(&consent_entered),
        consent_release: Arc::clone(&consent_release),
    });
    let port = Arc::new(DesktopControlPort::new(
        arbiter,
        consent,
        driver as Arc<dyn DesktopNativeDriver>,
        bridge as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let factory = OpenskyFactory::new().with_image_store(Some(memory_image_store()));
    let plugin = factory.build();
    let mut grants = plugin.manifest().permissions.required.clone();
    grants.push("llm:realtime".into());
    kernel
        .mount_plugin(plugin, None, Some(grants))
        .await
        .expect("mount opensky");

    let outbound = Arc::new(Mutex::new(Vec::new()));
    let (tx, rx) = mpsc::unbounded_channel();
    let broker = Arc::new(MultiSessionBroker {
        provider: "openai".into(),
        model: "gpt-4o-realtime-preview".into(),
        outbound,
        sessions: Mutex::new(vec![rx]),
    });
    kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinderPlugin {
                provider: "openai".into(),
                model: "gpt-4o-realtime-preview".into(),
                broker,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount mock realtime binder");

    let start = call_route(
        &kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start.status, 200);

    // 1. Model plays speech before risky tool call.
    tx.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: pattern_pcm16(960),
    }))
    .unwrap();
    wait_for_bridge_count(&inner_bridge, "capture.audio_play", 1, "initial speech").await;

    // 2. Model triggers a high-risk desktop action that opens the Approval Window.
    let entered_fut = consent_entered.notified();
    tokio::pin!(entered_fut);
    tx.send(Ok(RealtimeServerEvent::ToolCall {
        call_id: "call-del-1".into(),
        name: "desktop".into(),
        arguments: json!({
            "actions": [{
                "action": "click",
                "x": 360,
                "y": 218,
                "effect": "delete account permanently"
            }]
        }),
    }))
    .unwrap();
    tokio::time::timeout(Duration::from_secs(3), entered_fut)
        .await
        .expect("Approval Window must open for high-risk desktop action");

    // Active playback must have been silenced BEFORE consent.request opened.
    let calls = inner_bridge.recorded_calls();
    assert!(
        calls
            .iter()
            .any(|c| c.method == "capture.audio_stop_playback"),
        "opening Approval Window must stop active speaker playback"
    );

    // 3. Any stray AudioOut arriving while Approval Window is open MUST be suppressed at Host.
    let plays_before = inner_bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.audio_play")
        .count();
    tx.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: pattern_pcm16(960),
    }))
    .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let plays_during = inner_bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.audio_play")
        .count();
    assert_eq!(
        plays_before, plays_during,
        "stray AudioOut during open Approval Window must not reach Electron bridge"
    );

    // 4. Release approval and shut down cleanly.
    consent_release.notify_waiters();
    let stop = call_route(&kernel, "POST", "/voice", Some(json!({ "action": "stop" }))).await;
    assert_eq!(stop.status, 200);
}

struct BlockingSendSession {
    send_entered: Arc<Notify>,
    inbound_rx: mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>,
}

#[async_trait]
impl RealtimeSession for BlockingSendSession {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
        if matches!(frame, RealtimeClientFrame::AudioPcm16 { .. }) {
            self.send_entered.notify_waiters();
            std::future::pending::<()>().await;
        }
        Ok(())
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        self.inbound_rx.recv().await
    }

    async fn close(&mut self) -> LlmResult<()> {
        Ok(())
    }
}

struct BlockingSendBroker {
    send_entered: Arc<Notify>,
    rx: Mutex<Option<mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>>>,
}

#[async_trait]
impl RealtimeModelBroker for BlockingSendBroker {
    fn provider(&self) -> &str {
        "gemini"
    }

    fn model(&self) -> &str {
        "gemini-2.5-flash-live"
    }

    async fn open_session(
        &self,
        _req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        let rx = self
            .rx
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| mpsc::unbounded_channel().1);
        Ok(Box::new(BlockingSendSession {
            send_entered: Arc::clone(&self.send_entered),
            inbound_rx: rx,
        }))
    }
}

#[tokio::test]
async fn force_abort_stop_dispatches_stop_playback_with_session_tenant_principal() {
    let root = HostKernel::new("desktop");
    let tenant_kernel = root
        .open_scope(agistack_runtime::ScopePath::for_tenant("tenant-beta"))
        .await
        .expect("open tenant-beta scope");
    tenant_kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let port = Arc::new(DesktopControlPort::new(
        arbiter,
        consent,
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));
    tenant_kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

    let factory = OpenskyFactory::new().with_image_store(Some(memory_image_store()));
    let plugin = factory.build();
    let mut grants = plugin.manifest().permissions.required.clone();
    grants.push("llm:realtime".into());
    tenant_kernel
        .mount_plugin(plugin, None, Some(grants))
        .await
        .expect("mount opensky in tenant-beta");

    let send_entered = Arc::new(Notify::new());
    let (tx, rx) = mpsc::unbounded_channel();
    let broker = Arc::new(BlockingSendBroker {
        send_entered: Arc::clone(&send_entered),
        rx: Mutex::new(Some(rx)),
    });
    tenant_kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinderPlugin {
                provider: "gemini".into(),
                model: "gemini-2.5-flash-live".into(),
                broker,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount realtime binder in tenant-beta");

    let mut tenant_beta = agistack_runtime::PrincipalContext::local_desktop();
    tenant_beta.tenant_id = "tenant-beta".into();
    tenant_beta.user_id = "bob".into();

    let start = support::call_route_as(
        &tenant_kernel,
        &tenant_beta,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start.status, 200);

    // 1. Stream a valid AudioOut chunk and wait for PlayPcm to complete cleanly.
    tx.send(Ok(RealtimeServerEvent::AudioOut {
        sample_rate_hz: 24_000,
        pcm_le: pattern_pcm16(960),
    }))
    .unwrap();
    wait_for_bridge_count(&bridge, "capture.audio_play", 1, "tenant-beta speech").await;

    // 2. Inject a mic frame so run_voice_loop blocks forever inside BlockingSendSession::send(),
    // preventing graceful loop-exit StopPlayback and forcing stop_session_handle's timeout abort path.
    let send_wait = send_entered.notified();
    tokio::pin!(send_wait);
    assert_eq!(
        port.inject_inbound_audio_frame(None, 16_000, pattern_pcm16(640)),
        1
    );
    tokio::time::timeout(Duration::from_secs(2), send_wait)
        .await
        .expect("voice loop blocked in session.send()");

    // 3. Stop voice session: after VOICE_STOP_JOIN_TIMEOUT, force-abort MUST use tenant-beta's
    // PrincipalContext (not PrincipalContext::local_desktop) to dispatch capture.audio_stop_playback.
    let stop = support::call_route_as(
        &tenant_kernel,
        &tenant_beta,
        "POST",
        "/voice",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(stop.status, 200);
    assert_eq!(parse_json::<Value>(&stop)["active"], json!(false));

    let stop_count = bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.audio_stop_playback")
        .count();
    assert!(
        stop_count >= 1,
        "force-abort stop under tenant-beta must dispatch capture.audio_stop_playback without PermissionDenied"
    );
}
