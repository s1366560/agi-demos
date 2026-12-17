//! Integration tests verifying profile-scoped `agistack-net-guard` SSRF enforcement across
//! `agistack.llm-router` (Desktop/Headless vs Cloud for BOTH `openai_compatible` and `anthropic`)
//! and `agistack.mcp` (strictly `allow_loopback: false` across ALL profiles).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_llm::ModelsDevRegistry;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::adapters::VaultScopedSecretAdapter;
use agistack_llm_router::{LlmRouterFactory, LLM_PLUGIN_ID};
use agistack_mcp_plugin::{McpClientFactory, MCP_PLUGIN_ID};

pub(super) async fn call_plugin(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    principal: &PrincipalContext,
    body: Value,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {method} {path} not found on {plugin_id}"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: plugin_id.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: serde_json::to_vec(&body).unwrap(),
        principal: principal.clone(),
        trace_id: "ssrf-test".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let json_body: Value = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, json_body)
}

async fn spawn_mock_models_server(
    model_ids: &[&str],
) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let data: Vec<Value> = model_ids.iter().map(|id| json!({ "id": id })).collect();
    let body = json!({ "object": "list", "data": data }).to_string();
    let handle = tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });
    (format!("http://{addr}"), hits, handle)
}

pub(super) struct TestTempDir(std::path::PathBuf);

impl TestTempDir {
    pub(super) fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(super) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(super) async fn boot_llm_router(
    profile: &str,
) -> (TestTempDir, HostKernel, Arc<PluginManager>) {
    let dir = TestTempDir::new("agistack-ssrf-llm");
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    let registry = Arc::new(ModelsDevRegistry::builtin_only());
    let kernel = HostKernel::new(profile);
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));
    let pm = PluginManager::new(
        profile,
        dir.path(),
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
    pm.bootstrap_all(&[LLM_PLUGIN_ID.to_string()]).await;
    (dir, kernel, pm)
}

pub(super) fn cloud_superadmin(kernel: &HostKernel) -> PrincipalContext {
    PrincipalContext {
        user_id: "sa-1".into(),
        tenant_id: "default".into(),
        email: "root@cloud.test".into(),
        role: "superadmin".into(),
        permissions: kernel
            .permissions()
            .effective_permissions_for_role("superadmin"),
        auth_method: "jwt".into(),
    }
}

#[tokio::test]
async fn cloud_llm_blocks_loopback_and_private_ssrf_for_openai_compatible_and_anthropic() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            cloud_llm_blocks_loopback_and_private_ssrf_inner().await;
        },
    )
    .await;
}

async fn cloud_llm_blocks_loopback_and_private_ssrf_inner() {
    let (_dir, kernel, _pm) = boot_llm_router("cloud").await;
    let (mock_base, hits, srv) = spawn_mock_models_server(&["local-model"]).await;
    let superadmin = cloud_superadmin(&kernel);

    let targets = [
        format!("{mock_base}/v1"),
        "http://localhost:11434/v1".to_string(),
        "http://[::1]:11434/v1".to_string(),
        "http://169.254.169.254/v1".to_string(),
        "http://10.0.0.1/v1".to_string(),
        "http://100.64.0.1/v1".to_string(),
        "http://[::ffff:169.254.169.254]/v1".to_string(),
    ];

    for (provider, model) in [
        ("openai_compatible", "local-model"),
        ("openai_responses", "gpt-4.1"),
        ("anthropic", "claude-sonnet-4-5"),
        ("ollama", "llama3.2"),
    ] {
        for base_url in &targets {
            let (st, body) = call_plugin(
                &kernel,
                LLM_PLUGIN_ID,
                "POST",
                "/test",
                &superadmin,
                json!({
                    "provider": provider,
                    "model": model,
                    "base_url": base_url,
                    "api_key": "sk-test-key"
                }),
            )
            .await;
            assert_eq!(st, 200);
            assert_eq!(
                body["ok"],
                json!(false),
                "cloud /test must return ok=false for {provider} @ {base_url}, got {body}"
            );
            assert!(
                body["message"]
                    .as_str()
                    .unwrap_or("")
                    .contains("SSRF_DENIED"),
                "cloud /test must report SSRF_DENIED for {provider} @ {base_url}, got {body}"
            );

            let (cfg_st, cfg_body) = call_plugin(
                &kernel,
                LLM_PLUGIN_ID,
                "POST",
                "/configure",
                &superadmin,
                json!({
                    "provider_id": provider,
                    "model": model,
                    "base_url": base_url,
                    "api_key": "sk-test-key"
                }),
            )
            .await;
            assert_eq!(
                cfg_st, 400,
                "cloud /configure must reject {provider} @ {base_url} with 400, got {cfg_body}"
            );
            assert!(
                cfg_body["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("SSRF_DENIED"),
                "cloud /configure error must contain SSRF_DENIED, got {cfg_body}"
            );
        }
    }

    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "cloud profile must never dial loopback LLM listener"
    );
    srv.abort();
    kernel.dispose().await;
}

#[tokio::test]
async fn desktop_and_headless_llm_allow_loopback_for_openai_and_anthropic_but_still_block_metadata()
{
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            desktop_and_headless_llm_allow_loopback_inner().await;
        },
    )
    .await;
}

async fn desktop_and_headless_llm_allow_loopback_inner() {
    for profile in ["desktop", "headless"] {
        let (_dir, kernel, _pm) = boot_llm_router(profile).await;
        let (mock_base, hits, srv) =
            spawn_mock_models_server(&["local-qwen", "claude-local"]).await;
        let local = PrincipalContext::local_desktop();

        // 1. Both openai_compatible, openai_responses, and anthropic succeed against 127.0.0.1 in desktop & headless.
        for (provider, base_url, model) in [
            ("openai_compatible", format!("{mock_base}/v1"), "local-qwen"),
            ("openai_responses", format!("{mock_base}/v1"), "gpt-4.1"),
            ("anthropic", mock_base.clone(), "claude-local"),
            ("ollama", format!("{mock_base}/v1"), "local-qwen"),
        ] {
            let (st, body) = call_plugin(
                &kernel,
                LLM_PLUGIN_ID,
                "POST",
                "/test",
                &local,
                json!({
                    "provider": provider,
                    "model": model,
                    "base_url": base_url,
                    "api_key": "sk-local"
                }),
            )
            .await;
            assert_eq!(st, 200);
            assert_eq!(
                body["ok"],
                json!(true),
                "{profile} /test must allow loopback for {provider}, got {body}"
            );

            let (cfg_st, cfg_body) = call_plugin(
                &kernel,
                LLM_PLUGIN_ID,
                "POST",
                "/configure",
                &local,
                json!({
                    "provider_id": provider,
                    "model": model,
                    "base_url": base_url,
                    "api_key": "sk-local"
                }),
            )
            .await;
            assert_eq!(
                cfg_st, 200,
                "{profile} /configure must allow loopback for {provider}, got {cfg_body}"
            );
        }
        assert_eq!(hits.load(Ordering::SeqCst), 4);

        // 2. Non-loopback private/metadata IPs MUST remain blocked with SSRF_DENIED.
        for provider in ["openai_compatible", "openai_responses", "anthropic"] {
            for blocked in [
                "http://169.254.169.254/v1",
                "http://10.0.0.1/v1",
                "http://100.64.0.1/v1",
                "http://0.0.0.0/v1",
                "http://[::ffff:169.254.169.254]/v1",
                "http://metadata.google.internal/v1",
            ] {
                let (st, body) = call_plugin(
                    &kernel,
                    LLM_PLUGIN_ID,
                    "POST",
                    "/test",
                    &local,
                    json!({
                        "provider": provider,
                        "model": "m",
                        "base_url": blocked,
                        "api_key": "sk-local"
                    }),
                )
                .await;
                assert_eq!(st, 200);
                assert_eq!(
                    body["ok"],
                    json!(false),
                    "{profile} {provider} must block {blocked}"
                );
                assert!(
                    body["message"]
                        .as_str()
                        .unwrap_or("")
                        .contains("SSRF_DENIED"),
                    "{profile} {provider} must report SSRF_DENIED for {blocked}, got {body}"
                );

                let (cfg_st, cfg_body) = call_plugin(
                    &kernel,
                    LLM_PLUGIN_ID,
                    "POST",
                    "/configure",
                    &local,
                    json!({
                        "provider_id": provider,
                        "model": "m",
                        "base_url": blocked,
                        "api_key": "sk-local"
                    }),
                )
                .await;
                assert_eq!(cfg_st, 400);
                assert!(cfg_body["error"]
                    .as_str()
                    .unwrap_or("")
                    .contains("SSRF_DENIED"));
            }
        }

        srv.abort();
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn mcp_blocks_loopback_http_and_ws_in_both_desktop_and_cloud_profiles() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            mcp_blocks_loopback_inner().await;
        },
    )
    .await;
}

async fn mcp_blocks_loopback_inner() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    let srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = listener.accept().await {
            hits_bg.fetch_add(1, Ordering::SeqCst);
            let _ = s.shutdown().await;
        }
    });

    for profile in ["desktop", "cloud"] {
        let dir = TestTempDir::new("agistack-ssrf-mcp");
        let kernel = HostKernel::new(profile);
        let principal = if profile == "cloud" {
            cloud_superadmin(&kernel)
        } else {
            PrincipalContext::local_desktop()
        };
        let pm = PluginManager::new(
            profile,
            dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(McpClientFactory::new(
            dir.path().join("mcp_servers.json"),
        )));
        pm.bootstrap_all(&[MCP_PLUGIN_ID.to_string()]).await;

        for (transport, url) in [
            ("http", format!("http://{addr}/mcp")),
            ("ws", format!("ws://{addr}/mcp")),
        ] {
            let (st, body) = call_plugin(
                &kernel,
                MCP_PLUGIN_ID,
                "POST",
                "/servers",
                &principal,
                json!({
                    "name": format!("loopback-{transport}"),
                    "transport": transport,
                    "url": url,
                }),
            )
            .await;
            assert_eq!(
                st, 400,
                "MCP {transport} loopback must be blocked with 400 in {profile} profile: {body}"
            );
            assert!(
                body["error"].as_str().unwrap_or("").contains("SSRF_DENIED"),
                "MCP {transport} error must contain SSRF_DENIED in {profile} profile: {body}"
            );
        }

        kernel.dispose().await;
    }

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "MCP must never dial loopback in desktop or cloud profiles"
    );
    srv.abort();
}
