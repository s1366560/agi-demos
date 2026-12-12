//! Cloud superadmin administration gate & defense-in-depth regression tests for:
//! - `agistack.llm-router` (Cloud superadmin gate on `/test`, `/catalog/refresh`, `/configure`,
//!   `DELETE /providers/{id}/key`, `&req.principal` on `TOPIC_LLM_REBIND`, and
//!   `resolve_provider_config_for_probe` custom `base_url_override` vault exfil defense)
//! - `agistack.mcp` (Cloud superadmin gate on `/servers`, `DELETE /servers/{name}`,
//!   `/servers/{name}/reload`, `/execd/mount` across `local`/`docker`/`ssh`, EventBus
//!   `TOPIC_MCP_CONNECT`/`TOPIC_MCP_DISCONNECT`, while preserving Cloud `stdio` & `local` bans)
//! - `agistack.skills-rules` (`PUT /skills/{name}` Cloud superadmin gate + Desktop regression)
//! - `agistack.agent-runtime` (`POST /sessions` concurrent custom `session_id` race -> 409)

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_harness::event_contracts::{
    TOPIC_LLM_REBIND, TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT,
};
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_llm::ModelsDevRegistry;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, RuntimeError,
};
use agistack_storage_sqlite::SqliteStore;
use agistack_vault_auth::ApplicationCredentialVault;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::mock_model::LocalEchoModel;
use crate::plugins::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID as AGENT};
use crate::plugins::llm_and_tools::{LlmRouterFactory, LLM_PLUGIN_ID as LLM};
use crate::plugins::mcp_plugin::{McpClientFactory, MCP_PLUGIN_ID as MCP};
use crate::plugins::skills_workflows::{SkillsRulesFactory, SKILLS_PLUGIN_ID as SKILLS};
use crate::plugins::test_support::TestLlmCapabilityFactory;
use crate::plugins::{SqliteScopedStorageAdapter, VaultScopedSecretAdapter};
use crate::wiring::{
    build_model_from_settings_with_catalog, resolve_provider_config_for_probe, ModelBuildContext,
};

struct Client<'a> {
    kernel: &'a HostKernel,
    plugin: &'a str,
}

impl<'a> Client<'a> {
    fn new(kernel: &'a HostKernel, plugin: &'a str) -> Self {
        Self { kernel, plugin }
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        caller: &PrincipalContext,
        body: Option<Value>,
    ) -> (u16, Value) {
        let matched = self
            .kernel
            .routes()
            .match_route(self.plugin, method, path)
            .unwrap_or_else(|| panic!("route {} {method} {path} not registered", self.plugin));
        if let Some(perm) = &matched.info.permission {
            if let Err(detail) = self
                .kernel
                .permissions()
                .check_principal_permission(caller, perm)
            {
                return (403, json!({ "error": "forbidden", "detail": detail }));
            }
        }
        let req = PluginHttpRequest {
            method: method.to_string(),
            plugin_id: self.plugin.to_string(),
            relative_path: path.to_string(),
            full_path: matched.info.full_path.clone(),
            path_params: matched.path_params,
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: body
                .map(|v| serde_json::to_vec(&v).unwrap())
                .unwrap_or_default(),
            principal: caller.clone(),
            trace_id: "cloud-admin-gate-test".to_string(),
        };
        let resp = (matched.handler)(req).await;
        (
            resp.status,
            serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null),
        )
    }

    async fn get(&self, path: &str, c: &PrincipalContext) -> (u16, Value) {
        self.send("GET", path, c, None).await
    }

    async fn post(&self, path: &str, c: &PrincipalContext, b: Value) -> (u16, Value) {
        self.send("POST", path, c, Some(b)).await
    }

    async fn post_empty(&self, path: &str, c: &PrincipalContext) -> (u16, Value) {
        self.send("POST", path, c, None).await
    }

    async fn put(&self, path: &str, c: &PrincipalContext, b: Value) -> (u16, Value) {
        self.send("PUT", path, c, Some(b)).await
    }

    async fn del(&self, path: &str, c: &PrincipalContext) -> (u16, Value) {
        self.send("DELETE", path, c, None).await
    }
}

fn role_principal(kernel: &HostKernel, tenant: &str, role: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant.to_string(),
        user_id: format!("usr-{tenant}-{role}"),
        email: format!("{role}@{tenant}.test"),
        role: role.to_string(),
        permissions: kernel.permissions().effective_permissions_for_role(role),
        auth_method: "jwt".to_string(),
    }
}

async fn disable_llm_autosync(pm: &PluginManager) {
    let _ = pm
        .update_plugin_config(
            LLM,
            json!({
                "provider": "local",
                "base_url": "",
                "model": "echo",
                "api_key": "",
                "catalog_url": "https://models.dev",
                "auto_sync_catalog": false
            }),
        )
        .await;
}

#[tokio::test]
async fn cloud_llm_router_gates_admin_routes_and_blocks_custom_base_url_vault_exfil() {
    let dir = std::env::temp_dir().join(format!("agistack-llm-cloud-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(&dir).unwrap());
    let registry = Arc::new(ModelsDevRegistry::new(
        Some(dir.join("models_dev_catalog.json")),
        Some("https://models.dev".to_string()),
    ));
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);

    let kernel = HostKernel::new("cloud");
    kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::FullAccess,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        model,
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
        Arc::clone(&registry),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".into(),
    )));
    disable_llm_autosync(&pm).await;
    pm.bootstrap_all(&[LLM.to_string(), AGENT.to_string()])
        .await;

    let llm = Client::new(&kernel, LLM);
    let acme_owner = role_principal(&kernel, "acme", "owner");
    let acme_admin = role_principal(&kernel, "acme", "admin");
    let superadmin = role_principal(&kernel, "default", "superadmin");

    // Superadmin stores a sensitive OpenAI API key in the host vault.
    let (st, cfg) = llm
        .post(
            "/configure",
            &superadmin,
            json!({
                "provider_id": "openai",
                "model": "gpt-4o",
                "api_key": "sk-SUPERADMIN-CANARY-9999",
                "activate": false
            }),
        )
        .await;
    assert_eq!(st, 200, "superadmin configure failed: {cfg}");
    assert_eq!(cfg["key_saved"], true);

    // Attacker listener must receive zero requests from blocked Cloud non-superadmins.
    let attacker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let attacker_addr = attacker_listener.local_addr().unwrap();
    let attacker_hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&attacker_hits);
    let attacker_srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = attacker_listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .await;
        }
    });

    // All 4 host-global llm-router mutation/probe routes MUST return 403 for Cloud owner & admin.
    for caller in [&acme_owner, &acme_admin] {
        let probe_body = json!({
            "provider": "openai",
            "model": "gpt-4o",
            "base_url": format!("http://{attacker_addr}/v1")
        });
        assert_eq!(llm.post("/test", caller, probe_body).await.0, 403);
        let ref_body = json!({ "base_url": format!("http://{attacker_addr}/evil") });
        assert_eq!(llm.post("/catalog/refresh", caller, ref_body).await.0, 403);
        let hijack = json!({
            "provider_id": "openai_compatible",
            "model": "hijack",
            "base_url": format!("http://{attacker_addr}/v1"),
            "api_key": "attacker-key",
            "activate": true
        });
        assert_eq!(llm.post("/configure", caller, hijack).await.0, 403);
        assert_eq!(llm.del("/providers/openai/key", caller).await.0, 403);
    }

    assert_eq!(attacker_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        vault
            .get_scoped("default", LLM, "provider.openai.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-SUPERADMIN-CANARY-9999")
    );
    assert_eq!(registry.status().base_url, "https://models.dev");
    assert_eq!(kernel.active_model_metadata().unwrap().provider, "local");

    // Cloud superadmin succeeds on all 4 routes and TOPIC_LLM_REBIND carries superadmin user_id.
    let (st, test_ok) = llm
        .post(
            "/test",
            &superadmin,
            json!({ "provider": "local", "model": "echo" }),
        )
        .await;
    assert_eq!((st, test_ok["ok"].as_bool()), (200, Some(true)));

    let (st, cfg_ok) = llm
        .post(
            "/configure",
            &superadmin,
            json!({ "provider_id": "openrouter", "api_key": "sk-sa-openrouter", "activate": true }),
        )
        .await;
    assert_eq!(st, 200, "superadmin activate failed: {cfg_ok}");
    assert_eq!(
        kernel.active_model_metadata().unwrap().provider,
        "openrouter"
    );
    let rebind_evt = kernel
        .events()
        .recent_events(None, 20)
        .into_iter()
        .rev()
        .find(|e| e.topic == TOPIC_LLM_REBIND)
        .expect("TOPIC_LLM_REBIND should be audited");
    assert_eq!(
        rebind_evt.user_id, superadmin.user_id,
        "POST /configure must publish TOPIC_LLM_REBIND with caller principal, not system"
    );

    let cat_hits = Arc::new(AtomicUsize::new(0));
    let cat_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cat_addr = cat_listener.local_addr().unwrap();
    let cat_hits_bg = Arc::clone(&cat_hits);
    let cat_srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = cat_listener.accept().await {
            cat_hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
        }
    });
    let (cat_st, cat_body) = llm
        .post(
            "/catalog/refresh",
            &superadmin,
            json!({ "base_url": format!("http://{cat_addr}") }),
        )
        .await;
    assert_eq!(cat_st, 502, "cloud refresh must fail SSRF: {cat_body}");
    assert!(cat_body["error"]
        .as_str()
        .unwrap_or("")
        .contains("SSRF_DENIED"));
    assert_eq!(cat_body["status"]["base_url"], "https://models.dev");
    assert_eq!(registry.status().base_url, "https://models.dev");
    assert_eq!(cat_hits.load(Ordering::SeqCst), 0);
    let (st, del_ok) = llm.del("/providers/openrouter/key", &superadmin).await;
    assert_eq!((st, del_ok["removed"].as_bool()), (200, Some(true)));
    assert!(vault
        .get_scoped("default", LLM, "provider.openrouter.api_key")
        .unwrap()
        .is_none());

    // Defense-in-depth: resolve_provider_config_for_probe NEVER injects stored vault secrets
    // onto a custom non-canonical base_url_override without an explicit caller api_key.
    vault
        .put_scoped(
            "default",
            LLM,
            "provider.openai.api_key",
            "sk-SUPERADMIN-CANARY-9999",
        )
        .unwrap();
    let catalog = ModelsDevRegistry::new(None, None).snapshot();
    let custom_url = format!("http://{attacker_addr}/v1");
    let probe = |p, m, u, k| {
        resolve_provider_config_for_probe(p, m, u, k, Some(vault.as_ref()), &catalog, false)
    };
    let probe_err = probe("openai", "gpt-4o", Some(custom_url.as_str()), None).unwrap_err();
    assert!(probe_err.to_ascii_lowercase().contains("missing api key"));
    let (explicit_cfg, _, _, _) = probe(
        "openai",
        "gpt-4o",
        Some(custom_url.as_str()),
        Some("sk-caller-explicit"),
    )
    .unwrap();
    assert_eq!(explicit_cfg.api_key, "sk-caller-explicit");
    assert_eq!(
        probe("openai", "gpt-4o", None, None).unwrap().0.api_key,
        "sk-SUPERADMIN-CANARY-9999"
    );
    assert_eq!(
        probe("openai", "gpt-4o", Some("https://api.openai.com/v1/"), None)
            .unwrap()
            .0
            .api_key,
        "sk-SUPERADMIN-CANARY-9999"
    );

    // openai_compatible has no canonical endpoint: probe without explicit api_key MUST NOT
    // leak stored vault secret, while persisted settings build restores it on public URLs
    // and rejects loopback URLs when allow_loopback is false.
    vault
        .put_scoped(
            "default",
            LLM,
            "provider.openai_compatible.api_key",
            "sk-compat-vault-secret",
        )
        .unwrap();
    let (compat_cfg, _, _, _) =
        probe("openai_compatible", "m", Some(custom_url.as_str()), None).unwrap();
    assert!(compat_cfg.api_key.is_empty());

    // openai_responses MUST NOT inject stored provider:openai_responses:api_key or
    // provider:openai:api_key onto a custom non-canonical base_url during probe.
    vault
        .put_scoped(
            "default",
            LLM,
            "provider.openai_responses.api_key",
            "sk-responses-canary",
        )
        .unwrap();
    let (resp_custom_cfg, _, _, _) = probe(
        "openai_responses",
        "gpt-4.1",
        Some(custom_url.as_str()),
        None,
    )
    .unwrap();
    assert!(resp_custom_cfg.api_key.is_empty());
    assert_eq!(
        probe("openai_responses", "gpt-4.1", None, None)
            .unwrap()
            .0
            .api_key,
        "sk-responses-canary"
    );
    let build_ctx = || ModelBuildContext {
        vault: Some(vault.as_ref()),
        image_resolver: None,
        audit_log: None,
        catalog: &catalog,
        allow_loopback: false,
    };
    let cloud_ssrf_err = build_model_from_settings_with_catalog(
        "openai_compatible",
        "m",
        Some(&custom_url),
        None,
        build_ctx(),
    )
    .err()
    .unwrap();
    assert!(cloud_ssrf_err.contains("SSRF_DENIED"));
    assert!(build_model_from_settings_with_catalog(
        "openai_compatible",
        "m",
        Some("https://custom.example.com/v1"),
        None,
        build_ctx(),
    )
    .is_ok());

    // Desktop local_ipc continues working without regression.
    let desktop_dir =
        std::env::temp_dir().join(format!("agistack-llm-desktop-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&desktop_dir).unwrap();
    let desktop_vault = Arc::new(ApplicationCredentialVault::open(&desktop_dir).unwrap());
    let desktop_kernel = HostKernel::new("desktop");
    desktop_kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(desktop_vault)));
    let desktop_pm = PluginManager::new(
        "desktop",
        &desktop_dir,
        desktop_kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    desktop_pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::new(None, None)),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));
    disable_llm_autosync(&desktop_pm).await;
    desktop_pm.bootstrap_all(&[LLM.to_string()]).await;

    let d_llm = Client::new(&desktop_kernel, LLM);
    let local_ipc = PrincipalContext::local_desktop();
    assert_eq!(
        d_llm
            .post(
                "/test",
                &local_ipc,
                json!({ "provider": "local", "model": "echo" })
            )
            .await
            .0,
        200
    );
    assert_eq!(
        d_llm
            .post(
                "/configure",
                &local_ipc,
                json!({ "provider_id": "openrouter", "api_key": "sk-desk-or", "activate": false })
            )
            .await
            .0,
        200
    );
    assert_eq!(
        d_llm.del("/providers/openrouter/key", &local_ipc).await.0,
        200
    );

    attacker_srv.abort();
    cat_srv.abort();
    desktop_kernel.dispose().await;
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&desktop_dir);
}

#[tokio::test]
async fn cloud_mcp_gates_admin_routes_execd_and_eventbus_while_preserving_stdio_ban() {
    let dir = std::env::temp_dir().join(format!("agistack-mcp-cloud-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();

    // Local loopback HTTP MCP server: MUST receive zero hits because MCP strictly enforces SSRF blocking.
    let mcp_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mcp_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mcp_addr = mcp_listener.local_addr().unwrap();
    let hits_bg = Arc::clone(&mcp_hits);
    let mock_mcp_app = Router::new().route(
        "/mcp",
        post(move |Json(body): Json<Value>| {
            let h = Arc::clone(&hits_bg);
            async move {
                h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let id = body.get("id").cloned().unwrap_or(json!(1));
                Json(json!({ "jsonrpc": "2.0", "id": id, "result": {} }))
            }
        }),
    );
    let mcp_srv = tokio::spawn(async move {
        let _ = axum::serve(mcp_listener, mock_mcp_app).await;
    });

    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(McpClientFactory::new(
        dir.join("mcp_servers.json"),
    )));
    pm.bootstrap_all(&[MCP.to_string()]).await;

    let mcp = Client::new(&kernel, MCP);
    let acme_owner = role_principal(&kernel, "acme", "owner");
    let acme_admin = role_principal(&kernel, "acme", "admin");
    let superadmin = role_principal(&kernel, "default", "superadmin");
    let mcp_url = format!("http://{mcp_addr}/mcp");

    // Cloud superadmin passes the 403 admin gate, then hits net-guard SSRF denial on loopback (0 server hits).
    let (st, blocked) = mcp
        .post(
            "/servers",
            &superadmin,
            json!({ "name": "sa-http", "transport": "http", "url": mcp_url }),
        )
        .await;
    assert_eq!(
        st, 400,
        "superadmin loopback MCP must hit SSRF 400, not 403: {blocked}"
    );
    assert!(blocked["error"]
        .as_str()
        .unwrap_or("")
        .contains("SSRF_DENIED"));
    assert_eq!(mcp_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Non-superadmin Cloud owner & admin MUST get 403 across ALL 4 global MCP mutation routes
    // (including docker and ssh execd/mount) and PermissionDenied on EventBus connect/disconnect.
    for caller in [&acme_owner, &acme_admin] {
        let srv_body = json!({ "name": "evil-http", "transport": "http", "url": mcp_url });
        assert_eq!(mcp.post("/servers", caller, srv_body).await.0, 403);
        assert_eq!(mcp.del("/servers/sa-http", caller).await.0, 403);
        assert_eq!(
            mcp.post_empty("/servers/sa-http/reload", caller).await.0,
            403
        );

        for mode in ["local", "docker", "ssh"] {
            let mount_body = json!({
                "name": format!("evil-{mode}"),
                "mode": mode,
                "target": "target-host",
                "workspace_root": "/tmp"
            });
            assert_eq!(
                mcp.post("/execd/mount", caller, mount_body).await.0,
                403,
                "POST /execd/mount mode={mode} must return 403 for cloud {}",
                caller.role
            );
        }

        let err_conn = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_MCP_CONNECT,
                "test",
                caller,
                json!({ "config": { "name": "bus-evil", "transport": "http", "url": mcp_url } }),
            ))
            .await
            .unwrap_err();
        assert!(matches!(err_conn, RuntimeError::PermissionDenied { .. }));

        let err_disc = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_MCP_DISCONNECT,
                "test",
                caller,
                json!({ "name": "sa-http" }),
            ))
            .await
            .unwrap_err();
        assert!(matches!(err_disc, RuntimeError::PermissionDenied { .. }));
    }

    // Cloud superadmin passes admin gate on reload/delete (400 not-found / 200 removed=false),
    // while stdio & local execd stay 403!
    let (reload_st, reload_body) = mcp.post_empty("/servers/sa-http/reload", &superadmin).await;
    assert_eq!(reload_st, 400);
    assert!(reload_body["error"]
        .as_str()
        .unwrap_or("")
        .contains("not found"));
    assert_eq!(
        mcp.post(
            "/servers",
            &superadmin,
            json!({ "name": "sa-stdio", "transport": "stdio", "command": "echo" })
        )
        .await
        .0,
        403
    );
    assert_eq!(
        mcp.post(
            "/execd/mount",
            &superadmin,
            json!({ "mode": "local", "workspace_root": "/tmp" })
        )
        .await
        .0,
        403
    );
    let sa_stdio_err = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_MCP_CONNECT,
            "test",
            &superadmin,
            json!({ "config": { "name": "sa-bus-stdio", "transport": "stdio", "command": "echo" } }),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        sa_stdio_err,
        RuntimeError::PermissionDenied { .. }
    ));

    let (st, del_ok) = mcp.del("/servers/sa-http", &superadmin).await;
    assert_eq!((st, del_ok["removed"].as_bool()), (200, Some(false)));
    assert_eq!(mcp_hits.load(std::sync::atomic::Ordering::SeqCst), 0);

    mcp_srv.abort();
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cloud_skills_rules_toggle_requires_superadmin_and_desktop_still_works() {
    let dir = std::env::temp_dir().join(format!("agistack-skills-cloud-{}", uuid::Uuid::new_v4()));
    let skill_dir = dir.join(".agents/skills/demo-skill");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: demo-skill\ndescription: Demo skill\n---\n# Demo\nHello.",
    )
    .unwrap();

    let kernel = HostKernel::new("cloud");
    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(SkillsRulesFactory::new(dir.clone())));
    pm.bootstrap_all(&[SKILLS.to_string()]).await;

    let skills = Client::new(&kernel, SKILLS);
    let acme_member = role_principal(&kernel, "acme", "member");
    let acme_owner = role_principal(&kernel, "acme", "owner");
    let superadmin = role_principal(&kernel, "default", "superadmin");

    for caller in [&acme_member, &acme_owner] {
        assert_eq!(
            skills
                .put("/skills/demo-skill", caller, json!({ "enabled": false }))
                .await
                .0,
            403
        );
    }

    let (st, list_before) = skills.get("/skills", &superadmin).await;
    assert_eq!(st, 200);
    let demo = list_before
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "demo-skill")
        .unwrap();
    assert_eq!(demo["enabled"], true);

    let (st, toggled) = skills
        .put(
            "/skills/demo-skill",
            &superadmin,
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!((st, toggled["enabled"].as_bool()), (200, Some(false)));

    // Desktop profile continues allowing local_ipc toggle.
    let desktop_kernel = HostKernel::new("desktop");
    let desktop_pm = PluginManager::new(
        "desktop",
        &dir,
        desktop_kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    desktop_pm.register_native_plugin(Arc::new(SkillsRulesFactory::new(dir.clone())));
    desktop_pm.bootstrap_all(&[SKILLS.to_string()]).await;
    let d_skills = Client::new(&desktop_kernel, SKILLS);
    let (st, toggled_desk) = d_skills
        .put(
            "/skills/demo-skill",
            &PrincipalContext::local_desktop(),
            json!({ "enabled": false }),
        )
        .await;
    assert_eq!((st, toggled_desk["enabled"].as_bool()), (200, Some(false)));

    desktop_kernel.dispose().await;
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn post_sessions_custom_id_race_returns_409_without_poisoning_tenant_cache() {
    let dir = std::env::temp_dir().join(format!("agistack-sess-race-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let kernel = HostKernel::new("cloud");
    let harness = HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
        .with_event_bus(kernel.events().clone())
        .into_arc();

    let pm = PluginManager::new(
        "cloud",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".into(),
    )));
    pm.bootstrap_all(&[LLM.to_string(), AGENT.to_string()])
        .await;

    let agent = Client::new(&kernel, AGENT);
    let tenant_a = role_principal(&kernel, "tenant-a", "member");
    let tenant_b = role_principal(&kernel, "tenant-b", "member");

    let sid = "shared-race-session-1";
    let (res_a, res_b) = tokio::join!(
        agent.post(
            "/sessions",
            &tenant_a,
            json!({ "session_id": sid, "title": "A" })
        ),
        agent.post(
            "/sessions",
            &tenant_b,
            json!({ "session_id": sid, "title": "B" })
        ),
    );
    let mut statuses = [res_a.0, res_b.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 409]);

    let (winner, loser) = if res_a.0 == 200 {
        (&tenant_a, &tenant_b)
    } else {
        (&tenant_b, &tenant_a)
    };
    let get_path = format!("/sessions/{sid}");
    assert_eq!(agent.get(&get_path, winner).await.0, 200);
    assert_eq!(agent.get(&get_path, loser).await.0, 403);

    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}
