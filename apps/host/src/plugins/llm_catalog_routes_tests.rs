use std::collections::BTreeMap;
use std::sync::Arc;

use agistack_llm::ModelsDevRegistry;
use agistack_llm_router_contracts::{
    ConfigureLlmProviderResponse, LlmRouterStatusDto, ModelsDevCanonicalModelDto,
    ModelsDevCatalogResponseDto, ModelsDevCatalogStatusDto, ModelsDevProviderDetailDto,
};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::adapters::{SqliteScopedStorageAdapter, VaultScopedSecretAdapter};
use agistack_llm_router::{LlmRouterFactory, LLM_PLUGIN_ID};
use agistack_llm_router_contracts::BoundModelHandle;
use agistack_storage_sqlite::SqliteStore;

async fn call_plugin_route(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    query: BTreeMap<String, String>,
    body: Option<Value>,
) -> (u16, Value) {
    as_user(
        kernel,
        method,
        path,
        query,
        body,
        PrincipalContext::system(),
    )
    .await
}

async fn as_user(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    query: BTreeMap<String, String>,
    body: Option<Value>,
    principal: PrincipalContext,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(LLM_PLUGIN_ID, method, path)
        .unwrap_or_else(|| panic!("route {method} {path} not registered"));
    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: LLM_PLUGIN_ID.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query,
        headers: BTreeMap::new(),
        body: bytes,
        principal,
        trace_id: "test-trace".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let json_body: Value = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, json_body)
}

#[tokio::test]
async fn configure_reuses_credentials_only_at_their_saved_endpoint() {
    let dir = std::env::temp_dir().join(format!("agistack-llm-keys-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(&dir).unwrap());
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let provider = "openai";
    let first = "https://first.example/Team/v1";
    let other = "https://second.example/v1";
    for restart in [false, true] {
        let kernel = HostKernel::new("desktop");
        kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));
        let pm = PluginManager::new(
            "desktop",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
            Arc::new(ModelsDevRegistry::builtin_only()),
            None,
            "local".into(),
            "echo".into(),
            String::new(),
        )));
        if !restart {
            pm.update_plugin_config(LLM_PLUGIN_ID, json!({"auto_sync_catalog":false}))
                .await
                .unwrap();
        }
        pm.bootstrap_all(&[LLM_PLUGIN_ID.into()]).await;
        let configure = |id: &str, url: &str, key: &str| {
            call_plugin_route(
                &kernel,
                "POST",
                "/configure",
                BTreeMap::new(),
                Some(json!({
                    "provider_id":id,"model":"gpt-4o","base_url":url,"api_key":key,"activate":true
                })),
            )
        };
        if !restart {
            assert_eq!(configure(provider, "", "standard-key").await.0, 200);
            assert_eq!(configure(provider, first, "").await.0, 400);
            assert_eq!(configure(provider, first, "custom-key").await.0, 200);
        }
        let (status, current) =
            call_plugin_route(&kernel, "GET", "/status", BTreeMap::new(), None).await;
        assert_eq!(status, 200);
        assert_eq!(current["base_url"], first);
        for url in [other, "https://first.example/team/v1"] {
            assert_eq!(configure(provider, url, "[REDACTED]").await.0, 400);
        }
        let (status, reused) = configure(provider, first, "").await;
        assert_eq!(status, 200);
        assert_eq!(reused["key_source"], "vault");
        assert_eq!(
            vault
                .get_scoped("default", LLM_PLUGIN_ID, "provider.openai.api_key")
                .unwrap()
                .as_deref(),
            Some("standard-key")
        );
        if restart {
            assert_eq!(
                call_plugin_route(
                    &kernel,
                    "DELETE",
                    "/providers/openai/key",
                    BTreeMap::new(),
                    None
                )
                .await
                .0,
                200
            );
            assert_eq!(configure(provider, first, "").await.0, 400);
            assert_eq!(configure(provider, first, "new-custom").await.0, 200);
            let (_, catalog) =
                call_plugin_route(&kernel, "GET", "/catalog", BTreeMap::new(), None).await;
            let entry = catalog["providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["id"] == provider)
                .unwrap();
            assert_eq!(entry["configured"], true);
            assert_eq!(entry["key_source"], "vault");
            for id in ["openai_compatible", "openai_responses"] {
                assert_eq!(configure(id, first, "endpoint-key").await.0, 200);
                let (_, status) =
                    call_plugin_route(&kernel, "GET", "/status", BTreeMap::new(), None).await;
                assert!(status["configured_providers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p == id));
                let (status, anonymous) = configure(id, other, "").await;
                assert_eq!(status, 200);
                assert_eq!(anonymous["key_source"], "none");
            }
            // A saved gateway key must remain removable even when its endpoint
            // is not active. It does not configure a provider's default URL.
            assert_eq!(configure("local", "", "").await.0, 200);
            let (_, inactive) =
                call_plugin_route(&kernel, "GET", "/status", BTreeMap::new(), None).await;
            let saved = inactive["vault_providers"].as_array().unwrap();
            for id in [provider, "openai_compatible", "openai_responses"] {
                assert!(saved.iter().any(|p| p == id));
            }
            assert!(!inactive.to_string().contains(first));
            assert!(!inactive.to_string().contains("endpoint-key"));
            assert!(!inactive["configured_providers"]
                .as_array()
                .unwrap()
                .contains(&json!("openai_compatible")));
            let mut member = PrincipalContext::system();
            member.auth_method = "jwt".into();
            member.role = "member".into();
            member.permissions.clear();
            let (_, restricted) =
                as_user(&kernel, "GET", "/status", BTreeMap::new(), None, member).await;
            assert_eq!(restricted["can_configure"], false);
            assert!(restricted.get("vault_providers").is_none());
            assert_eq!(
                call_plugin_route(
                    &kernel,
                    "DELETE",
                    "/providers/openai_compatible/key",
                    BTreeMap::new(),
                    None
                )
                .await
                .0,
                200
            );
            let (_, after) =
                call_plugin_route(&kernel, "GET", "/status", BTreeMap::new(), None).await;
            assert!(!after["vault_providers"]
                .as_array()
                .unwrap()
                .contains(&json!("openai_compatible")));
        }
        kernel.dispose().await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn catalog_patch_preserves_active_binding_and_secrets_across_restart() {
    let dir = std::env::temp_dir().join(format!("agistack-catalog-patch-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(&dir).unwrap());
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    for restart in [false, true] {
        let kernel = HostKernel::new("desktop");
        kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));
        let pm = PluginManager::new(
            "desktop",
            &dir,
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        let registry = Arc::new(ModelsDevRegistry::builtin_only());
        pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
            Arc::clone(&registry),
            None,
            "local".into(),
            "echo".into(),
            String::new(),
        )));
        if !restart {
            pm.update_plugin_config(
                LLM_PLUGIN_ID,
                json!({
                    "provider":"local", "model":"echo", "auto_sync_catalog":false
                }),
            )
            .await
            .unwrap();
        }
        pm.bootstrap_all(&[LLM_PLUGIN_ID.into()]).await;
        if !restart {
            let (st, _) = call_plugin_route(&kernel, "POST", "/configure", BTreeMap::new(), Some(json!({
                "provider_id":"openai", "model":"gpt-4o", "api_key":"catalog-test-key", "activate":true
            }))).await;
            assert_eq!(st, 200);
        }
        let (metadata, before) = kernel.active_model_handle::<BoundModelHandle>().unwrap();
        assert_eq!(metadata.provider, "openai");
        let (settings, patch) = pm
            .get_plugin_config_with_patch_revision(LLM_PLUGIN_ID)
            .await
            .unwrap();
        // On restart the binding comes from scoped KV. The profile still has its own defaults.
        assert_eq!(
            settings.config["provider"],
            if restart { "local" } else { "openai" }
        );
        let update = |url: &str| {
            pm.patch_plugin_config(
                LLM_PLUGIN_ID,
                serde_json::Map::from_iter([("catalog_url".into(), json!(url))]),
                settings.revision,
                Some(patch),
            )
        };
        assert!(update("file:///bad").await.is_err());
        assert_eq!(pm.patch_revision().unwrap(), patch);
        let url = if restart {
            "https://second.example"
        } else {
            "https://first.example"
        };
        let result = update(url).await.unwrap();
        assert_eq!(result.config["provider"], settings.config["provider"]);
        assert_eq!(registry.base_url(), url);
        tokio::task::yield_now().await;
        let (_, after) = kernel.active_model_handle::<BoundModelHandle>().unwrap();
        assert!(Arc::ptr_eq(&before, &after));
        assert_eq!(
            vault
                .get_scoped("default", LLM_PLUGIN_ID, "provider.openai.api_key")
                .unwrap()
                .as_deref(),
            Some("catalog-test-key")
        );
        let saved =
            std::fs::read_to_string(dir.join("profiles/desktop/profile.patch.yaml")).unwrap();
        assert!(saved.contains(url));
        assert!(!saved.contains("catalog-test-key"));
        assert!(!saved.contains("openai"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn api_key_only_configure_catalog_refresh_and_vault_isolation() {
    let dir = std::env::temp_dir().join(format!("agistack-llm-plugin-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(&dir).unwrap());
    let registry = Arc::new(
        ModelsDevRegistry::new(
            Some(dir.join("models_dev_catalog.json")),
            Some("https://models.dev".to_string()),
        )
        .with_allow_loopback(true),
    );

    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));
    let pm = PluginManager::new(
        "desktop",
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

    // Disable auto-sync in test environment to keep boot deterministic.
    let _ = pm
        .update_plugin_config(
            LLM_PLUGIN_ID,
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
    pm.bootstrap_all(&[LLM_PLUGIN_ID.to_string()]).await;

    // 1. Browse catalog providers.
    let (st, raw_cat) = call_plugin_route(&kernel, "GET", "/catalog", BTreeMap::new(), None).await;
    assert_eq!(st, 200);
    let cat: ModelsDevCatalogResponseDto = serde_json::from_value(raw_cat).unwrap();
    assert_eq!(cat.active_provider, "local");
    assert!(cat.providers.iter().any(|p| p.id == "openrouter"));
    assert!(cat.providers.iter().any(|p| p.id == "moonshotai"));

    // 2. Inspect provider models & metadata.
    let (st, raw_detail) = call_plugin_route(
        &kernel,
        "GET",
        "/catalog/providers/moonshotai",
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let detail: ModelsDevProviderDetailDto = serde_json::from_value(raw_detail).unwrap();
    assert_eq!(detail.provider.id, "moonshotai");
    assert_eq!(
        detail.provider.logo_url,
        "https://models.dev/logos/moonshotai.svg"
    );
    assert!(!detail.models.is_empty());

    // 3. Search provider-agnostic canonical models.
    let (st, raw_models) = call_plugin_route(
        &kernel,
        "GET",
        "/catalog/models",
        BTreeMap::from([("q".into(), "claude".into())]),
        None,
    )
    .await;
    assert_eq!(st, 200);
    let canonical: Vec<ModelsDevCanonicalModelDto> = serde_json::from_value(raw_models).unwrap();
    assert!(!canonical.is_empty());
    assert!(canonical
        .iter()
        .any(|m| m.providers.iter().any(|p| p.provider_id == "openrouter")));

    // 4. Configure OpenRouter with ONLY `provider_id` + `api_key` (zero manual URL/model!).
    let (st, raw_cfg) = call_plugin_route(
        &kernel,
        "POST",
        "/configure",
        BTreeMap::new(),
        Some(json!({
            "provider_id": "openrouter",
            "api_key": "sk-or-secret-demo-key",
            "activate": true
        })),
    )
    .await;
    assert_eq!(st, 200, "configure failed: {raw_cfg}");
    let cfg_resp: ConfigureLlmProviderResponse = serde_json::from_value(raw_cfg.clone()).unwrap();
    assert!(cfg_resp.ok);
    assert_eq!(cfg_resp.provider_id, "openrouter");
    assert_eq!(cfg_resp.base_url, "https://openrouter.ai/api/v1");
    assert!(!cfg_resp.model_id.is_empty());
    assert!(cfg_resp.key_saved);
    assert_eq!(cfg_resp.key_source, "vault");
    assert!(
        !raw_cfg.to_string().contains("sk-or-secret-demo-key"),
        "response must never echo raw API key"
    );

    // Verify encrypted vault persisted the key in llm-router's isolated plugin namespace.
    assert_eq!(
        vault
            .get_scoped("default", LLM_PLUGIN_ID, "provider.openrouter.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-or-secret-demo-key")
    );
    let (st, raw_status) =
        call_plugin_route(&kernel, "GET", "/status", BTreeMap::new(), None).await;
    assert_eq!(st, 200);
    let status: LlmRouterStatusDto = serde_json::from_value(raw_status).unwrap();
    assert_eq!(status.provider, "openrouter");
    assert_eq!(status.model, cfg_resp.model_id);
    assert!(status.llm_intelligence);
    assert!(status
        .configured_providers
        .contains(&"openrouter".to_string()));

    // 5. Refresh live from a mock models.dev server exposing a brand-new provider.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_catalog = json!({
        "providers": {
            "nova-cloud": {
                "id": "nova-cloud",
                "name": "Nova Cloud",
                "npm": "@ai-sdk/openai-compatible",
                "api": "https://api.nova.example/v1",
                "env": ["NOVA_API_KEY"],
                "doc": "https://docs.nova.example",
                "models": {
                    "nova-coder-1": {
                        "id": "nova-coder-1",
                        "name": "Nova Coder 1",
                        "tool_call": true,
                        "reasoning": true,
                        "last_updated": "2026-12-01",
                        "limit": { "context": 300000, "output": 32768 },
                        "modalities": { "input": ["text"], "output": ["text"] }
                    }
                }
            }
        },
        "models": {}
    })
    .to_string();

    let mock_server = tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                mock_catalog.len(),
                mock_catalog
            );
            let _ = socket.write_all(resp.as_bytes()).await;
        }
    });

    let (st, raw_ref) = call_plugin_route(
        &kernel,
        "POST",
        "/catalog/refresh",
        BTreeMap::new(),
        Some(json!({ "base_url": format!("http://{addr}") })),
    )
    .await;
    assert_eq!(st, 200, "refresh failed: {raw_ref}");
    let ref_status: ModelsDevCatalogStatusDto = serde_json::from_value(raw_ref).unwrap();
    assert_eq!(ref_status.source, "live");
    assert_eq!(ref_status.provider_count, 1);

    // Configure the newly synced models.dev provider with API key only!
    let (st, raw_nova) = call_plugin_route(
        &kernel,
        "POST",
        "/configure",
        BTreeMap::new(),
        Some(json!({
            "provider_id": "nova-cloud",
            "api_key": "nova-key-xyz"
        })),
    )
    .await;
    assert_eq!(st, 200);
    let nova_resp: ConfigureLlmProviderResponse = serde_json::from_value(raw_nova).unwrap();
    assert_eq!(nova_resp.provider_id, "nova-cloud");
    assert_eq!(nova_resp.model_id, "nova-coder-1");
    assert_eq!(nova_resp.base_url, "https://api.nova.example/v1");

    // 6. Delete saved provider key from vault.
    let (st, _) = call_plugin_route(
        &kernel,
        "DELETE",
        "/providers/nova-cloud/key",
        BTreeMap::new(),
        None,
    )
    .await;
    assert_eq!(st, 200);
    assert!(vault
        .get_scoped("default", LLM_PLUGIN_ID, "provider.nova-cloud.api_key")
        .unwrap()
        .is_none());

    mock_server.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn openai_responses_configure_status_and_test_roundtrip_on_desktop() {
    let dir = std::env::temp_dir().join(format!(
        "agistack-llm-responses-routes-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap();

    let registry = Arc::new(ModelsDevRegistry::new(Some(dir.clone()), None));
    let vault = Arc::new(ApplicationCredentialVault::open(&dir).unwrap());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
        registry,
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));
    pm.bootstrap_all(&["agistack.llm-router".to_string()]).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock_srv = tokio::spawn(async move {
        let body = r#"{"data":[{"id":"gpt-4.1"},{"id":"o4-mini"}]}"#;
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let base_url = format!("http://{addr}/v1/responses");
    let (st, raw_test) = call_plugin_route(
        &kernel,
        "POST",
        "/test",
        BTreeMap::new(),
        Some(json!({
            "provider": "openai_responses",
            "model": "gpt-4.1",
            "base_url": base_url,
            "api_key": "sk-resp-local"
        })),
    )
    .await;
    assert_eq!(st, 200);
    assert_eq!(raw_test["ok"], json!(true), "test failed: {raw_test}");
    assert_eq!(raw_test["provider"], "openai_responses");
    assert_eq!(raw_test["connection_verified"], true);

    let (st, raw_cfg) = call_plugin_route(
        &kernel,
        "POST",
        "/configure",
        BTreeMap::new(),
        Some(json!({
            "provider_id": "openai_responses",
            "model": "gpt-4.1",
            "base_url": base_url,
            "api_key": "sk-resp-local",
            "activate": true
        })),
    )
    .await;
    assert_eq!(st, 200, "configure failed: {raw_cfg}");
    assert_eq!(raw_cfg["provider_id"], "openai_responses");
    assert_eq!(raw_cfg["provider_name"], "OpenAI Responses");
    assert_eq!(raw_cfg["model_id"], "gpt-4.1");

    let (st, raw_status) =
        call_plugin_route(&kernel, "GET", "/status", BTreeMap::new(), None).await;
    assert_eq!(st, 200);
    assert_eq!(raw_status["provider"], "openai_responses");
    assert_eq!(raw_status["provider_name"], "OpenAI Responses");
    assert_eq!(raw_status["model"], "gpt-4.1");
    assert_eq!(raw_status["base_url"], base_url);

    mock_srv.abort();
    kernel.dispose().await;
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn model_network_routes_only_use_configured_endpoints() {
    let kernel = HostKernel::new("desktop");
    let registry = Arc::new(ModelsDevRegistry::new(None, None).with_allow_loopback(true));
    let router = agistack_llm_router::LlmRouterPlugin::new(
        registry,
        None,
        "openai_compatible".into(),
        "fixture".into(),
        "http://127.0.0.1:47912/v1".into(),
    );
    kernel
        .mount_plugin(Arc::new(router), None, None)
        .await
        .unwrap();
    let local = PrincipalContext::local_desktop();
    let path = "/network-policy";
    let (status, state) = as_user(&kernel, "GET", path, BTreeMap::new(), None, local.clone()).await;
    assert_eq!(status, 200);
    assert_eq!(state["can_manage"], true);
    assert_eq!(state["revision"], 0);
    let selected = state["endpoints"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["active"] == true)
        .unwrap();
    assert_eq!(selected["host"], "127.0.0.1");
    assert!(!state.to_string().contains("/v1"));
    let id = &selected["id"];
    let check = "/network-policy/check";
    let (status, dns) = as_user(
        &kernel,
        "POST",
        check,
        BTreeMap::new(),
        Some(json!({"endpoint_id":id,"kind":"dns"})),
        local.clone(),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(dns["status"], "local");
    for body in [
        json!({"endpoint_id":id,"kind":"probe","base_url":"https://example.com"}),
        json!({"endpoint_id":id,"kind":"probe","api_key":"arbitrary"}),
        json!({"endpoint_id":id,"kind":"unknown"}),
    ] {
        assert_eq!(
            as_user(
                &kernel,
                "POST",
                check,
                BTreeMap::new(),
                Some(body),
                local.clone()
            )
            .await
            .0,
            400
        );
    }
    for (revision, confirmed, expected) in [(99, true, 409), (0, false, 400), (0, true, 422)] {
        let body =
            json!({"endpoint_id":id,"enabled":true,"confirmed":confirmed,"revision":revision});
        let (status, _) = as_user(
            &kernel,
            "PUT",
            path,
            BTreeMap::new(),
            Some(body),
            local.clone(),
        )
        .await;
        assert_eq!(status, expected);
    }
    let mut member = local;
    member.auth_method = "jwt".into();
    member.role = "member".into();
    member.permissions.clear();
    let (_, restricted) =
        as_user(&kernel, "GET", path, BTreeMap::new(), None, member.clone()).await;
    assert_eq!(restricted["can_manage"], false);
    assert_eq!(restricted["endpoints"], json!([]));
    for (method, target) in [("PUT", path), ("POST", check)] {
        assert_eq!(
            as_user(
                &kernel,
                method,
                target,
                BTreeMap::new(),
                None,
                member.clone()
            )
            .await
            .0,
            403
        );
    }
    kernel.dispose().await;
}

#[path = "llm_network_tests.rs"]
mod network_policy;
