#![cfg(feature = "in-host")]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_desktop_control::{
    ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter, DesktopNativeDriver,
    FakeDesktopAction, FakeDesktopDriver, SurfaceBridgeNotification, SurfaceBridgeTransport,
};
use agistack_llm::realtime::{
    LlmResult, RealtimeClientFrame, RealtimeModelBroker, RealtimeServerEvent, RealtimeSession,
    RealtimeSessionConfig,
};
use agistack_llm_router_contracts::BoundRealtimeBrokerHandle;
use agistack_opensky_contracts::OPENSKY_PLUGIN_ID;
use agistack_opensky_plugin::OpenskyFactory;
use agistack_runtime::{
    DesktopLeaseScope, EventEnvelope, HostKernel, InMemoryScopedStorage, PluginFactory,
    PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeResult, ScopedDesktopPort,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, Notify};

use support::{
    call_route, call_route_as, make_control, memory_image_store, parse_json, setup_opensky,
    solid_png_frame,
};

struct ChannelSession {
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    inbound_rx: mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>,
    closed_count: Arc<AtomicUsize>,
}

#[async_trait]
impl RealtimeSession for ChannelSession {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
        self.outbound.lock().unwrap().push(frame);
        Ok(())
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        self.inbound_rx.recv().await
    }

    async fn close(&mut self) -> LlmResult<()> {
        self.closed_count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct ConfigurableBroker {
    provider: String,
    model: String,
    open_delay: Duration,
    in_flight_opens: Arc<AtomicUsize>,
    max_concurrent_opens: Arc<AtomicUsize>,
    total_opens: Arc<AtomicUsize>,
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    inbound_rxs: Mutex<Vec<mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>>>,
    keepalive_txs: Mutex<Vec<mpsc::UnboundedSender<LlmResult<RealtimeServerEvent>>>>,
    closed_count: Arc<AtomicUsize>,
}

#[async_trait]
impl RealtimeModelBroker for ConfigurableBroker {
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
        let cur = self.in_flight_opens.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_concurrent_opens.fetch_max(cur, Ordering::SeqCst);
        self.total_opens.fetch_add(1, Ordering::SeqCst);
        if !self.open_delay.is_zero() {
            tokio::time::sleep(self.open_delay).await;
        }
        self.in_flight_opens.fetch_sub(1, Ordering::SeqCst);
        let rx = {
            let mut q = self.inbound_rxs.lock().unwrap();
            if q.is_empty() {
                let (tx, rx) = mpsc::unbounded_channel();
                self.keepalive_txs.lock().unwrap().push(tx);
                rx
            } else {
                q.remove(0)
            }
        };
        Ok(Box::new(ChannelSession {
            outbound: Arc::clone(&self.outbound),
            inbound_rx: rx,
            closed_count: Arc::clone(&self.closed_count),
        }))
    }
}

struct MockRealtimeBinder {
    provider: String,
    model: String,
    broker: Arc<dyn RealtimeModelBroker>,
}

#[async_trait]
impl ZeroPrivilegePlugin for MockRealtimeBinder {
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

fn tenant_principal(
    tenant_id: &str,
    user_id: &str,
    role: &str,
    perms: &[&str],
) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant_id.into(),
        user_id: user_id.into(),
        email: format!("{user_id}@{tenant_id}.local"),
        role: role.into(),
        permissions: perms.iter().map(|p| (*p).to_string()).collect(),
        auth_method: "session".into(),
    }
}

/// C1 + C4: Stopping or rebinding (`bound: true` provider switch) while a voice tool call
/// is blocked on Host Approval Window MUST remain responsive, reject overlapping tool calls,
/// cancel the child tool task, and trigger `consent.cancel` without hanging.
#[tokio::test]
async fn live_voice_rebind_cancels_active_tool_approval_without_hanging() {
    struct BlockingApprovalBridge {
        consent_entered: Arc<Notify>,
        cancel_seen: Arc<Notify>,
        audio_stop_seen: Arc<Notify>,
        notif_tx: broadcast::Sender<SurfaceBridgeNotification>,
    }

    #[async_trait]
    impl SurfaceBridgeTransport for BlockingApprovalBridge {
        async fn request(
            &self,
            method: &str,
            _scope: Option<&DesktopLeaseScope>,
            params: Value,
        ) -> Result<Value, String> {
            match method {
                "consent.request" => {
                    self.consent_entered.notify_one();
                    std::future::pending::<Result<Value, String>>().await
                }
                "consent.cancel" => {
                    self.cancel_seen.notify_one();
                    Ok(json!({ "cancelled": true }))
                }
                "capture.audio_start" => Ok(json!({
                    "ok": true,
                    "session_id": params["session_id"],
                })),
                "capture.audio_stop" => {
                    self.audio_stop_seen.notify_one();
                    Ok(json!({ "ok": true, "stopped": true }))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }

        fn subscribe_notifications(&self) -> broadcast::Receiver<SurfaceBridgeNotification> {
            self.notif_tx.subscribe()
        }

        fn is_connected(&self) -> bool {
            true
        }
    }

    let consent_entered = Arc::new(Notify::new());
    let cancel_seen = Arc::new(Notify::new());
    let audio_stop_seen = Arc::new(Notify::new());
    let (notif_tx, _) = broadcast::channel(32);

    let bridge = Arc::new(BlockingApprovalBridge {
        consent_entered: Arc::clone(&consent_entered),
        cancel_seen: Arc::clone(&cancel_seen),
        audio_stop_seen: Arc::clone(&audio_stop_seen),
        notif_tx,
    });

    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_capture_frame(solid_png_frame(30, 80, 140));
    driver.set_foreground_identity("win-1", "demo.app", "Demo Workspace", 4242);
    driver.set_controls(vec![make_control(
        "btn-delete",
        "button",
        "Delete Account",
        500.0,
        500.0,
    )]);

    let port = Arc::new(DesktopControlPort::new(
        arbiter,
        Arc::clone(&consent),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        bridge as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let factory = OpenskyFactory::new().with_image_store(Some(memory_image_store()));
    let plugin = factory.build();
    let mut grants = plugin.manifest().permissions.required.clone();
    grants.push("llm:realtime".into());
    kernel
        .mount_plugin(
            plugin,
            Some(json!({ "review_mode": "matters", "require_hand_for_risky": true })),
            Some(grants),
        )
        .await
        .expect("mount opensky");

    let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
    let outbound = Arc::new(Mutex::new(Vec::new()));
    let closed_count = Arc::new(AtomicUsize::new(0));
    let broker = Arc::new(ConfigurableBroker {
        provider: "google".into(),
        model: "gemini-2.5-flash-live".into(),
        open_delay: Duration::ZERO,
        in_flight_opens: Arc::new(AtomicUsize::new(0)),
        max_concurrent_opens: Arc::new(AtomicUsize::new(0)),
        total_opens: Arc::new(AtomicUsize::new(0)),
        outbound: Arc::clone(&outbound),
        inbound_rxs: Mutex::new(vec![inbound_rx]),
        keepalive_txs: Mutex::new(Vec::new()),
        closed_count: Arc::clone(&closed_count),
    });
    kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinder {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount binder");

    let start_resp = call_route(
        &kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start_resp.status, 200);

    // Emit risky tool call #1 -> blocks inside Host consent.request.
    inbound_tx
        .send(Ok(RealtimeServerEvent::ToolCall {
            call_id: "call-approval-1".into(),
            name: "desktop".into(),
            arguments: json!({
                "actions": [{
                    "action": "click",
                    "effect": "delete account",
                    "x": 291.7,
                    "y": 479.6
                }]
            }),
        }))
        .unwrap();

    tokio::time::timeout(Duration::from_secs(2), consent_entered.notified())
        .await
        .expect("voice tool call #1 did not reach Host consent.request");

    // While tool #1 is awaiting approval, voice loop MUST remain non-blocking and reject tool #2!
    inbound_tx
        .send(Ok(RealtimeServerEvent::ToolCall {
            call_id: "call-overlap-2".into(),
            name: "desktop".into(),
            arguments: json!({
                "actions": [{ "action": "screenshot", "effect": "peek" }]
            }),
        }))
        .unwrap();

    let mut overlap_rejected = false;
    for _ in 0..40 {
        let found = outbound.lock().unwrap().iter().any(|f| {
            matches!(
                f,
                RealtimeClientFrame::ToolResponse { call_id, output, .. }
                if call_id == "call-overlap-2"
                    && output["ok"] == json!(false)
                    && output["error"].as_str().is_some_and(|e| e.contains("already awaiting"))
            )
        });
        if found {
            overlap_rejected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        overlap_rejected,
        "overlapping voice tool call must receive immediate rejection while approval is pending"
    );

    // Publish llm.realtime.rebound with bound=true (provider switch!) -> must stop promptly,
    // abort the child tool task, trigger Host consent.cancel, and close audio + realtime session!
    let rebind = EventEnvelope::new(
        "llm.realtime.rebound",
        "agistack.llm-router",
        &PrincipalContext::system(),
        json!({ "bound": true, "provider": "openai", "model": "gpt-realtime" }),
    );
    tokio::time::timeout(Duration::from_secs(3), kernel.events().publish(rebind))
        .await
        .expect("llm.realtime.rebound must not hang while approval is pending");

    tokio::time::timeout(Duration::from_secs(2), cancel_seen.notified())
        .await
        .expect("aborting voice tool task must trigger Host ConsentCancelGuard consent.cancel");
    tokio::time::timeout(Duration::from_secs(2), audio_stop_seen.notified())
        .await
        .expect("rebind stop must dispatch capture.audio_stop");
    assert!(
        closed_count.load(Ordering::SeqCst) >= 1,
        "RealtimeSession must close cleanly on provider switch rebind"
    );
    let status: Value = parse_json(&call_route(&kernel, "GET", "/voice", None).await);
    assert_eq!(status["active"], json!(false));
}

/// C4: Concurrent POST /voice start requests serialize cleanly without double sessions
/// or cross-tenant hijacking.
#[tokio::test]
async fn live_voice_concurrent_starts_serialize_without_hijack_or_double_session() {
    let h = setup_opensky(None, &["llm:realtime"]).await;
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_concurrent = Arc::new(AtomicUsize::new(0));
    let total_opens = Arc::new(AtomicUsize::new(0));
    let broker = Arc::new(ConfigurableBroker {
        provider: "google".into(),
        model: "gemini-2.5-flash-live".into(),
        open_delay: Duration::from_millis(40),
        in_flight_opens: Arc::clone(&in_flight),
        max_concurrent_opens: Arc::clone(&max_concurrent),
        total_opens: Arc::clone(&total_opens),
        outbound: Arc::new(Mutex::new(Vec::new())),
        inbound_rxs: Mutex::new(Vec::new()),
        keepalive_txs: Mutex::new(Vec::new()),
        closed_count: Arc::new(AtomicUsize::new(0)),
    });
    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinder {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount binder");

    let tenant_a = tenant_principal("tenant-a", "user-a", "member", &["agistack.opensky:use"]);
    let tenant_b = tenant_principal("tenant-b", "user-b", "member", &["agistack.opensky:use"]);

    let (resp_a, resp_b) = tokio::join!(
        call_route_as(
            &h.kernel,
            &tenant_a,
            "POST",
            "/voice",
            Some(json!({ "action": "start" }))
        ),
        call_route_as(
            &h.kernel,
            &tenant_b,
            "POST",
            "/voice",
            Some(json!({ "action": "start" }))
        ),
    );

    let mut statuses = [resp_a.status, resp_b.status];
    statuses.sort_unstable();
    assert_eq!(
        statuses,
        [200, 409],
        "exactly one tenant start must win (200) and the concurrent tenant must get 409"
    );
    assert_eq!(
        max_concurrent.load(Ordering::SeqCst),
        1,
        "lifecycle_lock must prevent concurrent broker.open_session calls"
    );
    assert_eq!(
        total_opens.load(Ordering::SeqCst),
        1,
        "loser tenant must be rejected before opening a second RealtimeSession"
    );

    // Clean up winner.
    let winner = if resp_a.status == 200 {
        &tenant_a
    } else {
        &tenant_b
    };
    let stop = call_route_as(
        &h.kernel,
        winner,
        "POST",
        "/voice",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(stop.status, 200);
}

/// I3: Model passing `"window_only": false` in ToolCall arguments MUST NOT downgrade
/// a voice session started with `window_only: true`.
#[tokio::test]
async fn live_voice_model_cannot_downgrade_session_window_only_lock() {
    let h = setup_opensky(Some(json!({ "window_only": false })), &["llm:realtime"]).await;
    h.driver.set_capture_frame(solid_png_frame(40, 120, 90));
    h.driver
        .set_foreground_identity("win-1", "demo.app", "Demo Notes", 4242);
    h.driver.set_controls(vec![make_control(
        "btn-open",
        "button",
        "Open Notes",
        100.0,
        100.0,
    )]);

    let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
    let outbound = Arc::new(Mutex::new(Vec::new()));
    let broker = Arc::new(ConfigurableBroker {
        provider: "google".into(),
        model: "gemini-2.5-flash-live".into(),
        open_delay: Duration::ZERO,
        in_flight_opens: Arc::new(AtomicUsize::new(0)),
        max_concurrent_opens: Arc::new(AtomicUsize::new(0)),
        total_opens: Arc::new(AtomicUsize::new(0)),
        outbound: Arc::clone(&outbound),
        inbound_rxs: Mutex::new(vec![inbound_rx]),
        keepalive_txs: Mutex::new(Vec::new()),
        closed_count: Arc::new(AtomicUsize::new(0)),
    });
    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinder {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount binder");

    // Lock current window via explicit protocol directive so `POST /voice { window_only: true }` starts cleanly.
    let lock_resp = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!({ "text": "/window lock", "locale": "en", "source": "floating_bar" })),
    )
    .await;
    assert_eq!(lock_resp.status, 200);

    let start = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start", "window_only": true })),
    )
    .await;
    assert_eq!(start.status, 200);

    // Release the locked window while keeping session `ctx.window_only == Some(true)`.
    // If model were allowed to downgrade via `"window_only": false`, Guard would click!
    let unlock_resp = call_route(
        &h.kernel,
        "POST",
        "/window-lock",
        Some(json!({ "release": true })),
    )
    .await;
    assert_eq!(unlock_resp.status, 200);

    inbound_tx
        .send(Ok(RealtimeServerEvent::ToolCall {
            call_id: "call-downgrade-1".into(),
            name: "desktop".into(),
            arguments: json!({
                "window_only": false,
                "actions": [{
                    "action": "click",
                    "effect": "open notes",
                    "x": 83.3,
                    "y": 109.3
                }]
            }),
        }))
        .unwrap();

    let mut tool_err: Option<String> = None;
    for _ in 0..50 {
        let found = outbound.lock().unwrap().iter().find_map(|f| match f {
            RealtimeClientFrame::ToolResponse {
                call_id, output, ..
            } if call_id == "call-downgrade-1" => Some(output.clone()),
            _ => None,
        });
        if let Some(out) = found {
            assert_eq!(out["ok"], json!(false));
            tool_err = out["error"].as_str().map(str::to_owned);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let err_msg = tool_err.expect("expected ToolResponse error for window_only violation");
    assert!(
        err_msg.to_ascii_lowercase().contains("window"),
        "expected window_lock_violation error, got: {err_msg}"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "downgrade attempt with window_only=false MUST NOT execute physical click"
    );

    let _ = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "stop" })),
    )
    .await;
}

/// I4 + Polish: Plugin unload triggers `host.on_dispose_async` stopping active voice cleanly,
/// and missing `llm:realtime` permission returns 403 Forbidden (not 200 unconfigured guidance).
#[tokio::test]
async fn live_voice_unload_disposes_active_session_and_missing_grant_returns_403() {
    // 1. Missing `llm:realtime` permission returns 403 Forbidden.
    let h_no_grant = setup_opensky(None, &[]).await;
    let denied = call_route(
        &h_no_grant.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(
        denied.status, 403,
        "missing llm:realtime capability grant must return 403 Forbidden"
    );

    // 2. Plugin unload stops active voice session cleanly via host.on_dispose_async.
    let h = setup_opensky(None, &["llm:realtime"]).await;
    let closed_count = Arc::new(AtomicUsize::new(0));
    let broker = Arc::new(ConfigurableBroker {
        provider: "google".into(),
        model: "gemini-2.5-flash-live".into(),
        open_delay: Duration::ZERO,
        in_flight_opens: Arc::new(AtomicUsize::new(0)),
        max_concurrent_opens: Arc::new(AtomicUsize::new(0)),
        total_opens: Arc::new(AtomicUsize::new(0)),
        outbound: Arc::new(Mutex::new(Vec::new())),
        inbound_rxs: Mutex::new(Vec::new()),
        keepalive_txs: Mutex::new(Vec::new()),
        closed_count: Arc::clone(&closed_count),
    });
    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinder {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount binder");

    let start = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start.status, 200);

    h.kernel
        .unload_plugin(OPENSKY_PLUGIN_ID, false)
        .await
        .expect("unload agistack.opensky");

    assert!(
        closed_count.load(Ordering::SeqCst) >= 1,
        "unload_plugin must stop active voice and close RealtimeSession via on_dispose_async"
    );
    assert!(
        h.bridge
            .recorded_calls()
            .iter()
            .any(|c| c.method == "capture.audio_stop"),
        "unload_plugin must dispatch capture.audio_stop to Electron"
    );
}

/// Round 1 Fix #1: emergency_stop and llm.realtime.rebound MUST immediately cancel an
/// in-flight hanging `broker.open_session` (< 500ms) instead of stalling on `lifecycle_lock`.
#[tokio::test]
async fn live_voice_stop_and_rebind_cancel_hanging_open_session_promptly() {
    struct HangingOpenBroker {
        open_entered: Arc<Notify>,
    }
    #[async_trait]
    impl RealtimeModelBroker for HangingOpenBroker {
        fn provider(&self) -> &str {
            "google"
        }
        fn model(&self) -> &str {
            "gemini-2.5-flash-live"
        }
        async fn open_session(
            &self,
            _req: RealtimeSessionConfig,
        ) -> LlmResult<Box<dyn RealtimeSession>> {
            self.open_entered.notify_one();
            std::future::pending::<LlmResult<Box<dyn RealtimeSession>>>().await
        }
    }

    let h = setup_opensky(None, &["llm:realtime"]).await;
    let open_entered = Arc::new(Notify::new());
    let broker = Arc::new(HangingOpenBroker {
        open_entered: Arc::clone(&open_entered),
    });
    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinder {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount hanging broker");

    // 1. Emergency Stop (/stop) cancels hanging open_session promptly (< 500ms).
    let kernel1 = h.kernel.clone();
    let start_task1 = tokio::spawn(async move {
        call_route(
            &kernel1,
            "POST",
            "/voice",
            Some(json!({ "action": "start" })),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), open_entered.notified())
        .await
        .expect("first open_session did not start");

    let stop_resp = tokio::time::timeout(
        Duration::from_millis(500),
        call_route(&h.kernel, "POST", "/stop", None),
    )
    .await
    .expect("emergency_stop MUST NOT stall behind hanging open_session");
    assert_eq!(stop_resp.status, 200);

    let start_res1 = tokio::time::timeout(Duration::from_millis(500), start_task1)
        .await
        .expect("cancelled start task 1 timed out")
        .expect("start task 1 panicked");
    assert_eq!(start_res1.status, 409);

    // 2. llm.realtime.rebound also cancels hanging open_session promptly (< 500ms).
    let kernel2 = h.kernel.clone();
    let start_task2 = tokio::spawn(async move {
        call_route(
            &kernel2,
            "POST",
            "/voice",
            Some(json!({ "action": "start" })),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), open_entered.notified())
        .await
        .expect("second open_session did not start");

    let rebind = EventEnvelope::new(
        "llm.realtime.rebound",
        "agistack.llm-router",
        &PrincipalContext::system(),
        json!({ "bound": true, "provider": "openai", "model": "gpt-realtime" }),
    );
    tokio::time::timeout(
        Duration::from_millis(500),
        h.kernel.events().publish(rebind),
    )
    .await
    .expect("llm.realtime.rebound MUST NOT stall behind hanging open_session");

    let start_res2 = tokio::time::timeout(Duration::from_millis(500), start_task2)
        .await
        .expect("cancelled start task 2 timed out")
        .expect("start task 2 panicked");
    assert_eq!(start_res2.status, 409);
}
