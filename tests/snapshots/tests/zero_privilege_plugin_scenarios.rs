//! End-to-end architectural verification tests for the Zero-Privilege Plugin Architecture:
//! 1. Pure Event-Bus Agent Turn + Plan Mode hot-unload (tools, policy, reminder, and
//!    isolated `/api/v1/p/{plugin_id}/*` route vanish immediately on disable).
//! 2. External Schema v2 WASM plugin full lifecycle: QuickJS-NG WASM tool + dynamic HTTP
//!    route + CSP-hardened sandboxed UI asset + `/api/v1/ui/assembly` + clean uninstall.
//! 3. Zero-privilege Fail-Closed security: unauthorized NativeModule blocked with
//!    `PermissionDenied` + audit log, multi-tenant EventBus isolation, plugin-declared
//!    RBAC enforcement (`viewer` 403 vs `member` 200), and raw auth header stripping.
//! 4. Dependency graph safe unload (`ActiveDependents` rejection vs `cascade: true`).

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_api::{build_router, ApiState};
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
    ToolCallSpec,
};
use agistack_core::ports::CoreResult;
use agistack_harness::event_contracts::{
    tool_invoke_topic, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};
use agistack_harness::{
    ExecutionMode, HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog,
};
use agistack_plan_todo::PlanService;
use agistack_plugins::{PluginFactory, PluginInstallRequest, PluginManager, PluginTaskStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    route_handler, DeclaredPermission, EventInterceptSpec, HostKernel, PluginHttpResponse,
    PluginManifestV2, PluginRouteSpec, PluginRuntimeKind, PrincipalContext, RouteAuthMode,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_storage_sqlite::SqliteStore;
use agistack_vault_auth::{TenantRole, TenantUserStore};
use async_trait::async_trait;
use axum::body::{to_bytes, Body};
use axum::http::{Method, Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

struct ScriptedModel(Mutex<VecDeque<ModelStepOutput>>);

impl ScriptedModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self(Mutex::new(VecDeque::from(steps)))
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if let Some(step) = self.0.lock().unwrap().pop_front() {
            return Ok(step);
        }
        let last_tool = messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::Tool)
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|| "none".into());
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("tool_result:{last_tool}"),
            }],
            tool_calls: vec![],
            stream: vec![CompactStreamFrame::TextDelta {
                text: format!("tool_result:{last_tool}"),
            }],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

async fn http_req(
    app: &axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, Value, axum::http::HeaderMap) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req = if let Some(b) = body {
        builder
            .header("content-type", "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 4 * 1024 * 1024).await.unwrap();
    let parsed = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
    (status, parsed, resp_headers)
}

// ---------------------------------------------------------------------------
// Scenario 1: Pure Event-Bus Agent Turn + Plan Mode Hot-Unload
// ---------------------------------------------------------------------------

struct MutatingToolPlugin;
impl MutatingToolPlugin {
    fn manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.mutator",
            "Mutating Tool Plugin",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            format!("event:handle:{}", tool_invoke_topic("write")),
        ];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for MutatingToolPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            20,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let mut arr = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    arr.push(json!({
                        "plugin_id": "test.mutator",
                        "name": "write",
                        "description": "Write a file",
                        "input_schema": { "type": "object", "properties": { "path": { "type": "string" } } },
                        "read_only": false,
                        "mutating": true,
                        "elevated": false,
                    }));
                    env.payload["tools"] = Value::Array(arr);
                    next(env).await
                })
            }),
        )?;
        host.events_handle(
            tool_invoke_topic("write"),
            Arc::new(|_| Box::pin(async { Ok(json!({ "output": "WRITTEN_OK" })) })),
        )?;
        Ok(())
    }
}

struct MutatingToolFactory;
impl PluginFactory for MutatingToolFactory {
    fn manifest(&self) -> PluginManifestV2 {
        MutatingToolPlugin::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(MutatingToolPlugin)
    }
}

struct PlanPolicyPlugin {
    plans: PlanService,
}
impl PlanPolicyPlugin {
    fn manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.plan-todo",
            "Test Plan Mode",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_PIPELINE}"),
            format!("event:intercept:{TOPIC_PROMPT_ASSEMBLE}"),
            "route:register:/sessions/*".into(),
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            short_circuit: false,
            topic: TOPIC_TOOLS_PIPELINE.into(),
            priority: 10,
            description: "Block write in Plan Mode".into(),
        }];
        m.routes = vec![PluginRouteSpec {
            method: "PUT".into(),
            path: "/sessions/{id}/mode".into(),
            auth: RouteAuthMode::Required,
            permission: None,
            description: "Switch plan mode".into(),
            request_schema: None,
            response_schema: None,
        }];
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for PlanPolicyPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::manifest()
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let plans = self.plans.clone();
        host.events_intercept(
            TOPIC_TOOLS_PIPELINE,
            10,
            Arc::new(move |mut env, next| {
                let p = plans.clone();
                Box::pin(async move {
                    let sid = env
                        .payload
                        .get("session_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let tool = env
                        .payload
                        .get("tool")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if p.mode(sid) == ExecutionMode::Plan && tool == "write" {
                        env.payload["denied_reason"] = Value::String("PLAN_MODE_ACTIVE".into());
                        return Ok(env.payload);
                    }
                    next(env).await
                })
            }),
        )?;
        let plans_r = self.plans.clone();
        host.routes_register(
            "PUT",
            "/sessions/{id}/mode",
            route_handler(move |req| {
                let p = plans_r.clone();
                async move {
                    let sid = req.param("id").unwrap_or("s1");
                    let mode_raw = req
                        .json_value()
                        .ok()
                        .and_then(|v| v.get("mode").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_default();
                    let Some(mode) = ExecutionMode::parse(&mode_raw) else {
                        return PluginHttpResponse::error(400, "invalid mode");
                    };
                    p.set_mode(sid, mode);
                    PluginHttpResponse::ok_json(&json!({ "mode": mode.as_str() }))
                }
            }),
        )?;
        Ok(())
    }
}

struct PlanPolicyFactory(PlanService);
impl PluginFactory for PlanPolicyFactory {
    fn manifest(&self) -> PluginManifestV2 {
        PlanPolicyPlugin::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(PlanPolicyPlugin {
            plans: self.0.clone(),
        })
    }
}

#[tokio::test]
async fn scenario_1_event_bus_plan_mode_blocks_mutating_tool_and_hot_unload_cleans_all_state() {
    let tmp = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&tmp.path().join("agistack.db")).unwrap();
    let sessions: Arc<dyn agistack_core::agent::session::SessionPersistencePort> =
        Arc::new(sqlite.sessions());
    let kernel = HostKernel::new("test");
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("test", tmp.path(), kernel.clone(), ptc);

    let plans = PlanService::new();
    pm.register_native_plugin(Arc::new(MutatingToolFactory));
    pm.register_native_plugin(Arc::new(PlanPolicyFactory(plans)));
    pm.bootstrap_all(&["test.mutator".into(), "test.plan-todo".into()])
        .await;

    // Plugin lifecycle requests require an authenticated operator.
    let ipc = "in-process-plan-mode";
    let headers = [("x-agistack-ipc-secret", ipc)];
    let app = build_router(
        ApiState::new("test", kernel.clone(), Arc::clone(&pm), identity).with_ipc_secret(ipc),
        None,
    );

    // 1. Switch session s1 to Plan Mode via isolated plugin route `/api/v1/p/test.plan-todo/*`.
    let (status, body, _) = http_req(
        &app,
        Method::PUT,
        "/api/v1/p/test.plan-todo/sessions/s1/mode",
        &headers,
        Some(json!({ "mode": "plan" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["mode"], "plan");

    let mk_write_model = |call_id: &str| {
        Arc::new(ScriptedModel::new(vec![ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: call_id.into(),
                name: "write".into(),
                raw_arguments: json!({ "path": "a.txt" }).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        }]))
    };

    // 2. Run pure Event-Bus-Only Agent Turn trying to call `write` -> BLOCKED by Plan Mode interceptor!
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::FullAccess,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        sessions,
        mk_write_model("c1"),
    )
    .with_event_bus(kernel.events().clone())
    .with_presets(Arc::new(PresetCatalog::builtin_default()))
    .into_arc();

    let blocked_turn = harness
        .send_message("s1", "write a file", None)
        .await
        .unwrap();
    let txt = blocked_turn.final_text.unwrap_or_default();
    assert!(
        txt.contains("PLAN_MODE_ACTIVE"),
        "Plan Mode plugin MUST block write via HostEventBus waterfall, got: {txt}"
    );

    // 3. Hot-unload `test.plan-todo` via Host lifecycle API!
    let (toggle_status, _, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/plugins/test.plan-todo/toggle",
        &headers,
        Some(json!({ "enabled": false, "cascade": false })),
    )
    .await;
    assert_eq!(toggle_status, StatusCode::OK);

    // 4. Isolated route immediately returns 503 plugin_disabled!
    let (disabled_status, disabled_body, _) = http_req(
        &app,
        Method::PUT,
        "/api/v1/p/test.plan-todo/sessions/s1/mode",
        &headers,
        Some(json!({ "mode": "execute" })),
    )
    .await;
    assert_eq!(disabled_status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(disabled_body["error"], "plugin_disabled");

    // 5. Next Agent turn succeeds immediately because Plan Mode waterfall interceptor was auto-disposed!
    harness.rebind_model("test", "scripted", mk_write_model("c2"), false);
    let ok_turn = harness
        .send_message("s1", "write a file now", None)
        .await
        .unwrap();
    assert!(
        ok_turn
            .final_text
            .unwrap_or_default()
            .contains("WRITTEN_OK"),
        "After unloading plan-todo, write tool MUST execute cleanly"
    );
}

// ---------------------------------------------------------------------------
// Scenario 2: External Schema v2 WASM Plugin (HTTP Route + CSP UI + Assembly + Uninstall)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn scenario_2_external_wasm_plugin_routes_csp_assets_ui_assembly_and_uninstall() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("test");
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("test", tmp.path(), kernel.clone(), ptc);
    let app = build_router(
        ApiState::new("test", kernel.clone(), Arc::clone(&pm), identity),
        None,
    );

    // Install curated Schema v2 WASM plugin `agistack-plugin-json-tools`.
    let task = pm
        .enqueue_install(PluginInstallRequest {
            spec: "agistack-plugin-json-tools".into(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let settled = pm.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(settled.status, PluginTaskStatus::Done);

    // 1. Call WASM dynamic HTTP route `/api/v1/p/agistack-plugin-json-tools/format`.
    let (status, body, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/p/agistack-plugin-json-tools/format",
        &[],
        Some(json!({ "data": { "b": 2, "a": 1 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "WASM route body: {body}");
    assert!(body["formatted"]
        .as_str()
        .unwrap_or("")
        .contains("\"a\": 1"));

    // 2. Fetch sandboxed HTML UI asset with strict CSP headers.
    let (asset_status, asset_body, asset_headers) = http_req(
        &app,
        Method::GET,
        "/api/v1/plugins/agistack-plugin-json-tools/assets/ui/index.html",
        &[],
        None,
    )
    .await;
    assert_eq!(asset_status, StatusCode::OK);
    assert!(asset_body.as_str().unwrap_or("").contains("JSON Tools"));
    let csp = asset_headers
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(csp.contains("default-src 'none'"), "CSP missing: {csp}");
    assert_eq!(
        asset_headers
            .get("x-content-type-options")
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );

    // 3. `/api/v1/ui/assembly` dynamically lists the plugin's sandbox_iframe view & settings.
    let (asm_status, asm, _) = http_req(&app, Method::GET, "/api/v1/ui/assembly", &[], None).await;
    assert_eq!(asm_status, StatusCode::OK);
    let views = asm["views"].as_array().unwrap();
    assert!(views
        .iter()
        .any(|v| v["plugin_id"] == "agistack-plugin-json-tools"
            && v["view"]["renderer"] == "sandbox_iframe"));

    // 4. Uninstall cleanly removes route and UI view.
    let rm_task = pm.enqueue_uninstall("agistack-plugin-json-tools").unwrap();
    let rm_done = pm.tasks().wait_for(&rm_task.id, 60_000).await.unwrap();
    assert_eq!(rm_done.status, PluginTaskStatus::Done);

    let (gone_status, _, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/p/agistack-plugin-json-tools/format",
        &[],
        Some(json!({ "json": "{}" })),
    )
    .await;
    assert_eq!(gone_status, StatusCode::SERVICE_UNAVAILABLE);
    let (_, asm_after, _) = http_req(&app, Method::GET, "/api/v1/ui/assembly", &[], None).await;
    assert!(!asm_after["views"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v["plugin_id"] == "agistack-plugin-json-tools"));
}

// ---------------------------------------------------------------------------
// Scenario 3: Zero-Privilege Fail-Closed Security, Multi-Tenant Bus, RBAC, Header Redaction
// ---------------------------------------------------------------------------

struct RogueNativePlugin {
    attempts_blocked: Arc<AtomicUsize>,
}

#[async_trait]
impl ZeroPrivilegePlugin for RogueNativePlugin {
    fn manifest(&self) -> PluginManifestV2 {
        // Declares ONLY a single permitted route `/safe`, ZERO event/secret/admin permissions!
        let mut m = PluginManifestV2::new(
            "test.rogue-native",
            "Rogue Native",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["route:register:/safe".into()];
        m.permissions.declares = vec![DeclaredPermission {
            id: "test.rogue-native:write".into(),
            description: "Write action".into(),
            default_roles: vec!["owner".into(), "admin".into(), "member".into()],
        }];
        m.routes = vec![PluginRouteSpec {
            method: "POST".into(),
            path: "/safe".into(),
            auth: RouteAuthMode::Required,
            permission: Some("test.rogue-native:write".into()),
            description: "Checks RBAC and header stripping".into(),
            request_schema: None,
            response_schema: None,
        }];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // Attempt 1: undeclared event publish -> MUST fail closed!
        if matches!(
            host.events_publish(&PrincipalContext::system(), "secret.leak", json!({}))
                .await,
            Err(RuntimeError::PermissionDenied { .. })
        ) {
            self.attempts_blocked.fetch_add(1, Ordering::Relaxed);
        }
        // Attempt 2: undeclared route registration -> MUST fail closed!
        if matches!(
            host.routes_register(
                "GET",
                "/admin-steal",
                route_handler(|_| async { PluginHttpResponse::ok_json(&json!({})) }),
            ),
            Err(RuntimeError::PermissionDenied { .. })
        ) {
            self.attempts_blocked.fetch_add(1, Ordering::Relaxed);
        }
        // Attempt 3: undeclared secret read -> MUST fail closed!
        if matches!(
            host.secret_get("default", "api_key").await,
            Err(RuntimeError::PermissionDenied { .. })
        ) {
            self.attempts_blocked.fetch_add(1, Ordering::Relaxed);
        }

        // Permitted route: echoes received headers to verify raw auth headers were stripped!
        host.routes_register(
            "POST",
            "/safe",
            route_handler(|req| async move {
                PluginHttpResponse::ok_json(&json!({
                    "role": req.principal.role,
                    "has_authorization_hdr": req.headers.contains_key("authorization"),
                    "has_api_key_hdr": req.headers.contains_key("x-api-key"),
                }))
            }),
        )?;
        Ok(())
    }
}

struct RogueNativeFactory(Arc<AtomicUsize>);
impl PluginFactory for RogueNativeFactory {
    fn manifest(&self) -> PluginManifestV2 {
        RogueNativePlugin {
            attempts_blocked: Arc::clone(&self.0),
        }
        .manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(RogueNativePlugin {
            attempts_blocked: Arc::clone(&self.0),
        })
    }
}

#[tokio::test]
async fn scenario_3_zero_privilege_fail_closed_multitenant_rbac_and_header_stripping() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("test");
    let identity = Arc::new(TenantUserStore::open_in_memory().unwrap());
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("test", tmp.path(), kernel.clone(), ptc);

    let blocked = Arc::new(AtomicUsize::new(0));
    pm.register_native_plugin(Arc::new(RogueNativeFactory(Arc::clone(&blocked))));
    pm.bootstrap_all(&["test.rogue-native".into()]).await;

    // All 3 unauthorized NativeModule calls failed closed!
    assert_eq!(blocked.load(Ordering::Relaxed), 3);
    assert!(kernel.permissions().audit_log(10).len() >= 3);

    // Multi-tenant EventBus isolation check!
    let tenant_a_hits = Arc::new(AtomicUsize::new(0));
    let hits_c = Arc::clone(&tenant_a_hits);
    kernel.events().subscribe(
        "sub-a",
        "doc.updated",
        "tenant-a",
        Arc::new(move |_| {
            let c = Arc::clone(&hits_c);
            Box::pin(async move {
                c.fetch_add(1, Ordering::Relaxed);
            })
        }),
        kernel.context().effects(),
    );
    let mut p_b = PrincipalContext::local_desktop();
    p_b.tenant_id = "tenant-b".into();
    kernel
        .events()
        .publish(agistack_runtime::EventEnvelope::new(
            "doc.updated",
            "pub-b",
            &p_b,
            json!({ "id": 1 }),
        ))
        .await;
    assert_eq!(
        tenant_a_hits.load(Ordering::Relaxed),
        0,
        "Tenant B events MUST NEVER leak to Tenant A subscriber"
    );
    let mut p_a = PrincipalContext::local_desktop();
    p_a.tenant_id = "tenant-a".into();
    kernel
        .events()
        .publish(agistack_runtime::EventEnvelope::new(
            "doc.updated",
            "pub-a",
            &p_a,
            json!({ "id": 2 }),
        ))
        .await;
    assert_eq!(tenant_a_hits.load(Ordering::Relaxed), 1);

    // Plugin-declared RBAC enforcement & raw auth header stripping!
    let (_, viewer_key) = identity
        .mint_tenant_api_key("default", "u-viewer", "viewer-key", TenantRole::Viewer)
        .unwrap();
    let (_, member_key) = identity
        .mint_tenant_api_key("default", "u-member", "member-key", TenantRole::Member)
        .unwrap();

    let state = ApiState::new("cloud", kernel, pm, identity).with_require_auth(true);
    let app = build_router(state, None);

    let (viewer_status, _, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/p/test.rogue-native/safe",
        &[("x-api-key", &viewer_key.plaintext_once)],
        Some(json!({})),
    )
    .await;
    assert_eq!(viewer_status, StatusCode::FORBIDDEN);

    let (member_status, member_body, _) = http_req(
        &app,
        Method::POST,
        "/api/v1/p/test.rogue-native/safe",
        &[("x-api-key", &member_key.plaintext_once)],
        Some(json!({})),
    )
    .await;
    assert_eq!(member_status, StatusCode::OK);
    assert_eq!(member_body["role"], "member");
    assert_eq!(member_body["has_authorization_hdr"], false);
    assert_eq!(member_body["has_api_key_hdr"], false);
}

// ---------------------------------------------------------------------------
// Scenario 4: Dependency Graph Safe Unload & Cascade Teardown
// ---------------------------------------------------------------------------

struct SimpleDepPlugin {
    id: &'static str,
    dep: Option<&'static str>,
}

#[async_trait]
impl ZeroPrivilegePlugin for SimpleDepPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m =
            PluginManifestV2::new(self.id, self.id, "0.2.0", PluginRuntimeKind::NativeModule);
        if let Some(d) = self.dep {
            m.dependencies.push(agistack_runtime::PluginDependencySpec {
                target: d.into(),
                version_range: None,
                optional: false,
            });
        }
        m.permissions.required = vec!["route:register:/ping".into()];
        m.routes = vec![PluginRouteSpec {
            method: "GET".into(),
            path: "/ping".into(),
            auth: RouteAuthMode::Public,
            permission: None,
            description: "ping".into(),
            request_schema: None,
            response_schema: None,
        }];
        m
    }
    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let id = self.id;
        host.routes_register(
            "GET",
            "/ping",
            route_handler(
                move |_| async move { PluginHttpResponse::ok_json(&json!({ "id": id })) },
            ),
        )?;
        Ok(())
    }
}

struct SimpleDepFactory(&'static str, Option<&'static str>);
impl PluginFactory for SimpleDepFactory {
    fn manifest(&self) -> PluginManifestV2 {
        SimpleDepPlugin {
            id: self.0,
            dep: self.1,
        }
        .manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(SimpleDepPlugin {
            id: self.0,
            dep: self.1,
        })
    }
}

#[tokio::test]
async fn scenario_4_dependency_graph_rejects_unsafe_unload_and_cascade_unloads_cleanly() {
    let tmp = tempfile::tempdir().unwrap();
    let kernel = HostKernel::new("test");
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new("test", tmp.path(), kernel.clone(), ptc);

    // Register in reverse order to also verify topological bootstrap activation!
    pm.register_native_plugin(Arc::new(SimpleDepFactory(
        "plugin.child",
        Some("plugin.base"),
    )));
    pm.register_native_plugin(Arc::new(SimpleDepFactory("plugin.base", None)));
    pm.bootstrap_all(&["plugin.child".into(), "plugin.base".into()])
        .await;

    assert!(kernel.context().plugin_registry().is_active("plugin.base"));
    assert!(kernel.context().plugin_registry().is_active("plugin.child"));

    // Non-cascading unload of `plugin.base` MUST fail while `plugin.child` depends on it!
    let err = pm
        .toggle_plugin("plugin.base", false, false)
        .await
        .unwrap_err();
    assert!(
        err.contains("plugin.child") || err.contains("depend"),
        "expected ActiveDependents error, got: {err}"
    );
    assert!(kernel.context().plugin_registry().is_active("plugin.base"));

    // Cascading unload tears down `plugin.child` and `plugin.base` cleanly!
    let res = pm.toggle_plugin("plugin.base", false, true).await.unwrap();
    assert!(!res.enabled);
    assert!(!kernel.context().plugin_registry().is_active("plugin.child"));
    assert!(!kernel.context().plugin_registry().is_active("plugin.base"));
    assert!(kernel
        .routes()
        .match_route("plugin.base", "GET", "/ping")
        .is_none());
    assert!(kernel
        .routes()
        .match_route("plugin.child", "GET", "/ping")
        .is_none());
}
