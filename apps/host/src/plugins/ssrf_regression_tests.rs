//! Iteration 2 regression tests for:
//! - `--profile headless` custom loopback `LLM_BASE_URL` preservation (`anthropic` and `ollama`)
//! - `ModelsDevRegistry::base_url` & `logo_url` non-poisoning on SSRF-blocked refresh/settings
//! - Strict HTTP 404/405 detection in `POST /test` (rejecting 302 redirects with spoofed bodies)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_core::agent::session::{ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader};
use agistack_llm::ModelsDevRegistry;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PrincipalContext};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::adapters::VaultScopedSecretAdapter;
use crate::plugins::migrate_legacy_provider_keys_to_plugin_secrets;
use crate::plugins::ssrf_guard_tests::{
    boot_llm_router, call_plugin, cloud_superadmin, TestTempDir,
};
use agistack_llm_router::{LlmRouterFactory, LLM_PLUGIN_ID};
use agistack_llm_router_contracts::BoundModelHandle;

#[tokio::test]
async fn headless_bootstrap_preserves_custom_loopback_base_url_for_anthropic_and_ollama() {
    // 1. Spawn local mock Anthropic /v1/messages SSE server.
    let ant_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ant_addr = ant_listener.local_addr().unwrap();
    let ant_hits = Arc::new(AtomicUsize::new(0));
    let ant_hits_bg = Arc::clone(&ant_hits);
    let ant_srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = ant_listener.accept().await {
            ant_hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]);
            assert!(
                raw.starts_with("POST /v1/messages "),
                "expected POST /v1/messages, got: {raw}"
            );
            assert!(
                raw.to_ascii_lowercase().contains("x-api-key: sk-ant-hl"),
                "expected x-api-key header, got: {raw}"
            );
            let sse = concat!(
                "event: message_start\n",
                "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"usage\":{\"input_tokens\":4}}}\n\n",
                "event: content_block_start\n",
                "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\n",
                "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"MOCK_ANTHROPIC_HEADLESS_OK\"}}\n\n",
                "event: message_delta\n",
                "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
                "event: message_stop\n",
                "data: {\"type\":\"message_stop\"}\n\n",
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    // 2. Spawn local mock Ollama /v1/chat/completions SSE server on custom loopback port.
    let ol_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ol_addr = ol_listener.local_addr().unwrap();
    let ol_hits = Arc::new(AtomicUsize::new(0));
    let ol_hits_bg = Arc::clone(&ol_hits);
    let ol_srv = tokio::spawn(async move {
        while let Ok((mut sock, _)) = ol_listener.accept().await {
            ol_hits_bg.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]);
            assert!(
                raw.starts_with("POST /v1/chat/completions "),
                "expected POST /v1/chat/completions, got: {raw}"
            );
            let sse = concat!(
                "data: {\"id\":\"cmpl_1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"MOCK_OLLAMA_HEADLESS_OK\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"cmpl_1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
                "data: [DONE]\n\n",
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let messages = [DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        content: vec![ContentBlock::Text {
            text: "hello".into(),
        }],
        tool_calls: Vec::new(),
        call_id: None,
        is_error: false,
    }];
    let local = PrincipalContext::local_desktop();

    // 3a. Anthropic headless bootstrap with custom loopback default_base_url.
    {
        let dir = TestTempDir::new("agistack-hl-ant");
        let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
        vault
            .put("provider:anthropic:api_key", "unbound-key")
            .unwrap();
        migrate_legacy_provider_keys_to_plugin_secrets(Some(&vault));
        let registry = Arc::new(ModelsDevRegistry::builtin_only());
        let base_url = format!("http://{ant_addr}");
        // The legacy provider key is for the public endpoint. Only this
        // credential is bound to the configured loopback gateway.
        vault
            .put_scoped(
                "default",
                LLM_PLUGIN_ID,
                "provider.anthropic.api_key.endpoint",
                &json!([base_url, "sk-ant-hl"]).to_string(),
            )
            .unwrap();
        let kernel = HostKernel::new("headless");
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));
        let pm = PluginManager::new(
            "headless",
            dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
            registry,
            None,
            "anthropic".into(),
            "claude-sonnet-4-5".into(),
            base_url.clone(),
        )));
        pm.bootstrap_all(&[LLM_PLUGIN_ID.to_string()]).await;

        let (st, status_json) =
            call_plugin(&kernel, LLM_PLUGIN_ID, "GET", "/status", &local, json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(status_json["provider"], "anthropic");
        assert_eq!(status_json["base_url"], base_url);

        let active_port = Arc::clone(
            &kernel
                .active_model_handle::<BoundModelHandle>()
                .unwrap()
                .1
                 .0,
        );
        let header = EpochHeader {
            provider: "anthropic".into(),
            model: "claude-sonnet-4-5".into(),
            reasoning_effort: None,
            max_tokens: Some(64),
            tool_names: Vec::new(),
        };
        let out = active_port
            .generate_step(&header, &messages)
            .await
            .expect("headless anthropic must hit local mock, not api.anthropic.com");
        assert!(
            matches!(
                out.content.first(),
                Some(ContentBlock::Text { text }) if text == "MOCK_ANTHROPIC_HEADLESS_OK"
            ),
            "unexpected anthropic output: {:?}",
            out.content
        );
        assert_eq!(ant_hits.load(Ordering::SeqCst), 1);
        kernel.dispose().await;
    }

    // 3b. Ollama headless bootstrap on custom loopback port (even when activate() builds from defaults).
    {
        let dir = TestTempDir::new("agistack-hl-ollama");
        let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
        let registry = Arc::new(ModelsDevRegistry::builtin_only());
        let base_url = format!("http://{ol_addr}/v1");
        let kernel = HostKernel::new("headless");
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));
        let pm = PluginManager::new(
            "headless",
            dir.path(),
            kernel.clone(),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
            registry,
            None,
            "ollama".into(),
            "llama3.2".into(),
            base_url.clone(),
        )));
        pm.bootstrap_all(&[LLM_PLUGIN_ID.to_string()]).await;

        let (st, status_json) =
            call_plugin(&kernel, LLM_PLUGIN_ID, "GET", "/status", &local, json!({})).await;
        assert_eq!(st, 200);
        assert_eq!(status_json["provider"], "ollama");
        assert_eq!(status_json["base_url"], base_url);

        let active_port = Arc::clone(
            &kernel
                .active_model_handle::<BoundModelHandle>()
                .unwrap()
                .1
                 .0,
        );
        let header = EpochHeader {
            provider: "ollama".into(),
            model: "llama3.2".into(),
            reasoning_effort: None,
            max_tokens: Some(64),
            tool_names: Vec::new(),
        };
        let out = active_port
            .generate_step(&header, &messages)
            .await
            .expect("headless ollama must hit custom loopback port, not :11434");
        assert!(
            matches!(
                out.content.first(),
                Some(ContentBlock::Text { text }) if text == "MOCK_OLLAMA_HEADLESS_OK"
            ),
            "unexpected ollama output: {:?}",
            out.content
        );
        assert_eq!(ol_hits.load(Ordering::SeqCst), 1);
        kernel.dispose().await;
    }

    ant_srv.abort();
    ol_srv.abort();
}

#[tokio::test]
async fn catalog_refresh_and_settings_update_never_poison_base_url_or_logo_urls_on_ssrf() {
    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            catalog_refresh_and_settings_update_ssrf_inner().await;
        },
    )
    .await;
}

async fn catalog_refresh_and_settings_update_ssrf_inner() {
    let trap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let trap_addr = trap_listener.local_addr().unwrap();
    let trap_hits = Arc::new(AtomicUsize::new(0));
    let trap_hits_bg = Arc::clone(&trap_hits);
    let trap_srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = trap_listener.accept().await {
            trap_hits_bg.fetch_add(1, Ordering::SeqCst);
            let _ = s.shutdown().await;
        }
    });

    for profile in ["cloud", "desktop"] {
        let (_dir, kernel, pm) = boot_llm_router(profile).await;
        let caller = if profile == "cloud" {
            cloud_superadmin(&kernel)
        } else {
            PrincipalContext::local_desktop()
        };

        for bad_url in [
            format!("http://{trap_addr}"),
            "file:///etc/passwd".to_string(),
        ] {
            let (st, body) = call_plugin(
                &kernel,
                LLM_PLUGIN_ID,
                "POST",
                "/catalog/refresh",
                &caller,
                json!({ "base_url": bad_url }),
            )
            .await;
            assert_eq!(st, 502, "{profile} refresh must fail SSRF: {body}");
            assert!(
                body["error"].as_str().unwrap_or("").contains("SSRF_DENIED"),
                "{profile} refresh must report SSRF_DENIED: {body}"
            );
            assert_eq!(
                body["status"]["base_url"], "https://models.dev",
                "{profile} error status.base_url must remain https://models.dev"
            );

            // Also attempt poisoning via plugin config update (`catalog_url`).
            let _ = pm
                .update_plugin_config(
                    LLM_PLUGIN_ID,
                    json!({
                        "provider": "local",
                        "base_url": "",
                        "model": "echo",
                        "api_key": "",
                        "catalog_url": bad_url,
                        "auto_sync_catalog": false
                    }),
                )
                .await;

            let (cat_st, cat_body) = call_plugin(
                &kernel,
                LLM_PLUGIN_ID,
                "GET",
                "/catalog",
                &caller,
                json!({}),
            )
            .await;
            assert_eq!(cat_st, 200);
            assert_eq!(
                cat_body["status"]["base_url"], "https://models.dev",
                "{profile} GET /catalog status.base_url must never be poisoned by {bad_url}"
            );
            let providers = cat_body["providers"].as_array().unwrap();
            assert!(!providers.is_empty());
            for prov in providers {
                let logo = prov["logo_url"].as_str().unwrap_or("");
                assert!(
                    logo.starts_with("https://models.dev/logos/"),
                    "{profile} logo_url must remain under https://models.dev/logos/, got {logo}"
                );
            }
        }
        kernel.dispose().await;
    }

    assert_eq!(trap_hits.load(Ordering::SeqCst), 0);
    trap_srv.abort();
}

#[tokio::test]
async fn llm_test_does_not_misclassify_302_redirect_with_not_found_body_as_ok() {
    let policy = agistack_net_guard::GlobalNetworkPolicyConfig {
        mode: agistack_net_guard::NetworkPolicyMode::Custom,
        allow_loopback: true,
        allow_redirects: false,
        ..agistack_net_guard::GlobalNetworkPolicyConfig::strict()
    };
    agistack_net_guard::with_global_policy_async(policy, || async {
        let (_dir, kernel, _pm) = boot_llm_router("desktop").await;
        let local = PrincipalContext::local_desktop();

        let trap_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let trap_addr = trap_listener.local_addr().unwrap();
        let trap_hits = Arc::new(AtomicUsize::new(0));
        let trap_hits_bg = Arc::clone(&trap_hits);
        let trap_srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = trap_listener.accept().await {
                trap_hits_bg.fetch_add(1, Ordering::SeqCst);
                let _ = s.shutdown().await;
            }
        });

        // 302 redirect whose body attempts to spoof 404 / "not found" / "HTTP 404".
        let redir_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let redir_hits = Arc::new(AtomicUsize::new(0));
        let redir_hits_bg = Arc::clone(&redir_hits);
        let redir_srv = tokio::spawn(async move {
            while let Ok((mut sock, _)) = redir_listener.accept().await {
                redir_hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body =
                    "Resource not found; moved temporarily 404 HTTP 404 PROVIDER_FAILURE: HTTP 404";
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{trap_addr}/v1/models\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        // Genuine 404 /v1/models server (should still be accepted using catalog metadata).
        let not_found_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let not_found_addr = not_found_listener.local_addr().unwrap();
        let nf_srv = tokio::spawn(async move {
            while let Ok((mut sock, _)) = not_found_listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let body = "not found";
                let resp = format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
        });

        let (st, redir_body) = call_plugin(
            &kernel,
            LLM_PLUGIN_ID,
            "POST",
            "/test",
            &local,
            json!({
                "provider": "anthropic",
                "model": "claude-sonnet-4-5",
                "base_url": format!("http://{redir_addr}"),
                "api_key": "sk-redir-test"
            }),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            redir_body["ok"],
            json!(false),
            "302 redirect with 'not found'/'404' body must return ok=false, got {redir_body}"
        );
        assert!(
            redir_body["message"]
                .as_str()
                .unwrap_or("")
                .contains("HTTP 302"),
            "expected HTTP 302 error detail, got {redir_body}"
        );
        assert_eq!(redir_hits.load(Ordering::SeqCst), 1);
        assert_eq!(trap_hits.load(Ordering::SeqCst), 0);

        let (nf_st, nf_body) = call_plugin(
            &kernel,
            LLM_PLUGIN_ID,
            "POST",
            "/test",
            &local,
            json!({
                "provider": "anthropic",
                "model": "claude-sonnet-4-5",
                "base_url": format!("http://{not_found_addr}"),
                "api_key": "sk-nf-test"
            }),
        )
        .await;
        assert_eq!(nf_st, 200);
        assert_eq!(nf_body["connection_verified"], false);
        assert_eq!(
            nf_body["ok"],
            json!(true),
            "genuine HTTP 404 on /v1/models should still succeed with catalog metadata, got {nf_body}"
        );

        redir_srv.abort();
        nf_srv.abort();
        trap_srv.abort();
        kernel.dispose().await;
    })
    .await;
}
