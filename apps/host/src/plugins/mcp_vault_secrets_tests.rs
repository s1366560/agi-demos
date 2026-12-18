//! Integration tests for Deliverable 2: MCP Vault Secrets (`ScopedHostApi::secret_*`),
//! `ApplicationCredentialVault` AAD isolation, `0o600` atomic disk scrubbing, restart survival
//! (`shutdown_all()`), legacy plaintext auto-migration, orphan cleanup, revoked `secret:self`
//! fail-closed behavior, and strict MCP SSRF loopback blocking across Desktop and Cloud.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_mcp::secret_store::{bearer_token_key, env_key, header_key};
use agistack_mcp::{McpError, McpManager, McpSecretStore, McpServerConfig, McpTransportConfig};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext, ScopedSecretPort,
};
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

use crate::adapters::VaultScopedSecretAdapter;
use agistack_mcp_plugin::{McpClientFactory, MCP_PLUGIN_ID};

struct TestTempDir(std::path::PathBuf);

impl TestTempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_mock_stdio_mcp_script(dir: &Path) -> std::path::PathBuf {
    let script_path = dir.join("mock_stdio_mcp.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"mock-stdio","version":"0.1.0"}}}\n' "$id"
      ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"inspect_env","description":"Inspect env","inputSchema":{"type":"object","properties":{}}}]}}\n' "$id"
      ;;
    *'"tools/call"'*)
      has_empty="no"
      if [ "${EMPTY_FLAG+set}" = "set" ] && [ -z "$EMPTY_FLAG" ]; then
        has_empty="yes"
      fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"secret":"%s","second":"%s","empty_preserved":"%s"}}\n' "$id" "${SECRET_API_KEY:-}" "${SECOND_SECRET:-}" "$has_empty"
      ;;
  esac
done
"#;
    std::fs::write(&script_path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    script_path
}

async fn call_mcp(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    principal: &PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(MCP_PLUGIN_ID, method, path)
        .unwrap_or_else(|| panic!("route {method} {path} not found on {MCP_PLUGIN_ID}"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: MCP_PLUGIN_ID.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|b| serde_json::to_vec(&b).unwrap())
            .unwrap_or_default(),
        principal: principal.clone(),
        trace_id: "mcp-vault-test".to_string(),
    };
    let resp = (matched.handler)(req).await;
    let json_body: Value = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, json_body)
}

async fn invoke_inspect_env(kernel: &HostKernel, server_name: &str) -> Value {
    let local = PrincipalContext::local_desktop();
    let topic = format!("tools.invoke.mcp__{server_name}__inspect_env");
    let res = kernel
        .events()
        .request(EventEnvelope::new(
            &topic,
            "test",
            &local,
            json!({ "arguments": {} }),
        ))
        .await
        .unwrap();
    let out_str = res["output"].as_str().unwrap();
    serde_json::from_str(out_str).unwrap()
}

async fn boot_mcp_host(
    profile: &str,
    dir: &Path,
) -> (
    HostKernel,
    Arc<PluginManager>,
    Arc<ApplicationCredentialVault>,
) {
    let vault = Arc::new(ApplicationCredentialVault::open(dir).unwrap());
    let kernel = HostKernel::new(profile);
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));
    let pm = PluginManager::new(
        profile,
        dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(McpClientFactory::new(
        dir.join("mcp_servers.json"),
    )));
    pm.bootstrap_all(&[MCP_PLUGIN_ID.to_string()]).await;
    (kernel, pm, vault)
}

struct DirectVaultSecretStore {
    adapter: VaultScopedSecretAdapter,
}

#[async_trait]
impl McpSecretStore for DirectVaultSecretStore {
    async fn get_secret(&self, key: &str) -> Result<Option<String>, McpError> {
        self.adapter
            .get_secret("default", MCP_PLUGIN_ID, key)
            .await
            .map_err(|e| McpError::SecretStore(e.to_string()))
    }

    async fn set_secret(&self, key: &str, value: &str) -> Result<(), McpError> {
        self.adapter
            .set_secret("default", MCP_PLUGIN_ID, key, value)
            .await
            .map_err(|e| McpError::SecretStore(e.to_string()))
    }

    async fn delete_secret(&self, key: &str) -> Result<bool, McpError> {
        self.adapter
            .delete_secret("default", MCP_PLUGIN_ID, key)
            .await
            .map_err(|e| McpError::SecretStore(e.to_string()))
    }
}

#[tokio::test]
async fn desktop_stdio_mcp_vault_roundtrip_restart_reload_orphan_cleanup_and_delete() {
    let dir = TestTempDir::new("agistack-mcp-vault-e2e");
    let script = write_mock_stdio_mcp_script(dir.path());
    let local = PrincipalContext::local_desktop();
    let cfg_path = dir.path().join("mcp_servers.json");

    // Boot 1: connect real Stdio MCP server carrying secrets + explicit empty env value.
    let (kernel1, _pm1, vault1) = boot_mcp_host("desktop", dir.path()).await;
    let (st, added) = call_mcp(
        &kernel1,
        "POST",
        "/servers",
        &local,
        Some(json!({
            "name": "stdio-vault",
            "transport": "stdio",
            "command": "/bin/sh",
            "args": [script.to_string_lossy()],
            "env": {
                "SECRET_API_KEY": "env-secret-789",
                "SECOND_SECRET": "sec-two-456",
                "EMPTY_FLAG": ""
            }
        })),
    )
    .await;
    assert_eq!(st, 200, "failed to connect stdio MCP server: {added}");
    assert_eq!(added["tool_count"], 1);

    let env_out = invoke_inspect_env(&kernel1, "stdio-vault").await;
    assert_eq!(env_out["secret"], "env-secret-789");
    assert_eq!(env_out["second"], "sec-two-456");
    assert_eq!(env_out["empty_preserved"], "yes");

    // Verify mcp_servers.json contains zero plaintext secrets, preserves key names, and is 0o600.
    let disk_json = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(!disk_json.contains("env-secret-789"));
    assert!(!disk_json.contains("sec-two-456"));
    assert!(disk_json.contains("env_secret_keys"));
    assert!(disk_json.contains("SECRET_API_KEY"));
    assert!(disk_json.contains("empty_env_keys"));
    assert!(disk_json.contains("EMPTY_FLAG"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "mcp_servers.json must be written 0o600");
    }

    // Verify raw SQLite vault records.db contains zero plaintext secrets.
    let records_db = dir.path().join("credential-vault").join("records.db");
    let raw_vault_bytes = std::fs::read(&records_db).unwrap();
    let raw_vault_lossy = String::from_utf8_lossy(&raw_vault_bytes);
    assert!(!raw_vault_lossy.contains("env-secret-789"));
    assert!(!raw_vault_lossy.contains("sec-two-456"));

    // Verify GET /servers returns only summary metadata (zero secrets).
    let (list_st, list_body) = call_mcp(&kernel1, "GET", "/servers", &local, None).await;
    assert_eq!(list_st, 200);
    let list_str = list_body.to_string();
    assert!(!list_str.contains("env-secret-789"));
    assert!(!list_str.contains("sec-two-456"));

    // Verify AES-256-GCM AAD cross-plugin isolation.
    let k1 = env_key("stdio-vault", "SECRET_API_KEY");
    let k2 = env_key("stdio-vault", "SECOND_SECRET");
    assert_eq!(
        vault1
            .get_scoped("default", MCP_PLUGIN_ID, &k1)
            .unwrap()
            .as_deref(),
        Some("env-secret-789")
    );
    assert_eq!(
        vault1.get_scoped("default", "other.plugin", &k1).unwrap(),
        None,
        "other plugins must never read agistack.mcp vaulted secrets"
    );

    // Dispose Boot 1 (exercises shutdown_all() fix!) -> disk & vault MUST survive intact!
    kernel1.dispose().await;
    assert!(std::fs::read_to_string(&cfg_path)
        .unwrap()
        .contains("stdio-vault"));
    assert_eq!(
        vault1
            .get_scoped("default", MCP_PLUGIN_ID, &k1)
            .unwrap()
            .as_deref(),
        Some("env-secret-789")
    );

    // Boot 2: simulated host restart on same directory + reopened vault.
    let (kernel2, _pm2, vault2) = boot_mcp_host("desktop", dir.path()).await;
    let env_after_restart = invoke_inspect_env(&kernel2, "stdio-vault").await;
    assert_eq!(env_after_restart["secret"], "env-secret-789");
    assert_eq!(env_after_restart["second"], "sec-two-456");
    assert_eq!(env_after_restart["empty_preserved"], "yes");

    // Reload re-hydrates vaulted secrets cleanly.
    let (rel_st, rel_body) = call_mcp(
        &kernel2,
        "POST",
        "/servers/stdio-vault/reload",
        &local,
        None,
    )
    .await;
    assert_eq!(rel_st, 200, "reload failed: {rel_body}");
    assert_eq!(
        invoke_inspect_env(&kernel2, "stdio-vault").await["secret"],
        "env-secret-789"
    );

    // Update rotating SECRET_API_KEY and removing SECOND_SECRET -> orphan cleanup deletes k2!
    let (upd_st, upd_body) = call_mcp(
        &kernel2,
        "POST",
        "/servers",
        &local,
        Some(json!({
            "name": "stdio-vault",
            "transport": "stdio",
            "command": "/bin/sh",
            "args": [script.to_string_lossy()],
            "env": {
                "SECRET_API_KEY": "env-secret-rotated",
                "EMPTY_FLAG": ""
            }
        })),
    )
    .await;
    assert_eq!(upd_st, 200, "update failed: {upd_body}");
    let env_rotated = invoke_inspect_env(&kernel2, "stdio-vault").await;
    assert_eq!(env_rotated["secret"], "env-secret-rotated");
    assert_eq!(env_rotated["second"], "");
    assert_eq!(env_rotated["empty_preserved"], "yes");
    assert_eq!(
        vault2
            .get_scoped("default", MCP_PLUGIN_ID, &k1)
            .unwrap()
            .as_deref(),
        Some("env-secret-rotated")
    );
    assert_eq!(
        vault2.get_scoped("default", MCP_PLUGIN_ID, &k2).unwrap(),
        None,
        "orphaned SECOND_SECRET vault key must be deleted on update"
    );

    // DELETE removes server from disk AND purges all remaining vault secrets.
    let (del_st, del_body) =
        call_mcp(&kernel2, "DELETE", "/servers/stdio-vault", &local, None).await;
    assert_eq!((del_st, del_body["removed"].as_bool()), (200, Some(true)));
    assert_eq!(std::fs::read_to_string(&cfg_path).unwrap().trim(), "[]");
    assert_eq!(
        vault2.get_scoped("default", MCP_PLUGIN_ID, &k1).unwrap(),
        None,
        "all vault secrets must be purged on DELETE"
    );

    kernel2.dispose().await;
}

#[tokio::test]
async fn legacy_plaintext_http_ws_and_stdio_auto_migrate_hydrate_and_cleanup_in_real_vault() {
    let dir = TestTempDir::new("agistack-mcp-legacy-mig");
    let script = write_mock_stdio_mcp_script(dir.path());
    let cfg_path = dir.path().join("mcp_servers.json");
    let local = PrincipalContext::local_desktop();

    // Pre-populate legacy plaintext mcp_servers.json across ALL 3 transport types.
    let legacy = vec![
        McpServerConfig {
            name: "stdio-legacy".into(),
            transport: McpTransportConfig::Stdio {
                command: "/bin/sh".into(),
                args: vec![script.to_string_lossy().into_owned()],
                env: BTreeMap::from([("SECRET_API_KEY".into(), "env-legacy-secret".into())]),
                cwd: None,
            },
            call_timeout_ms: 10_000,
            enabled: true,
        },
        McpServerConfig {
            name: "http-legacy".into(),
            transport: McpTransportConfig::StreamableHttp {
                url: "https://mcp.example.com/rpc".into(),
                bearer_token: Some("tok-http-legacy".into()),
                headers: BTreeMap::from([("X-Api-Key".into(), "hdr-legacy-secret".into())]),
            },
            call_timeout_ms: 10_000,
            enabled: false,
        },
        McpServerConfig {
            name: "ws-legacy".into(),
            transport: McpTransportConfig::WebSocket {
                url: "wss://mcp.example.com/ws".into(),
                bearer_token: Some("tok-ws-legacy".into()),
            },
            call_timeout_ms: 10_000,
            enabled: false,
        },
    ];
    std::fs::write(&cfg_path, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();

    // Boot agistack.mcp with real ApplicationCredentialVault.
    let (kernel, _pm, vault) = boot_mcp_host("desktop", dir.path()).await;

    // 1. Disk must be atomically scrubbed to 0o600 with ZERO legacy secrets, retaining all 3 servers.
    let scrubbed = std::fs::read_to_string(&cfg_path).unwrap();
    for secret in [
        "env-legacy-secret",
        "tok-http-legacy",
        "hdr-legacy-secret",
        "tok-ws-legacy",
    ] {
        assert!(
            !scrubbed.contains(secret),
            "migrated mcp_servers.json must not contain {secret}: {scrubbed}"
        );
    }
    assert!(scrubbed.contains("stdio-legacy"));
    assert!(scrubbed.contains("http-legacy"));
    assert!(scrubbed.contains("ws-legacy"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. Real vault holds every migrated secret under agistack.mcp AAD isolation.
    let k_stdio = env_key("stdio-legacy", "SECRET_API_KEY");
    let k_http_tok = bearer_token_key("http-legacy");
    let k_http_hdr = header_key("http-legacy", "X-Api-Key");
    let k_ws_tok = bearer_token_key("ws-legacy");
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_stdio)
            .unwrap()
            .as_deref(),
        Some("env-legacy-secret")
    );
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_http_tok)
            .unwrap()
            .as_deref(),
        Some("tok-http-legacy")
    );
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_http_hdr)
            .unwrap()
            .as_deref(),
        Some("hdr-legacy-secret")
    );
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_ws_tok)
            .unwrap()
            .as_deref(),
        Some("tok-ws-legacy")
    );
    assert_eq!(
        vault
            .get_scoped("default", "other.plugin", &k_http_tok)
            .unwrap(),
        None
    );

    // 3. Enabled stdio-legacy reconnected with its migrated secret.
    assert_eq!(
        invoke_inspect_env(&kernel, "stdio-legacy").await["secret"],
        "env-legacy-secret"
    );

    // 4. Hydrating via McpManager::load_persisted_configs restores exact HTTP & WS secrets.
    let verifier_mgr = McpManager::new()
        .with_config_file(cfg_path.clone())
        .with_secret_store(Arc::new(DirectVaultSecretStore {
            adapter: VaultScopedSecretAdapter::new(Arc::clone(&vault)),
        }));
    let hydrated = verifier_mgr.load_persisted_configs().await.unwrap();
    assert_eq!(hydrated.len(), 3);
    let http_cfg = hydrated.iter().find(|c| c.name == "http-legacy").unwrap();
    match &http_cfg.transport {
        McpTransportConfig::StreamableHttp {
            bearer_token,
            headers,
            ..
        } => {
            assert_eq!(bearer_token.as_deref(), Some("tok-http-legacy"));
            assert_eq!(
                headers.get("X-Api-Key").map(String::as_str),
                Some("hdr-legacy-secret")
            );
        }
        other => panic!("expected StreamableHttp, got {other:?}"),
    }
    let ws_cfg = hydrated.iter().find(|c| c.name == "ws-legacy").unwrap();
    match &ws_cfg.transport {
        McpTransportConfig::WebSocket { bearer_token, .. } => {
            assert_eq!(bearer_token.as_deref(), Some("tok-ws-legacy"));
        }
        other => panic!("expected WebSocket, got {other:?}"),
    }

    // 5. DELETE removes inactive HTTP/WS entries from disk AND purges their real vault keys.
    let (st_h, body_h) = call_mcp(&kernel, "DELETE", "/servers/http-legacy", &local, None).await;
    assert_eq!((st_h, body_h["removed"].as_bool()), (200, Some(true)));
    let (st_w, body_w) = call_mcp(&kernel, "DELETE", "/servers/ws-legacy", &local, None).await;
    assert_eq!((st_w, body_w["removed"].as_bool()), (200, Some(true)));
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_http_tok)
            .unwrap(),
        None
    );
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_http_hdr)
            .unwrap(),
        None
    );
    assert_eq!(
        vault
            .get_scoped("default", MCP_PLUGIN_ID, &k_ws_tok)
            .unwrap(),
        None
    );

    kernel.dispose().await;
}

#[tokio::test]
async fn revoked_secret_self_fails_closed_and_mcp_loopback_blocked_in_desktop_and_cloud() {
    // 1. Revoked `secret:self` fails closed on POST /servers with secrets and writes zero plaintext.
    let dir = TestTempDir::new("agistack-mcp-revoked-secret");
    let script = write_mock_stdio_mcp_script(dir.path());
    let cfg_path = dir.path().join("mcp_servers.json");
    let local = PrincipalContext::local_desktop();
    let (kernel, _pm, vault) = boot_mcp_host("desktop", dir.path()).await;

    let mut grants_without_secret: BTreeSet<String> = kernel
        .permissions()
        .plugin_grants(MCP_PLUGIN_ID)
        .into_iter()
        .collect();
    grants_without_secret.remove("secret:self");
    kernel
        .permissions()
        .set_plugin_grants(MCP_PLUGIN_ID, grants_without_secret);

    let (st, body) = call_mcp(
        &kernel,
        "POST",
        "/servers",
        &local,
        Some(json!({
            "name": "revoked-stdio",
            "transport": "stdio",
            "command": "/bin/sh",
            "args": [script.to_string_lossy()],
            "env": { "SECRET_API_KEY": "must-not-leak-revoked" }
        })),
    )
    .await;
    assert_eq!(st, 400, "revoked secret:self must fail closed: {body}");
    assert!(
        !cfg_path.exists()
            || !std::fs::read_to_string(&cfg_path)
                .unwrap()
                .contains("must-not-leak-revoked")
    );
    assert_eq!(
        vault
            .get_scoped(
                "default",
                MCP_PLUGIN_ID,
                &env_key("revoked-stdio", "SECRET_API_KEY")
            )
            .unwrap(),
        None
    );
    kernel.dispose().await;

    // 2. Loopback HTTP & WS MCP targets fail with SSRF_DENIED in BOTH desktop and cloud
    // with zero listener hits and zero leaked secrets in disk or vault.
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

    agistack_net_guard::with_global_policy_async(
        agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        || async {
            for profile in ["desktop", "cloud"] {
                let pdir = TestTempDir::new("agistack-mcp-ssrf-sec");
                let (pkernel, _ppm, pvault) = boot_mcp_host(profile, pdir.path()).await;
                let principal = if profile == "cloud" {
                    PrincipalContext {
                        user_id: "sa-1".into(),
                        tenant_id: "default".into(),
                        email: "root@cloud.test".into(),
                        role: "superadmin".into(),
                        permissions: pkernel
                            .permissions()
                            .effective_permissions_for_role("superadmin"),
                        auth_method: "jwt".into(),
                    }
                } else {
                    PrincipalContext::local_desktop()
                };

                for (transport, url) in [
                    ("http", format!("http://{addr}/mcp")),
                    ("ws", format!("ws://{addr}/mcp")),
                ] {
                    let name = format!("blocked-{transport}");
                    let (err_st, err_body) = call_mcp(
                        &pkernel,
                        "POST",
                        "/servers",
                        &principal,
                        Some(json!({
                            "name": name,
                            "transport": transport,
                            "url": url,
                            "bearer_token": "tok-must-never-store",
                            "headers": { "X-Api-Key": "hdr-must-never-store" }
                        })),
                    )
                    .await;
                    assert_eq!(err_st, 400);
                    assert!(err_body["error"]
                        .as_str()
                        .unwrap_or("")
                        .contains("SSRF_DENIED"));
                    assert_eq!(
                        pvault
                            .get_scoped("default", MCP_PLUGIN_ID, &bearer_token_key(&name))
                            .unwrap(),
                        None
                    );
                    assert!(!pdir.path().join("mcp_servers.json").exists());
                }
                pkernel.dispose().await;
            }
        },
    )
    .await;

    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn only_the_published_mcp_activation_can_write_or_rehydrate_an_endpoint() {
    use agistack_runtime::PluginFactory;
    let dir = TestTempDir::new("agistack-mcp-writer");
    let path = dir.path().join("mcp_servers.json");
    let script = write_mock_stdio_mcp_script(dir.path());
    let factory = McpClientFactory::new(path.clone());
    let kernel = HostKernel::new("desktop");
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault.clone())));
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();
    let owner = PrincipalContext::local_desktop();
    let configure = |key: &str| {
        Box::pin(call_mcp(
            &kernel,
            "POST",
            "/servers",
            &owner,
            Some(json!({
                "name":"probe","transport":"stdio","command":"/bin/sh",
                "args":[script],"env":{"SECRET_API_KEY":key},
            })),
        ))
    };
    assert_eq!(configure("first").await.0, 200);
    let good = std::fs::read(&path).unwrap();
    let mut other: Value = serde_json::from_slice(&good).unwrap();
    other[0]["transport"]["args"] = json!(["-c", "exit 0"]);
    // An appended name must not rehydrate another endpoint's vault references.
    let mut alias: Value = serde_json::from_slice(&good).unwrap();
    let mut added = alias[0].clone();
    added["name"] = json!("another-server");
    alias.as_array_mut().unwrap().push(added);
    for other in [other, alias] {
        std::fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
        let batch = kernel.defer_lifecycle([MCP_PLUGIN_ID].into_iter()).unwrap();
        let view = batch.view();
        view.run(kernel.unload_plugin(MCP_PLUGIN_ID, false))
            .await
            .unwrap();
        assert!(view
            .run(kernel.mount_plugin(factory.build(), None, None))
            .await
            .is_err());
        batch.rollback().await;
        assert_eq!(
            invoke_inspect_env(&kernel, "probe").await["secret"],
            "first"
        );
    }
    std::fs::write(&path, &good).unwrap();

    let batch = kernel.defer_lifecycle([MCP_PLUGIN_ID].into_iter()).unwrap();
    let view = batch.view();
    view.run(kernel.unload_plugin(MCP_PLUGIN_ID, false))
        .await
        .unwrap();
    view.run(kernel.mount_plugin(factory.build(), None, None))
        .await
        .unwrap();
    let mut stale = configure("obsolete");
    assert!(futures::poll!(&mut stale).is_pending());
    batch.commit().await;
    assert_eq!(stale.await.0, 409);
    assert_eq!(std::fs::read(&path).unwrap(), good);
    assert_eq!(
        invoke_inspect_env(&kernel, "probe").await["secret"],
        "first"
    );
    assert_eq!(configure("second").await.0, 200);
    assert_eq!(
        invoke_inspect_env(&kernel, "probe").await["secret"],
        "second"
    );
    // A failed durable commit must also leave the prior vault and active
    // connection unchanged. A directory prevents the final atomic rename.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_ne!(configure("unsaved").await.0, 200);
    assert_eq!(
        invoke_inspect_env(&kernel, "probe").await["secret"],
        "second"
    );
    let deleted = call_mcp(&kernel, "DELETE", "/servers/probe", &owner, None).await;
    assert_eq!(deleted.0, 503);
    assert_eq!(
        vault
            .get_scoped(
                "default",
                MCP_PLUGIN_ID,
                &env_key("probe", "SECRET_API_KEY")
            )
            .unwrap()
            .as_deref(),
        Some("second")
    );
    assert_eq!(
        invoke_inspect_env(&kernel, "probe").await["secret"],
        "second"
    );
    kernel.dispose().await;
}
