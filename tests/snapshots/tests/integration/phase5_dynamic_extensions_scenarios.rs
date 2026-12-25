//! Phase 5 recorded acceptance scenarios for Section 3.6 dynamic extensions:
//! 1. Bidirectional `runtime_inspect(scope: "client_slots")` (round-trip, timeout, cross-tenant deny, Cloud 403).
//! 2. Session-scoped dual-plane dynamic plugins (propose, immutable rev conflict, deny, user-approved
//!    mount in `ScopePath::Session` backed by QuickJS `WasmPluginToolHost`, cross-session isolation,
//!    render-error feedback into `prompt.assemble`, `v1 -> v2` revision recovery, and `agent.session.deleted` teardown).
//! 3. Agent-First `plugin_recommend` ActionCard (audited tool call, never auto-enables, user confirmation via Host API).

use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_core::agent::session::ToolCallSpec;
use agistack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
use agistack_core::ports::ToolHost;
use agistack_harness::event_bridge::{
    collect_event_bus_prompt_sections, session_tool_principal, EventBusToolHost, EventBusToolPolicy,
};
use agistack_harness::runtime::prompt_assembler::RUNTIME_REMINDER_PRODUCER;
use agistack_plugin_tools::PluginToolsFactory;
use agistack_plugins::client_slots::TOPIC_HOST_UI_CLIENT_SLOTS_REQUEST;
use agistack_plugins::host_plugin_events::TOPIC_HOST_PLUGIN_RECOMMENDED;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PluginToolSpec, PrincipalContext, ScopePath};
use agistack_vault_auth::TenantUserStore;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn setup_env(profile: &str) -> (tempfile::TempDir, Arc<PluginManager>, axum::Router) {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = HostKernel::new(profile);
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let mgr = PluginManager::new(profile, dir.path(), kernel.clone(), ptc);
    let mut enabled = Vec::new();
    if !profile.eq_ignore_ascii_case("cloud") {
        mgr.register_native_plugin(Arc::new(PluginToolsFactory::new()));
        enabled.push("agistack.plugin-tools".to_string());
    }
    mgr.bootstrap_all(&enabled).await;

    let identity = Arc::new(TenantUserStore::open_in_memory().expect("identity"));
    let state = ApiState::new(profile, kernel, Arc::clone(&mgr), identity);
    let app = build_router(state, None);
    (dir, mgr, app)
}

fn superadmin_principal(tenant: &str) -> PrincipalContext {
    let mut p = PrincipalContext::system();
    p.tenant_id = tenant.to_string();
    p.user_id = "admin".to_string();
    p
}

async fn post_json(app: &axum::Router, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let val = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    (status, val)
}

#[tokio::test]
async fn c1_client_slots_roundtrip_timeout_and_cloud_fail_closed() {
    // 1. Desktop profile: live request -> browser reply via POST /api/v1/ui/client-slots/reply
    let (_dir, mgr, app) = setup_env("desktop").await;
    let app_for_client = app.clone();
    let effects = mgr.runtime().effects();
    mgr.kernel().events().subscribe(
        "test.browser",
        TOPIC_HOST_UI_CLIENT_SLOTS_REQUEST,
        "*",
        Arc::new(move |env| {
            let app_inner = app_for_client.clone();
            Box::pin(async move {
                let req_id = env
                    .payload
                    .get("request_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let sid = env
                    .payload
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let _ = post_json(
                    &app_inner,
                    "/api/v1/ui/client-slots/reply",
                    json!({
                        "request_id": req_id,
                        "session_id": sid,
                        "slots": [{
                            "name": "conversation.chat.turnTail",
                            "mode": "list",
                            "entries": [{
                                "id": "demo-entry",
                                "plugin_id": "acme.demo",
                                "rev": "v1",
                                "scope": "session",
                                "order": 10,
                                "match_key": null
                            }]
                        }],
                        "errors": [{
                            "slot": "conversation.chat.turnTail",
                            "entry_id": "demo-entry",
                            "plugin_id": "acme.demo",
                            "rev": "v1",
                            "session_id": "sess-1",
                            "error_name": "TypeError",
                            "message": "boom",
                            "timestamp_ms": 12345
                        }]
                    }),
                )
                .await;
            })
        }),
        effects,
    );

    let principal = superadmin_principal("default");
    let resp = mgr
        .kernel()
        .events()
        .request(EventEnvelope::new(
            "tools.invoke.runtime_inspect",
            "agistack.agent-runtime",
            &principal,
            json!({
                "arguments": {
                    "scope": "client_slots",
                    "session_id": "sess-1",
                    "timeout_ms": 1000
                }
            }),
        ))
        .await
        .expect("runtime_inspect client_slots");
    let output_str = resp.get("output").and_then(Value::as_str).unwrap();
    let parsed: Value = serde_json::from_str(output_str).unwrap();
    assert_eq!(parsed["scope"], "client_slots");
    assert_eq!(parsed["session_id"], "sess-1");
    assert_eq!(parsed["slot_count"], 1);
    assert_eq!(parsed["error_count"], 1);
    assert_eq!(parsed["errors"][0]["message"], "boom");

    // 2. Timeout when no client responds (fresh manager with no browser subscriber)
    let (_dir2, mgr2, _app2) = setup_env("desktop").await;
    let err = mgr2
        .inspect_client_slots("default", Some("sess-none"), Some(80))
        .await
        .expect_err("must time out cleanly");
    assert!(err.contains("timed out"), "unexpected error: {err}");

    // 3. Cross-tenant reply rejection
    assert!(mgr2
        .submit_client_slots_reply(
            "nonexistent",
            "tenant-b",
            agistack_plugins::client_slots::ClientSlotsSnapshot {
                session_id: None,
                slots: vec![],
                errors: vec![],
            },
        )
        .is_err());

    // 4. Cloud profile fail-closed: plugin-tools not registered and HTTP reply endpoint returns 401/403
    let (_dir3, mgr3, app3) = setup_env("cloud").await;
    assert!(
        !mgr3
            .kernel()
            .active_manifests()
            .iter()
            .any(|m| m.id == "agistack.plugin-tools"),
        "cloud must never register agistack.plugin-tools"
    );
    let (status, _) = post_json(
        &app3,
        "/api/v1/ui/client-slots/reply",
        json!({ "request_id": "r1", "session_id": null, "slots": [], "errors": [] }),
    )
    .await;
    assert!(
        status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN,
        "cloud must reject client_slots reply, got {status}"
    );
}

#[tokio::test]
async fn c2_session_dynamic_plugin_approval_wasm_isolation_error_feedback_revision_and_teardown() {
    let (_dir, mgr, app) = setup_env("desktop").await;
    let principal = superadmin_principal("default");
    let bus = mgr.kernel().events();

    let tool_spec = PluginToolSpec {
        name: "dyn_calc".to_string(),
        description: "Session dynamic calculator".to_string(),
        input_schema: json!({ "type": "object", "properties": { "x": { "type": "number" } } }),
        read_only: true,
        mutating: false,
        elevated: false,
    };

    // 1. Propose v1 via session_plugin tool -> pending_approval (not mounted yet)
    let propose_v1 = bus
        .request(EventEnvelope::new(
            "tools.invoke.session_plugin",
            "agistack.agent-runtime",
            &principal,
            json!({
                "arguments": {
                    "action": "propose",
                    "session_id": "sess-a",
                    "plugin_id": "acme.calc",
                    "rev": "v1",
                    "title": "Calc v1",
                    "backend_js": "function handleTool(name, args) { return { rev: 'v1', val: (args.x || 0) + 1, role: input.principal.role }; }",
                    "tools": [tool_spec],
                    "ui_slot": {
                        "slot": "conversation.chat.turnTail",
                        "entry_id": "calc-view",
                        "html": "<div>v1</div>"
                    }
                }
            }),
        ))
        .await
        .expect("propose v1");
    let v1_out: Value = serde_json::from_str(propose_v1["output"].as_str().unwrap()).unwrap();
    assert_eq!(v1_out["status"], "pending_approval");

    // Not discoverable before approval
    let before = EventBusToolHost::discover("sess-a", bus.clone(), principal.clone()).await;
    assert!(!before
        .tool_definitions()
        .unwrap()
        .iter()
        .any(|d| d.name == "dyn_calc"));

    // Immutability: duplicate v1 rejected
    assert!(bus
        .request(EventEnvelope::new(
            "tools.invoke.session_plugin",
            "agistack.agent-runtime",
            &principal,
            json!({
                "arguments": {
                    "action": "propose",
                    "session_id": "sess-a",
                    "plugin_id": "acme.calc",
                    "rev": "v1",
                    "title": "Duplicate",
                    "backend_js": "function handleTool() { return {}; }",
                    "tools": []
                }
            }),
        ))
        .await
        .is_err());

    // 2. Propose & deny another revision -> never mounts
    let _ = bus
        .request(EventEnvelope::new(
            "tools.invoke.session_plugin",
            "agistack.agent-runtime",
            &principal,
            json!({
                "arguments": {
                    "action": "propose",
                    "session_id": "sess-a",
                    "plugin_id": "acme.denied",
                    "rev": "v1",
                    "title": "Denied",
                    "ui_slot": {
                        "slot": "conversation.chat.turnTail",
                        "entry_id": "denied-view",
                        "html": "<div>no</div>"
                    }
                }
            }),
        ))
        .await
        .expect("propose denied");
    let (deny_status, deny_body) = post_json(
        &app,
        "/api/v1/ui/session-plugins/sess-a/deny",
        json!({ "plugin_id": "acme.denied", "rev": "v1", "reason": "not needed" }),
    )
    .await;
    assert_eq!(deny_status, StatusCode::OK);
    assert_eq!(deny_body["status"], "denied");

    // 3. Approve v1 via Host API -> mounts in ScopePath::Session("sess-a") ONLY
    let (app_status, app_body) = post_json(
        &app,
        "/api/v1/ui/session-plugins/sess-a/approve",
        json!({ "plugin_id": "acme.calc", "rev": "v1" }),
    )
    .await;
    assert_eq!(app_status, StatusCode::OK, "approve body: {app_body}");
    assert_eq!(app_body["status"], "mounted");

    // Discoverable in sess-a, invisible in sess-b
    let host_a = EventBusToolHost::discover("sess-a", bus.clone(), principal.clone()).await;
    assert!(host_a
        .tool_definitions()
        .unwrap()
        .iter()
        .any(|d| d.name == "dyn_calc"));
    let host_b = EventBusToolHost::discover("sess-b", bus.clone(), principal.clone()).await;
    assert!(!host_b
        .tool_definitions()
        .unwrap()
        .iter()
        .any(|d| d.name == "dyn_calc"));

    // Invoke v1 tool in sess-a via QuickJS WasmPluginToolHost
    let out_v1 = bus
        .request_in(
            &ScopePath::for_session("default", "sess-a"),
            EventEnvelope::new(
                "tools.invoke.dyn_calc",
                "agistack.agent-runtime",
                &principal,
                json!({ "args": { "x": 41 } }),
            ),
        )
        .await
        .expect("invoke v1");
    assert!(
        out_v1["output"].as_str().unwrap().contains("42"),
        "expected v1 output 42, got {out_v1}"
    );
    let agent = EventBusToolHost::discover(
        "sess-a",
        bus.clone(),
        session_tool_principal("default", "sess-a"),
    )
    .await;
    let result = agent
        .call_with_context("call-v1", "dyn_calc", r#"{"x":23}"#)
        .await
        .expect("call v1 through the agent's discovered tool host");
    assert_eq!(
        serde_json::from_str::<Value>(&result.output_json).unwrap(),
        json!({ "rev": "v1", "val": 24, "role": "member" })
    );

    // 4. Render error reported -> injected into next turn's prompt.assemble and drained
    let (err_status, _) = post_json(
        &app,
        "/api/v1/ui/session-plugins/sess-a/render-error",
        json!({
            "error": {
                "slot": "conversation.chat.turnTail",
                "entry_id": "calc-view",
                "plugin_id": "acme.calc",
                "rev": "v1",
                "session_id": "sess-a",
                "error_name": "ReferenceError",
                "message": "renderChart is not defined",
                "timestamp_ms": 20000
            }
        }),
    )
    .await;
    assert_eq!(err_status, StatusCode::OK);

    let assembled = bus
        .run_intercept(
            EventEnvelope::new(
                "prompt.assemble",
                "agistack.agent-runtime",
                &principal,
                json!({ "session_id": "sess-a", "sections": [] }),
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .expect("prompt.assemble");
    let sections = assembled["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 1);
    assert!(sections[0]["content"]
        .as_str()
        .unwrap()
        .contains("renderChart is not defined"));

    // Second prompt.assemble is clean (drained)
    let assembled2 = bus
        .run_intercept(
            EventEnvelope::new(
                "prompt.assemble",
                "agistack.agent-runtime",
                &principal,
                json!({ "session_id": "sess-a", "sections": [] }),
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .expect("prompt.assemble 2");
    assert_eq!(assembled2["sections"].as_array().unwrap().len(), 0);

    // 5. Submit & approve immutable revision v2 -> supersedes v1 and runs new code
    let _ = bus
        .request(EventEnvelope::new(
            "tools.invoke.session_plugin",
            "agistack.agent-runtime",
            &principal,
            json!({
                "arguments": {
                    "action": "propose",
                    "session_id": "sess-a",
                    "plugin_id": "acme.calc",
                    "rev": "v2",
                    "title": "Calc v2",
                    "backend_js": "function handleTool(name, args) { return { rev: 'v2', val: (args.x || 0) * 10 }; }",
                    "tools": [tool_spec],
                    "ui_slot": {
                        "slot": "conversation.chat.turnTail",
                        "entry_id": "calc-view",
                        "html": "<div>v2 fixed</div>"
                    }
                }
            }),
        ))
        .await
        .expect("propose v2");
    let (v2_status, _) = post_json(
        &app,
        "/api/v1/ui/session-plugins/sess-a/approve",
        json!({ "plugin_id": "acme.calc", "rev": "v2" }),
    )
    .await;
    assert_eq!(v2_status, StatusCode::OK);
    assert!(agent.call("dyn_calc", r#"{"x":1}"#).await.is_err());

    let out_v2 = bus
        .request_in(
            &ScopePath::for_session("default", "sess-a"),
            EventEnvelope::new(
                "tools.invoke.dyn_calc",
                "agistack.agent-runtime",
                &principal,
                json!({ "args": { "x": 5 } }),
            ),
        )
        .await
        .expect("invoke v2");
    assert!(
        out_v2["output"].as_str().unwrap().contains("50"),
        "expected v2 output 50, got {out_v2}"
    );

    // 6. Session deletion automatically disposes backend EffectStack & WasmPluginToolHost
    let _ = bus
        .publish(EventEnvelope::new(
            "agent.session.deleted",
            "agistack.agent-runtime",
            &principal,
            json!({ "session_id": "sess-a", "tenant_id": "default" }),
        ))
        .await;

    let after_delete = EventBusToolHost::discover("sess-a", bus.clone(), principal.clone()).await;
    assert!(
        !after_delete
            .tool_definitions()
            .unwrap()
            .iter()
            .any(|d| d.name == "dyn_calc"),
        "session dynamic tool must vanish immediately after session deletion"
    );
}

#[tokio::test]
async fn c2_cross_session_rejection_is_a_known_denial_before_tool_dispatch() {
    let (_dir, mgr, _app) = setup_env("desktop").await;
    let bus = mgr.kernel().events().clone();
    let host =
        EventBusToolHost::discover("a", bus.clone(), session_tool_principal("default", "a")).await;
    let step = ToolStep::from_definitions(host.discovered_definitions(), &[]);
    let mut pipeline = ToolExecutionPipeline::default();
    pipeline.add_pre_policy(Arc::new(EventBusToolPolicy::new(bus.clone())));
    for (tool, args) in [
        (
            "session_plugin",
            json!({"action":"dispose","session_id":"b"}),
        ),
        (
            "plugin_recommend",
            json!({"plugin_id":"demo","reason":"test","session_id":"b"}),
        ),
        (
            "runtime_inspect",
            json!({"scope":"client_slots","session_id":"b"}),
        ),
    ] {
        let call = ToolCallSpec {
            call_id: format!("cross-{tool}"),
            name: tool.into(),
            raw_arguments: args.to_string(),
        };
        let out = pipeline
            .execute_call("a", &call, &step, &host, None, None)
            .await;
        let error = out.error.expect("the policy must reject the call");
        assert_eq!(error.code, "SESSION_SCOPE_DENIED");
        assert!(!error.outcome_unknown());
        assert!(!bus
            .recent_events(Some("default"), 64)
            .iter()
            .any(|event| event.topic == format!("tools.invoke.{tool}")));
    }
}

async fn propose_ui(mgr: &PluginManager, rev: &str) {
    let agent = EventBusToolHost::discover(
        "sess-a",
        mgr.kernel().events().clone(),
        session_tool_principal("default", "sess-a"),
    )
    .await;
    let proposal = json!({
        "action": "propose", "session_id": "sess-a", "plugin_id": "acme.chart",
        "rev": rev, "title": "Chart",
        "ui_slot": {"slot": "conversation.chat.turnTail", "entry_id": "chart", "html": "<p>Chart</p>"}
    });
    agent
        .call("session_plugin", &proposal.to_string())
        .await
        .unwrap();
}

async fn approve_ui(app: &axum::Router, rev: &str) {
    let (status, _) = post_json(
        app,
        "/api/v1/ui/session-plugins/sess-a/approve",
        json!({"plugin_id": "acme.chart", "rev": rev}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

fn render_error() -> Value {
    json!({"error": {
        "slot": "conversation.chat.turnTail", "entry_id": "chart",
        "plugin_id": "acme.chart", "rev": "v1", "session_id": "sess-a",
        "error_name": "TypeError", "message": "chart data missing", "timestamp_ms": 123
    }})
}

const ERROR_URL: &str = "/api/v1/ui/session-plugins/sess-a/render-error";

#[tokio::test]
async fn c2_render_feedback_reaches_only_the_owning_runtime_reminder_once() {
    let (_dir, mgr, app) = setup_env("desktop").await;
    propose_ui(&mgr, "v1").await;
    approve_ui(&app, "v1").await;
    assert_eq!(
        post_json(&app, ERROR_URL, render_error()).await.0,
        StatusCode::OK
    );

    let bus = mgr.kernel().events();
    let owner = session_tool_principal("default", "sess-a");
    for (sid, principal, phase) in [
        (
            "sess-a",
            session_tool_principal("other", "sess-a"),
            RUNTIME_REMINDER_PRODUCER,
        ),
        (
            "sess-b",
            session_tool_principal("default", "sess-b"),
            RUNTIME_REMINDER_PRODUCER,
        ),
        (
            "sess-a",
            session_tool_principal("default", "sess-b"),
            RUNTIME_REMINDER_PRODUCER,
        ),
        ("sess-a", owner.clone(), "static"),
        ("sess-a", owner.clone(), "workspace"),
    ] {
        let sections = collect_event_bus_prompt_sections(bus, sid, &principal, phase, 2, 1).await;
        assert!(sections.is_empty());
    }
    let failed = bus
        .run_intercept(
            EventEnvelope::new(
                "prompt.assemble",
                "agistack.agent-runtime",
                &owner,
                json!({"session_id": "sess-a", "phase": RUNTIME_REMINDER_PRODUCER, "sections": []}),
            ),
            Arc::new(|_| {
                Box::pin(async {
                    Err(agistack_runtime::RuntimeError::Other(
                        "assembly failed".into(),
                    ))
                })
            }),
        )
        .await;
    assert!(failed.is_err());
    let sections =
        collect_event_bus_prompt_sections(bus, "sess-a", &owner, RUNTIME_REMINDER_PRODUCER, 2, 1)
            .await;
    assert_eq!(sections.len(), 1);
    assert!(sections[0].contains("chart data missing"));
    assert!(sections[0].contains("plugin=acme.chart rev=v1"));
    let next =
        collect_event_bus_prompt_sections(bus, "sess-a", &owner, RUNTIME_REMINDER_PRODUCER, 2, 2)
            .await;
    assert!(next.is_empty());
}

#[tokio::test]
async fn c2_render_feedback_requires_a_matching_live_mount() {
    let (_dir, mgr, app) = setup_env("desktop").await;
    propose_ui(&mgr, "v1").await;
    assert_eq!(
        post_json(&app, ERROR_URL, render_error()).await.0,
        StatusCode::BAD_REQUEST
    );
    approve_ui(&app, "v1").await;
    for (key, wrong) in [
        ("session_id", json!("sess-b")),
        ("plugin_id", json!("acme.other")),
        ("rev", json!("v2")),
        ("rev", Value::Null),
        ("slot", json!("conversation.composer")),
        ("entry_id", json!("other")),
    ] {
        let mut report = render_error();
        report["error"][key] = wrong;
        assert_eq!(
            post_json(&app, ERROR_URL, report).await.0,
            StatusCode::BAD_REQUEST,
            "{key}"
        );
    }
    propose_ui(&mgr, "v2").await;
    approve_ui(&app, "v2").await;
    assert_eq!(
        post_json(&app, ERROR_URL, render_error()).await.0,
        StatusCode::BAD_REQUEST
    );
    let manager = mgr.session_plugins();
    assert!(manager.drain_prompt_feedback("default", "sess-a").is_none());
    assert_eq!(
        manager
            .dispose_session(mgr.kernel(), "default", "sess-a")
            .await,
        2
    );
    assert_eq!(
        post_json(&app, ERROR_URL, render_error()).await.0,
        StatusCode::BAD_REQUEST
    );
    assert!(manager.drain_prompt_feedback("default", "sess-a").is_none());
}

#[tokio::test]
async fn c3_plugin_recommend_emits_audited_card_without_auto_enabling() {
    let (_dir, mgr, _app) = setup_env("desktop").await;
    let principal = superadmin_principal("default");
    let bus = mgr.kernel().events();

    let seen = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let seen_c = Arc::clone(&seen);
    bus.subscribe(
        "test.ui",
        TOPIC_HOST_PLUGIN_RECOMMENDED,
        "*",
        Arc::new(move |env| {
            let s = Arc::clone(&seen_c);
            Box::pin(async move {
                s.lock().await.push(env.payload);
            })
        }),
        mgr.runtime().effects(),
    );

    let resp = bus
        .request(EventEnvelope::new(
            "tools.invoke.plugin_recommend",
            "agistack.agent-runtime",
            &principal,
            json!({
                "arguments": {
                    "plugin_id": "agistack.observability",
                    "title": "Observability",
                    "reason": "Inspect live latency metrics for this task",
                    "action": "enable",
                    "session_id": "sess-rec"
                }
            }),
        ))
        .await
        .expect("plugin_recommend");

    let parsed: Value = serde_json::from_str(resp["output"].as_str().unwrap()).unwrap();
    assert_eq!(parsed["plugin_id"], "agistack.observability");
    assert_eq!(parsed["requires_user_confirmation"], true);
    assert_eq!(parsed["already_enabled"], false);

    let events = seen.lock().await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["plugin_id"], "agistack.observability");
    assert_eq!(events[0]["session_id"], "sess-rec");
}
