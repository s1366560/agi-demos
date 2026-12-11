use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_api::contracts_llm::{
    ConfigureLlmProviderResponse, LlmRouterStatusDto, ModelsDevCanonicalModelDto,
    ModelsDevCatalogResponseDto, ModelsDevCatalogStatusDto, ModelsDevProviderDetailDto,
};
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_llm::ModelsDevRegistry;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::mock_model::LocalEchoModel;
use crate::plugins::llm_and_tools::{LlmRouterFactory, SharedModelSlot, LLM_PLUGIN_ID};

async fn call_plugin_route(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    query: BTreeMap<String, String>,
    body: Option<Value>,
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
        principal: PrincipalContext::system(),
        trace_id: "test-trace".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let json_body: Value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    (resp.status, json_body)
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

    let slot = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            "local".to_string(),
            "echo".to_string(),
            Arc::new(LocalEchoModel)
                as Arc<dyn agistack_core::agent::loop_driver::SurfaceModelPort>,
            false,
        ))),
    };

    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
        slot.clone(),
        Arc::clone(&registry),
        Some(Arc::clone(&vault)),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));

    // Disable auto-sync in test environment to keep boot deterministic.
    let _ = pm.update_plugin_config(
        LLM_PLUGIN_ID,
        json!({
            "provider": "local",
            "base_url": "",
            "model": "echo",
            "api_key": "",
            "catalog_url": "https://models.dev",
            "auto_sync_catalog": false
        }),
    );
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

    // Verify encrypted vault persisted the key and status reflects live active model.
    assert_eq!(
        vault.get("provider:openrouter:api_key").unwrap().as_deref(),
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
    assert!(vault.get("provider:nova-cloud:api_key").unwrap().is_none());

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
    let slot = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            "local".into(),
            "echo".into(),
            Arc::new(LocalEchoModel) as Arc<dyn SurfaceModelPort>,
            false,
        ))),
    };

    let kernel = HostKernel::new("desktop");
    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
        slot,
        registry,
        Some(vault),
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
