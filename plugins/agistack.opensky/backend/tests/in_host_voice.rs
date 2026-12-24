#![cfg(feature = "in-host")]

#[path = "support/risk_model.rs"]
mod risk_model;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_desktop_control::FakeDesktopAction;
use agistack_llm::realtime::{
    LlmResult, RealtimeClientFrame, RealtimeModelBroker, RealtimeServerEvent, RealtimeSession,
    RealtimeSessionConfig,
};
use agistack_llm_router_contracts::BoundRealtimeBrokerHandle;
use agistack_runtime::{
    EventEnvelope, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::sync::mpsc;

use risk_model::{bind_scripted_risk_model, parse_review_payload, verdict_output};
use support::{
    call_route, call_route_as, make_control, parse_json, setup_opensky, solid_png_frame,
};

struct MockRealtimeSession {
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    inbound_rx: mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>,
    closed: Arc<Mutex<bool>>,
}

#[async_trait]
impl RealtimeSession for MockRealtimeSession {
    async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
        self.outbound.lock().unwrap().push(frame);
        Ok(())
    }

    async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
        self.inbound_rx.recv().await
    }

    async fn close(&mut self) -> LlmResult<()> {
        *self.closed.lock().unwrap() = true;
        Ok(())
    }
}

struct MockRealtimeBroker {
    provider: String,
    model: String,
    configs: Arc<Mutex<Vec<RealtimeSessionConfig>>>,
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    inbound_rx: Mutex<Option<mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>>>,
    closed: Arc<Mutex<bool>>,
}

#[async_trait]
impl RealtimeModelBroker for MockRealtimeBroker {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn open_session(
        &self,
        req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        self.configs.lock().unwrap().push(req);
        let rx = self
            .inbound_rx
            .lock()
            .unwrap()
            .take()
            .unwrap_or_else(|| mpsc::unbounded_channel().1);
        Ok(Box::new(MockRealtimeSession {
            outbound: Arc::clone(&self.outbound),
            inbound_rx: rx,
            closed: Arc::clone(&self.closed),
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

fn make_pcm16_tone(amplitude: i16, samples: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples * 2);
    for i in 0..samples {
        let s = if i % 2 == 0 { amplitude } else { -amplitude };
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[tokio::test]
async fn live_voice_returns_clear_setup_guidance_when_no_realtime_model_bound() {
    let h = setup_opensky(None, &["llm:realtime"]).await;

    let resp = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(
        resp.status, 200,
        "unconfigured voice start should return structured guidance"
    );
    let body: Value = parse_json(&resp);
    assert_eq!(body["active"], json!(false));
    assert_eq!(body["realtime_bound"], json!(false));
    assert_eq!(body["needs_realtime_model"], json!(true));
    let message = body["message"].as_str().unwrap_or("");
    let hint = body["setup_hint"].as_str().unwrap_or("");
    let combined = format!("{message} {hint}").to_ascii_lowercase();
    assert!(
        combined.contains("realtime")
            && (combined.contains("gemini") || combined.contains("openai"))
            && combined.contains("settings"),
        "expected actionable setup guidance mentioning Settings & Gemini/OpenAI Realtime, got: {combined}"
    );

    // Must NOT touch mic or screen capture when no realtime model is bound.
    let bridge_calls = h.bridge.recorded_calls();
    assert!(
        !bridge_calls
            .iter()
            .any(|c| c.method == "capture.audio_start"),
        "must not start mic capture when no realtime model is bound"
    );
}

#[tokio::test]
async fn live_voice_session_skips_identical_1hz_frames_and_executes_desktop_tool_through_guard() {
    let h = setup_opensky(
        Some(json!({ "review_mode": "matters", "require_hand_for_risky": true })),
        &["llm:realtime", "llm:use"],
    )
    .await;
    let _reviewer = bind_scripted_risk_model(
        &h.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|prompt| {
            let is_delete = parse_review_payload(prompt)
                .and_then(|v| v["control_name"].as_str().map(str::to_owned))
                .is_some_and(|n| n.contains("Delete"));
            if is_delete {
                verdict_output("delete", true, "Destructive account deletion")
            } else {
                verdict_output("none", false, "Reversible notes navigation")
            }
        }),
    )
    .await;

    let (inbound_tx, inbound_rx) = mpsc::unbounded_channel();
    let outbound = Arc::new(Mutex::new(Vec::<RealtimeClientFrame>::new()));
    let configs = Arc::new(Mutex::new(Vec::<RealtimeSessionConfig>::new()));
    let closed = Arc::new(Mutex::new(false));

    let broker = Arc::new(MockRealtimeBroker {
        provider: "google".into(),
        model: "gemini-2.5-flash-live".into(),
        configs: Arc::clone(&configs),
        outbound: Arc::clone(&outbound),
        inbound_rx: Mutex::new(Some(inbound_rx)),
        closed: Arc::clone(&closed),
    });

    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinderPlugin {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount mock realtime router");

    // Set up screen frame A + controls (one safe button, one risky Delete button).
    h.driver.set_capture_frame(solid_png_frame(30, 80, 140));
    h.driver
        .set_foreground_identity("win-1", "demo.app", "Demo Workspace", 4242);
    h.driver.set_controls(vec![
        make_control("btn-open", "button", "Open Notes", 100.0, 100.0),
        make_control("btn-delete", "button", "Delete Account", 500.0, 500.0),
    ]);

    // Configure bridge to deny risky consent (verifying Guard enforces Approval Window and never bypasses it).
    let consent_requests = Arc::new(Mutex::new(Vec::<Value>::new()));
    let consent_for_bridge = Arc::clone(&consent_requests);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, params| {
            if method == "consent.request" {
                consent_for_bridge.lock().unwrap().push(params.clone());
                return Ok(json!({ "approved": false, "reason": "user_denied" }));
            }
            Ok(json!({ "ok": true }))
        }));

    // Start live voice session.
    let start_resp = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start_resp.status, 200);
    let start_body: Value = parse_json(&start_resp);
    assert_eq!(start_body["active"], json!(true));
    assert_eq!(start_body["realtime_bound"], json!(true));
    assert_eq!(start_body["sample_rate_hz"], json!(16_000));

    // Verify capture.audio_start was sent with 16kHz PCM16.
    let audio_start = h
        .bridge
        .recorded_calls()
        .into_iter()
        .find(|c| c.method == "capture.audio_start")
        .expect("live voice start must open Host audio stream");
    let audio_session_id = audio_start.params["session_id"]
        .as_str()
        .expect("capture.audio_start must specify session_id")
        .to_string();
    assert_eq!(audio_start.params["sample_rate_hz"], json!(16_000));

    // Send Ready event + inject a mic PCM16 frame -> must forward to RealtimeSession.
    inbound_tx
        .send(Ok(RealtimeServerEvent::Ready {
            resumption_handle: Some("resume-handle-1".into()),
        }))
        .unwrap();
    let pcm = make_pcm16_tone(9_000, 320);
    h.bridge.emit_notification(
        "capture.audio_frame",
        json!({
            "session_id": audio_session_id,
            "sample_rate_hz": 16_000,
            "pcm_base64": BASE64_STANDARD.encode(&pcm),
            "timestamp_ms": 1_000,
        }),
    );

    // Wait for first screen frame (at t=0) and mic audio frame to arrive in outbound.
    for _ in 0..40 {
        let ready = {
            let frames = outbound.lock().unwrap();
            let has_audio = frames
                .iter()
                .any(|f| matches!(f, RealtimeClientFrame::AudioPcm16 { .. }));
            let has_image = frames
                .iter()
                .any(|f| matches!(f, RealtimeClientFrame::ImageFrame { .. }));
            has_audio && has_image
        };
        if ready {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let initial_image_count = outbound
        .lock()
        .unwrap()
        .iter()
        .filter(|f| matches!(f, RealtimeClientFrame::ImageFrame { .. }))
        .count();
    assert_eq!(
        initial_image_count, 1,
        "expected initial screen frame to be sent"
    );

    // Wait >1.15s with IDENTICAL screen frame A -> 1Hz sampler MUST skip duplicate frame!
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    let after_identical_count = outbound
        .lock()
        .unwrap()
        .iter()
        .filter(|f| matches!(f, RealtimeClientFrame::ImageFrame { .. }))
        .count();
    assert_eq!(
        after_identical_count, 1,
        "identical consecutive 1Hz screen frame MUST be skipped via SHA-256 comparison"
    );

    // Change screen frame to color B -> next 1Hz tick MUST send the changed frame!
    h.driver.set_capture_frame(solid_png_frame(210, 40, 60));
    for _ in 0..60 {
        let count = outbound
            .lock()
            .unwrap()
            .iter()
            .filter(|f| matches!(f, RealtimeClientFrame::ImageFrame { .. }))
            .count();
        if count >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let after_changed_count = outbound
        .lock()
        .unwrap()
        .iter()
        .filter(|f| matches!(f, RealtimeClientFrame::ImageFrame { .. }))
        .count();
    assert_eq!(
        after_changed_count, 2,
        "changed screen frame on subsequent 1Hz tick must be sent"
    );

    // Model emits a RISKY desktop tool call clicking "Delete Account" (500, 500 -> display 1920x1080 center).
    // Display is 1920x1080 -> normalized x = 560/1920*1000 = 291.7, y = 518/1080*1000 = 479.6.
    inbound_tx
        .send(Ok(RealtimeServerEvent::ToolCall {
            call_id: "call-risky-1".into(),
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

    // Wait for ToolResponse for call-risky-1.
    for _ in 0..60 {
        let has_resp = outbound.lock().unwrap().iter().any(|f| {
            matches!(f, RealtimeClientFrame::ToolResponse { call_id, .. } if call_id == "call-risky-1")
        });
        if has_resp {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert_eq!(
        consent_requests.lock().unwrap().len(),
        1,
        "risky desktop tool call from live voice MUST go through Guard and Host consent.request"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "denied risky desktop tool call must NOT execute physical click"
    );

    // Now model emits a SAFE desktop tool call clicking "Open Notes" (160/1920*1000=83.3, 118/1080*1000=109.3).
    inbound_tx
        .send(Ok(RealtimeServerEvent::ToolCall {
            call_id: "call-safe-2".into(),
            name: "desktop".into(),
            arguments: json!({
                "actions": [{
                    "action": "click",
                    "effect": "open notes",
                    "x": 83.3,
                    "y": 109.3
                }]
            }),
        }))
        .unwrap();

    for _ in 0..60 {
        let has_resp = outbound.lock().unwrap().iter().any(|f| {
            matches!(f, RealtimeClientFrame::ToolResponse { call_id, .. } if call_id == "call-safe-2")
        });
        if has_resp {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    assert!(
        h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "safe desktop tool call routed through Guard must execute click"
    );
    let safe_resp = outbound
        .lock()
        .unwrap()
        .iter()
        .find_map(|f| match f {
            RealtimeClientFrame::ToolResponse {
                call_id, output, ..
            } if call_id == "call-safe-2" => Some(output.clone()),
            _ => None,
        })
        .expect("safe tool call must return ToolResponse");
    assert_eq!(safe_resp["ok"], json!(true));

    // Explicit barge-in interrupt forwards RealtimeClientFrame::Interrupt.
    let intr_resp = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "interrupt" })),
    )
    .await;
    assert_eq!(intr_resp.status, 200);
    for _ in 0..40 {
        if outbound
            .lock()
            .unwrap()
            .iter()
            .any(|f| matches!(f, RealtimeClientFrame::Interrupt))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(outbound
        .lock()
        .unwrap()
        .iter()
        .any(|f| matches!(f, RealtimeClientFrame::Interrupt)));

    // Emergency Stop terminates voice cleanly and sends capture.audio_stop.
    let stop_resp = call_route(&h.kernel, "POST", "/stop", None).await;
    assert_eq!(stop_resp.status, 200);
    for _ in 0..40 {
        if *closed.lock().unwrap() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        *closed.lock().unwrap(),
        "RealtimeSession must be closed on stop"
    );
    assert!(
        h.bridge
            .recorded_calls()
            .iter()
            .any(|c| c.method == "capture.audio_stop"),
        "capture.audio_stop must be sent when live voice stops"
    );
}

struct MultiSessionMockBroker {
    provider: String,
    model: String,
    configs: Arc<Mutex<Vec<RealtimeSessionConfig>>>,
    outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
    inbound_queues: Mutex<Vec<mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>>>,
    closed_count: Arc<Mutex<usize>>,
}

#[async_trait]
impl RealtimeModelBroker for MultiSessionMockBroker {
    fn provider(&self) -> &str {
        &self.provider
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn open_session(
        &self,
        req: RealtimeSessionConfig,
    ) -> LlmResult<Box<dyn RealtimeSession>> {
        self.configs.lock().unwrap().push(req);
        let rx = {
            let mut q = self.inbound_queues.lock().unwrap();
            if q.is_empty() {
                mpsc::unbounded_channel().1
            } else {
                q.remove(0)
            }
        };
        struct CountingSession {
            outbound: Arc<Mutex<Vec<RealtimeClientFrame>>>,
            rx: mpsc::UnboundedReceiver<LlmResult<RealtimeServerEvent>>,
            closed_count: Arc<Mutex<usize>>,
        }
        #[async_trait]
        impl RealtimeSession for CountingSession {
            async fn send(&mut self, frame: RealtimeClientFrame) -> LlmResult<()> {
                self.outbound.lock().unwrap().push(frame);
                Ok(())
            }
            async fn next_event(&mut self) -> Option<LlmResult<RealtimeServerEvent>> {
                self.rx.recv().await
            }
            async fn close(&mut self) -> LlmResult<()> {
                *self.closed_count.lock().unwrap() += 1;
                Ok(())
            }
        }
        Ok(Box::new(CountingSession {
            outbound: Arc::clone(&self.outbound),
            rx,
            closed_count: Arc::clone(&self.closed_count),
        }))
    }
}

#[tokio::test]
async fn live_voice_openai_24khz_go_away_resumes_and_realtime_rebind_stops_session() {
    let h = setup_opensky(None, &["llm:realtime"]).await;

    let (tx1, rx1) = mpsc::unbounded_channel();
    let (_tx2, rx2) = mpsc::unbounded_channel();
    let configs = Arc::new(Mutex::new(Vec::<RealtimeSessionConfig>::new()));
    let outbound = Arc::new(Mutex::new(Vec::<RealtimeClientFrame>::new()));
    let closed_count = Arc::new(Mutex::new(0usize));

    let broker = Arc::new(MultiSessionMockBroker {
        provider: "openai".into(),
        model: "gpt-realtime".into(),
        configs: Arc::clone(&configs),
        outbound: Arc::clone(&outbound),
        inbound_queues: Mutex::new(vec![rx1, rx2]),
        closed_count: Arc::clone(&closed_count),
    });

    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinderPlugin {
                provider: "openai".into(),
                model: "gpt-realtime".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount openai mock realtime binder");

    let start_resp = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start_resp.status, 200);
    let start_body: Value = parse_json(&start_resp);
    assert_eq!(start_body["active"], json!(true));
    assert_eq!(start_body["sample_rate_hz"], json!(24_000));

    // Ready supplies resumption handle, then GoAway triggers bounded reconnect with that handle.
    tx1.send(Ok(RealtimeServerEvent::Ready {
        resumption_handle: Some("openai-resume-42".into()),
    }))
    .unwrap();
    tx1.send(Ok(RealtimeServerEvent::GoAway {
        reason: Some("server_rotating".into()),
    }))
    .unwrap();

    for _ in 0..50 {
        if configs.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    {
        let cfgs = configs.lock().unwrap();
        assert_eq!(
            cfgs.len(),
            2,
            "GoAway with handle must open resumed session"
        );
        assert_eq!(cfgs[0].audio_sample_rate_hz, 24_000);
        assert_eq!(cfgs[0].resumption_handle, None);
        assert_eq!(
            cfgs[1].resumption_handle.as_deref(),
            Some("openai-resume-42")
        );
    }

    // Publishing llm.realtime.rebound (bound=false) must stop active voice cleanly.
    let rebind_env = EventEnvelope::new(
        "llm.realtime.rebound",
        "agistack.llm-router",
        &PrincipalContext::system(),
        json!({ "bound": false }),
    );
    let delivered = h.kernel.events().publish(rebind_env).await;
    assert!(delivered >= 1);

    for _ in 0..50 {
        let status: Value = parse_json(&call_route(&h.kernel, "GET", "/voice", None).await);
        if status["active"] == json!(false) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let after: Value = parse_json(&call_route(&h.kernel, "GET", "/voice", None).await);
    assert_eq!(after["active"], json!(false));
    assert!(
        *closed_count.lock().unwrap() >= 2,
        "both initial and resumed RealtimeSessions must be closed cleanly"
    );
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

#[tokio::test]
async fn live_voice_enforces_rbac_and_cross_tenant_isolation() {
    let h = setup_opensky(None, &["llm:realtime"]).await;
    let (_tx, rx) = mpsc::unbounded_channel();
    let broker = Arc::new(MockRealtimeBroker {
        provider: "google".into(),
        model: "gemini-2.5-flash-live".into(),
        configs: Arc::new(Mutex::new(Vec::new())),
        outbound: Arc::new(Mutex::new(Vec::new())),
        inbound_rx: Mutex::new(Some(rx)),
        closed: Arc::new(Mutex::new(false)),
    });
    h.kernel
        .mount_plugin(
            Arc::new(MockRealtimeBinderPlugin {
                provider: "google".into(),
                model: "gemini-2.5-flash-live".into(),
                broker: broker as Arc<dyn RealtimeModelBroker>,
            }),
            None,
            Some(vec!["llm:bind".into()]),
        )
        .await
        .expect("mount mock realtime binder");

    // 1. Principal without agistack.opensky:use is rejected with 403.
    let unprivileged = tenant_principal("default", "viewer-1", "viewer", &[]);
    let denied_get = call_route_as(&h.kernel, &unprivileged, "GET", "/voice", None).await;
    assert_eq!(denied_get.status, 403);

    // 2. Tenant A starts voice; Tenant B cannot hijack (409) and sees active=false.
    let start_a = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(start_a.status, 200);

    let tenant_b = tenant_principal("tenant-b", "user-b", "member", &["agistack.opensky:use"]);
    let status_b = call_route_as(&h.kernel, &tenant_b, "GET", "/voice", None).await;
    assert_eq!(status_b.status, 200);
    let status_b_json: Value = parse_json(&status_b);
    assert_eq!(status_b_json["active"], json!(false));

    let hijack_b = call_route_as(
        &h.kernel,
        &tenant_b,
        "POST",
        "/voice",
        Some(json!({ "action": "start" })),
    )
    .await;
    assert_eq!(hijack_b.status, 409);

    let stop_a = call_route(
        &h.kernel,
        "POST",
        "/voice",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(stop_a.status, 200);
    let stop_a_json: Value = parse_json(&stop_a);
    assert_eq!(stop_a_json["active"], json!(false));
}
