use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};

use agistack_core::ports::ToolHost;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PluginManifestV2, PluginRouteSpec,
    PluginRuntimeKind, PluginRuntimeLimits, PluginRuntimeSpec, PluginToolSpec, PrincipalContext,
    RouteAuthMode, RuntimeResult, ScopedSecretPort, Volatile,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::execution::PackageZeroPrivilegePlugin;
use crate::wasm_host::WasmPluginToolHost;

#[derive(Default)]
struct InMemorySecretPort {
    map: RwLock<BTreeMap<(String, String, String), String>>,
}

#[async_trait]
impl ScopedSecretPort for InMemorySecretPort {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        Ok(self
            .map
            .read()
            .unwrap()
            .get(&(tenant_id.into(), plugin_id.into(), key.into()))
            .cloned())
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.map.write().unwrap().insert(
            (tenant_id.into(), plugin_id.into(), key.into()),
            value.into(),
        );
        Ok(())
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        Ok(self
            .map
            .write()
            .unwrap()
            .remove(&(tenant_id.into(), plugin_id.into(), key.into()))
            .is_some())
    }
}

#[tokio::test]
async fn executes_wasm_tool_route_and_event_with_live_config() {
    let dir = std::env::temp_dir().join(format!("agistack-wasm-full-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.js"),
        r#"
        async function handleTool(tool, args, config) {
            return { message: `${config.prefix || "Hi"}, ${args.who}!` };
        }
        async function handleRoute(req, config) {
            return {
                status: 200,
                body: {
                    echoed: req.body,
                    prefix: config.prefix,
                    headers: req.headers,
                }
            };
        }
        async function handleEvent(env, config) {
            return { handled: env.topic, prefix: config.prefix };
        }
        "#,
    )
    .unwrap();

    let spec = PluginRuntimeSpec {
        execution: None,
        activation: None,
        parallel: false,
        bytecode_entry: None,
        kind: PluginRuntimeKind::WasmJs,
        entry: Some("index.js".into()),
        tools: vec![PluginToolSpec {
            name: "greet_wasm".into(),
            description: "Greets target".into(),
            input_schema: json!({ "type": "object" }),
            read_only: true,
            mutating: false,
            elevated: false,
        }],
        allowed_host_tools: Vec::new(),
        mcp_servers: Vec::new(),
        limits: PluginRuntimeLimits {
            max_fuel: Some(50_000_000),
            max_wall_ms: Some(5_000),
            max_memory_bytes: None,
        },
    };

    let cfg = Arc::new(Volatile::new(json!({ "prefix": "Welcome" })));
    let host = WasmPluginToolHost::from_runtime_spec(
        "demo-wasm",
        &dir,
        &spec,
        Arc::new(WasmtimePtcRuntime::new()),
        Arc::clone(&cfg),
    )
    .unwrap();

    assert_eq!(host.quota.max_memory_bytes, 16 * 1024 * 1024);
    let mut limited = spec.clone();
    limited.limits.max_memory_bytes = Some(8 * 1024 * 1024);
    let smaller = WasmPluginToolHost::from_runtime_spec(
        "demo-wasm",
        &dir,
        &limited,
        Arc::new(WasmtimePtcRuntime::new()),
        Arc::clone(&cfg),
    )
    .unwrap();
    assert_eq!(smaller.quota.max_memory_bytes, 8 * 1024 * 1024);

    let out = host.call("greet_wasm", r#"{"who":"World"}"#).await.unwrap();
    assert!(out.contains("Welcome, World!"));

    let mut headers = BTreeMap::new();
    headers.insert("Authorization".into(), "Bearer secret-jwt".into());
    headers.insert("X-Agistack-Ipc-Secret".into(), "ipc-secret".into());
    headers.insert("Cookie".into(), "sid=abc".into());
    headers.insert("X-Safe-Header".into(), "safe-val".into());

    let route_resp = host
        .call_route(PluginHttpRequest {
            method: "POST".into(),
            plugin_id: "demo-wasm".into(),
            relative_path: "/echo".into(),
            full_path: "/api/v1/p/demo-wasm/echo".into(),
            path_params: BTreeMap::new(),
            query: BTreeMap::new(),
            headers,
            body: br#"{"x":1}"#.to_vec(),
            principal: PrincipalContext::local_desktop(),
            trace_id: "t1".into(),
        })
        .await;
    assert_eq!(route_resp.status, 200);
    let parsed: Value = serde_json::from_slice(route_resp.body_bytes()).unwrap();
    assert_eq!(parsed["prefix"], "Welcome");
    assert_eq!(parsed["echoed"]["x"], 1);
    assert_eq!(parsed["headers"]["x-safe-header"], "safe-val");
    assert!(parsed["headers"].get("authorization").is_none());
    assert!(parsed["headers"].get("x-agistack-ipc-secret").is_none());
    assert!(parsed["headers"].get("cookie").is_none());

    cfg.set(json!({ "prefix": "Hola" }));
    let ev_out = host
        .call_event(EventEnvelope::new(
            "demo.ping",
            "caller",
            &PrincipalContext::local_desktop(),
            json!({}),
        ))
        .await
        .unwrap();
    assert_eq!(ev_out["prefix"], "Hola");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wasm_host_api_enforces_capabilities_tenant_isolation_and_blocks_bridge_proxy() {
    let dir = std::env::temp_dir().join(format!("agistack-wasm-host-api-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.js"),
        r#"
        async function handleRoute(req, _cfg) {
            if (req.body && req.body.op === "storage") {
                await host.storage.set("k1", { v: req.body.val });
                const got = await host.storage.get("k1");
                const keys = await host.storage.list("k");
                return { status: 200, body: { got, keys } };
            }
            if (req.body && req.body.op === "secret") {
                await host.secret.set("s1", "top-secret-val");
                const got = await host.secret.get("s1");
                const deleted = await host.secret.delete("s1");
                return { status: 200, body: { got, deleted } };
            }
            if (req.body && req.body.op === "bypass_bridge") {
                return await tools["__agistack_host_api"]({ op: "storage.list" });
            }
            return { status: 200, body: { ok: true } };
        }
        "#,
    )
    .unwrap();

    let mut manifest = PluginManifestV2::new(
        "ext.hostapi",
        "Host API Demo",
        "1.0.0",
        PluginRuntimeKind::WasmJs,
    );
    manifest.runtime.entry = Some("index.js".into());
    manifest.permissions.required = vec![
        "route:register:/run".into(),
        "storage:kv:self".into(),
        "secret:self".into(),
    ];
    manifest.routes.push(PluginRouteSpec {
        response_mode: Default::default(),
        method: "POST".into(),
        path: "/run".into(),
        auth: RouteAuthMode::Required,
        permission: None,
        description: "Run host api".into(),
        request_schema: None,
        response_schema: None,
    });

    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(InMemorySecretPort::default()));

    let plugin = Arc::new(PackageZeroPrivilegePlugin {
        sidecars: Default::default(),
        replacing: false,
        signed_js: None,
        compiled: None,
        package_dir: dir.clone(),
        manifest: manifest.clone(),
        ptc: Arc::new(WasmtimePtcRuntime::new()),
    });
    kernel.mount_plugin(plugin, None, None).await.unwrap();

    let matched = kernel
        .routes()
        .match_route("ext.hostapi", "POST", "/run")
        .unwrap();
    let tenant_a = PrincipalContext {
        tenant_id: "tenant-a".into(),
        user_id: "u1".into(),
        email: String::new(),
        role: "member".into(),
        permissions: BTreeSet::new(),
        auth_method: "jwt".into(),
    };
    let make_req = |body: Value, p: PrincipalContext| PluginHttpRequest {
        method: "POST".into(),
        plugin_id: "ext.hostapi".into(),
        relative_path: "/run".into(),
        full_path: "/api/v1/p/ext.hostapi/run".into(),
        path_params: BTreeMap::new(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: serde_json::to_vec(&body).unwrap(),
        principal: p,
        trace_id: "t".into(),
    };

    // Storage roundtrip succeeds.
    let resp = (matched.handler)(make_req(
        json!({ "op": "storage", "val": 42 }),
        tenant_a.clone(),
    ))
    .await;
    assert_eq!(resp.status, 200);
    let body: Value = serde_json::from_slice(resp.body_bytes()).unwrap();
    assert_eq!(body["got"]["v"], 42);
    assert_eq!(body["keys"], json!(["k1"]));

    // Secret roundtrip succeeds.
    let resp_sec = (matched.handler)(make_req(json!({ "op": "secret" }), tenant_a.clone())).await;
    assert_eq!(resp_sec.status, 200);
    let body_sec: Value = serde_json::from_slice(resp_sec.body_bytes()).unwrap();
    assert_eq!(body_sec["got"], "top-secret-val");
    assert_eq!(body_sec["deleted"], true);

    // Direct access to reserved __agistack_host_api on `tools` Proxy is blocked!
    let resp_bypass =
        (matched.handler)(make_req(json!({ "op": "bypass_bridge" }), tenant_a.clone())).await;
    assert_eq!(resp_bypass.status, 500);
    assert!(String::from_utf8_lossy(resp_bypass.body_bytes()).contains("forbidden"));

    // Revoking storage:kv:self fails closed with HTTP 403!
    kernel
        .permissions()
        .set_plugin_grants("ext.hostapi", vec!["route:register:/run".into()]);
    let resp_denied =
        (matched.handler)(make_req(json!({ "op": "storage", "val": 99 }), tenant_a)).await;
    assert_eq!(resp_denied.status, 403);

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn wasm_prelude_isolates_globals_lexical_scope_and_resists_prototype_tampering() {
    let dir = std::env::temp_dir().join(format!(
        "agistack-wasm-prelude-iso-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("index.js"),
        r#"
        async function handleRoute(req, _cfg) {
            const out = {
                rawToolsType: typeof __agistack_raw_tools,
                hostCallType: typeof __agistack_host_call,
                agistackInputType: typeof __agistack_input,
                setupToolsType: typeof globalThis.__ptc_setup_tools,
                globalToolsBlocked: false,
                localToolsBlocked: false,
                reassignHostFailed: false,
                reassignToolsFailed: false,
                assignTamperResisted: false,
            };
            try {
                await globalThis.tools["__agistack_host_api"]({ op: "storage.list" });
            } catch (e) {
                out.globalToolsBlocked = String(e.message || e).includes("forbidden");
            }
            try {
                await tools["__agistack_host_api"]({ op: "storage.list" });
            } catch (e) {
                out.localToolsBlocked = String(e.message || e).includes("forbidden");
            }
            try {
                globalThis.host = { hacked: true };
            } catch (_e) {
                out.reassignHostFailed = true;
            }
            if (globalThis.host === host && globalThis.host.hacked !== true) {
                out.reassignHostFailed = true;
            }
            try {
                globalThis.tools = { hacked: true };
            } catch (_e) {
                out.reassignToolsFailed = true;
            }
            if (globalThis.tools === tools && globalThis.tools.hacked !== true) {
                out.reassignToolsFailed = true;
            }

            // Tamper with Object.assign and Object.prototype: host.storage must remain unaffected!
            Object.assign = () => { throw new Error("Object.assign hijacked"); };
            Object.prototype.op = "secret.delete";
            Object.prototype.key = "polluted";
            await host.storage.set("clean_key", { ok: true });
            const val = await host.storage.get("clean_key");
            out.assignTamperResisted = Boolean(val && val.ok === true);
            delete Object.prototype.op;
            delete Object.prototype.key;

            return { status: 200, body: out };
        }
        "#,
    )
    .unwrap();

    let mut manifest = PluginManifestV2::new(
        "ext.prelude.iso",
        "Prelude Isolation",
        "1.0.0",
        PluginRuntimeKind::WasmJs,
    );
    manifest.runtime.entry = Some("index.js".into());
    manifest.permissions.required = vec!["route:register:/iso".into(), "storage:kv:self".into()];
    manifest.routes.push(PluginRouteSpec {
        response_mode: Default::default(),
        method: "POST".into(),
        path: "/iso".into(),
        auth: RouteAuthMode::Required,
        permission: None,
        description: "Test prelude isolation".into(),
        request_schema: None,
        response_schema: None,
    });

    let kernel = HostKernel::new("desktop");
    let plugin = Arc::new(PackageZeroPrivilegePlugin {
        sidecars: Default::default(),
        replacing: false,
        signed_js: None,
        compiled: None,
        package_dir: dir.clone(),
        manifest,
        ptc: Arc::new(WasmtimePtcRuntime::new()),
    });
    kernel.mount_plugin(plugin, None, None).await.unwrap();

    let matched = kernel
        .routes()
        .match_route("ext.prelude.iso", "POST", "/iso")
        .unwrap();
    let resp = (matched.handler)(PluginHttpRequest {
        method: "POST".into(),
        plugin_id: "ext.prelude.iso".into(),
        relative_path: "/iso".into(),
        full_path: "/api/v1/p/ext.prelude.iso/iso".into(),
        path_params: BTreeMap::new(),
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: b"{}".to_vec(),
        principal: PrincipalContext::local_desktop(),
        trace_id: "iso-1".into(),
    })
    .await;
    assert_eq!(
        resp.status,
        200,
        "body: {}",
        String::from_utf8_lossy(resp.body_bytes())
    );
    let body: Value = serde_json::from_slice(resp.body_bytes()).unwrap();
    assert_eq!(body["rawToolsType"], "undefined");
    assert_eq!(body["hostCallType"], "undefined");
    assert_eq!(body["agistackInputType"], "undefined");
    assert_eq!(body["setupToolsType"], "undefined");
    assert_eq!(body["globalToolsBlocked"], true);
    assert_eq!(body["localToolsBlocked"], true);
    assert_eq!(body["reassignHostFailed"], true);
    assert_eq!(body["reassignToolsFailed"], true);
    assert_eq!(body["assignTamperResisted"], true);

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
