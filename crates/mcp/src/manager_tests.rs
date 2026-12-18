//! Unit tests for `McpManager` vault secret lifecycle, legacy migration, and live HTTP/WS transports.

use std::time::Duration;

use agistack_net_guard::tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request, Response,
};
use agistack_net_guard::tokio_tungstenite::tungstenite::Message;
use agistack_net_guard::NetGuardPolicy;
use futures::{SinkExt, StreamExt};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use super::*;
use crate::protocol::MCP_PROTOCOL_VERSION;
use crate::secret_store::{bearer_token_key, header_key, InMemoryMcpSecretStore};

fn test_temp_path(label: &str) -> (PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "agistack-mcp-mgr-{label}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_file = dir.join("mcp_servers.json");
    (dir, cfg_file)
}

#[tokio::test]
async fn fail_closed_when_secret_store_missing_on_connect_and_legacy_migration() {
    let (dir, cfg_file) = test_temp_path("fail-closed");

    // 1. Connecting a server with secrets without an attached secret store fails closed.
    let mgr = McpManager::new().with_config_file(cfg_file.clone());
    let err = mgr
        .connect_server(McpServerConfig {
            name: "http-secret".into(),
            transport: McpTransportConfig::StreamableHttp {
                url: "https://mcp.example.com/rpc".into(),
                bearer_token: Some("tok-never-write".into()),
                headers: BTreeMap::new(),
            },
            call_timeout_ms: 5_000,
            enabled: true,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, McpError::SecretStore(_)));
    assert!(!cfg_file.exists());

    // 2. Loading a legacy plaintext config without a secret store fails closed without erasing disk.
    let legacy = vec![McpServerConfig {
        name: "legacy-http".into(),
        transport: McpTransportConfig::StreamableHttp {
            url: "https://mcp.example.com/rpc".into(),
            bearer_token: Some("legacy-tok-99".into()),
            headers: BTreeMap::from([("X-Key".into(), "legacy-hdr-88".into())]),
        },
        call_timeout_ms: 5_000,
        enabled: true,
    }];
    std::fs::write(&cfg_file, serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    let loaded = mgr.load_persisted_configs().await.unwrap();
    assert!(
        loaded.is_empty(),
        "must skip entry whose legacy migration failed"
    );
    let raw_after = std::fs::read_to_string(&cfg_file).unwrap();
    assert!(
        raw_after.contains("legacy-tok-99"),
        "disk file must be preserved untouched if migration fails"
    );

    // 2b. Attempting to persist another server while unmigrated legacy entries exist fails closed
    //     and leaves legacy-http intact on disk.
    let blocked_err = mgr
        .connect_server(McpServerConfig {
            name: "clean-http".into(),
            transport: McpTransportConfig::StreamableHttp {
                url: "https://mcp.example.com/clean".into(),
                bearer_token: None,
                headers: BTreeMap::new(),
            },
            call_timeout_ms: 5_000,
            enabled: true,
        })
        .await
        .unwrap_err();
    assert!(matches!(blocked_err, McpError::SecretStore(_)));
    assert!(std::fs::read_to_string(&cfg_file)
        .unwrap()
        .contains("legacy-tok-99"));

    // 3. Attaching a secret store migrates legacy plaintext cleanly and rewrites with 0o600.
    let store = Arc::new(InMemoryMcpSecretStore::new());
    mgr.set_secret_store(Arc::clone(&store) as Arc<dyn McpSecretStore>);
    let migrated = mgr.load_persisted_configs().await.unwrap();
    assert_eq!(migrated.len(), 1);
    let scrubbed_disk = std::fs::read_to_string(&cfg_file).unwrap();
    assert!(!scrubbed_disk.contains("legacy-tok-99"));
    assert!(!scrubbed_disk.contains("legacy-hdr-88"));
    assert!(scrubbed_disk.contains("bearer_token_secret_key"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    assert_eq!(
        store
            .snapshot()
            .get(&bearer_token_key("legacy-http"))
            .map(String::as_str),
        Some("legacy-tok-99")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn live_http_and_ws_vault_lifecycle_reload_orphan_cleanup_shutdown_and_disconnect() {
    let (dir, cfg_file) = test_temp_path("live-http-ws");
    let store = Arc::new(InMemoryMcpSecretStore::new());
    let test_policy = NetGuardPolicy::strict()
        .with_allow_loopback(true)
        .with_timeout(Duration::from_secs(5));

    // Spawn local mock Streamable HTTP MCP server recording headers.
    let http_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http_addr = http_listener.local_addr().unwrap();
    let http_reqs = Arc::new(Mutex::new(Vec::<String>::new()));
    let http_reqs_bg = Arc::clone(&http_reqs);
    let http_srv = tokio::spawn(async move {
        while let Ok((mut s, _)) = http_listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = s.read(&mut buf).await.unwrap_or(0);
            let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
            http_reqs_bg.lock().await.push(raw.clone());
            let body_part = raw.split("\r\n\r\n").nth(1).unwrap_or("{}");
            let req: Value = serde_json::from_str(body_part).unwrap_or(Value::Null);
            let id = req.get("id").cloned().unwrap_or(json!(1));
            let method = req.get("method").and_then(Value::as_str).unwrap_or("");
            let result = match method {
                "initialize" => json!({ "protocolVersion": MCP_PROTOCOL_VERSION }),
                "tools/list" => json!({
                    "tools": [{
                        "name": "http_echo",
                        "description": "HTTP echo",
                        "inputSchema": { "type": "object", "properties": {} }
                    }]
                }),
                _ => json!({ "ok": true }),
            };
            let body = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes()).await;
        }
    });

    // Spawn local mock WebSocket MCP server recording Authorization header.
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = ws_listener.local_addr().unwrap();
    let ws_auths = Arc::new(Mutex::new(Vec::<String>::new()));
    let ws_auths_bg = Arc::clone(&ws_auths);
    let ws_srv = tokio::spawn(async move {
        while let Ok((stream, _)) = ws_listener.accept().await {
            let auths = Arc::clone(&ws_auths_bg);
            tokio::spawn(async move {
                let Ok(mut ws) = agistack_net_guard::tokio_tungstenite::accept_hdr_async(
                    stream,
                    move |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                        if let Some(v) = req
                            .headers()
                            .get("authorization")
                            .and_then(|h| h.to_str().ok())
                        {
                            if let Ok(mut g) = auths.try_lock() {
                                g.push(v.to_string());
                            }
                        }
                        Ok(resp)
                    },
                )
                .await
                else {
                    return;
                };
                while let Some(Ok(Message::Text(txt))) = ws.next().await {
                    let req: Value = serde_json::from_str(&txt).unwrap_or(Value::Null);
                    let id = req.get("id").cloned().unwrap_or(json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "initialize" => json!({ "protocolVersion": MCP_PROTOCOL_VERSION }),
                        "tools/list" => json!({
                            "tools": [{
                                "name": "ws_echo",
                                "description": "WS echo",
                                "inputSchema": { "type": "object", "properties": {} }
                            }]
                        }),
                        _ => json!({ "ok": true }),
                    };
                    let _ = ws
                        .send(Message::Text(
                            json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string(),
                        ))
                        .await;
                }
            });
        }
    });

    let mgr = McpManager::new()
        .with_config_file(cfg_file.clone())
        .with_secret_store(Arc::clone(&store) as Arc<dyn McpSecretStore>)
        .with_test_net_guard_policy(test_policy.clone());

    // Sidecars are owned by one plugin activation. A failed duplicate
    // mount cannot steal an active server or release its connection.
    let sidecar = McpServerConfig {
        name: "transient".into(),
        transport: McpTransportConfig::StreamableHttp {
            url: format!("http://{http_addr}/mcp"),
            bearer_token: None,
            headers: BTreeMap::new(),
        },
        call_timeout_ms: 5_000,
        enabled: true,
    };
    mgr.connect_sidecar("test:one", sidecar.clone())
        .await
        .unwrap();
    assert_eq!(mgr.sidecar_status("test:one", "transient").await, Some(1));
    assert_eq!(mgr.sidecar_status("test:two", "transient").await, None);
    assert!(mgr
        .connect_sidecar("test:two", sidecar.clone())
        .await
        .is_err());
    assert!(mgr.connect_server(sidecar.clone()).await.is_err());
    assert!(!mgr.disconnect_sidecar("test:two", "transient").await);
    check_replacement_leases(&mgr, sidecar).await;
    assert!(!cfg_file.exists());

    // 1. Connect StreamableHttp with bearer_token + X-Api-Key, and WebSocket with bearer_token.
    mgr.connect_server(McpServerConfig {
        name: "srv-http".into(),
        transport: McpTransportConfig::StreamableHttp {
            url: format!("http://{http_addr}/mcp"),
            bearer_token: Some("http-tok-v1".into()),
            headers: BTreeMap::from([("X-Api-Key".into(), "hdr-key-v1".into())]),
        },
        call_timeout_ms: 5_000,
        enabled: true,
    })
    .await
    .unwrap();

    mgr.connect_server(McpServerConfig {
        name: "srv-ws".into(),
        transport: McpTransportConfig::WebSocket {
            url: format!("ws://{ws_addr}/mcp"),
            bearer_token: Some("ws-tok-v1".into()),
        },
        call_timeout_ms: 5_000,
        enabled: true,
    })
    .await
    .unwrap();

    // Disk must have zero plaintext secrets and 0o600 permissions.
    let disk_raw = std::fs::read_to_string(&cfg_file).unwrap();
    assert!(!disk_raw.contains("transient"));
    assert!(mgr.disconnect_sidecar("test:two", "transient").await);
    assert_eq!(mgr.sidecar_status("test:two", "transient").await, None);
    for secret in ["http-tok-v1", "hdr-key-v1", "ws-tok-v1"] {
        assert!(!disk_raw.contains(secret));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // The wildcard event handler stays mounted across a reload. Its old
    // discovery receipt must stop working, even for the same endpoint.
    let (tool, _, snapshot) = mgr
        .catalog_entries(false)
        .await
        .unwrap()
        .into_iter()
        .find(|(tool, _, _)| tool.name == "mcp__srv-http__http_echo")
        .unwrap();
    assert_eq!(mgr.reload_server("srv-http").await.unwrap().len(), 1);
    assert!(matches!(
        mgr.call_discovered(&tool.name, Some(&snapshot), None, json!({}))
            .await,
        Err(CoreError::ToolObservation(_))
    ));
    assert_eq!(mgr.reload_server("srv-ws").await.unwrap().len(), 1);

    // Update srv-http removing X-Api-Key and rotating bearer_token -> orphan cleanup deletes X-Api-Key.
    mgr.connect_server(McpServerConfig {
        name: "srv-http".into(),
        transport: McpTransportConfig::StreamableHttp {
            url: format!("http://{http_addr}/mcp"),
            bearer_token: Some("http-tok-v2".into()),
            headers: BTreeMap::new(),
        },
        call_timeout_ms: 5_000,
        enabled: true,
    })
    .await
    .unwrap();
    let snap = store.snapshot();
    assert_eq!(
        snap.get(&bearer_token_key("srv-http")).map(String::as_str),
        Some("http-tok-v2")
    );
    assert!(
        !snap.contains_key(&header_key("srv-http", "X-Api-Key")),
        "orphaned X-Api-Key secret must be deleted on server update"
    );
    let http_seen = http_reqs.lock().await;
    assert!(http_seen.iter().any(|r| r
        .to_ascii_lowercase()
        .contains("authorization: bearer http-tok-v1")
        && r.to_ascii_lowercase().contains("x-api-key: hdr-key-v1")));
    assert!(http_seen.iter().any(|r| r
        .to_ascii_lowercase()
        .contains("authorization: bearer http-tok-v2")));
    drop(http_seen);
    assert!(ws_auths
        .lock()
        .await
        .iter()
        .any(|a| a == "Bearer ws-tok-v1"));

    // shutdown_all() drops live connections WITHOUT wiping mcp_servers.json or vault secrets!
    mgr.shutdown_all().await;
    assert!(mgr.server_configs().await.is_empty());
    assert!(std::fs::read_to_string(&cfg_file)
        .unwrap()
        .contains("srv-http"));
    assert!(store.snapshot().contains_key(&bearer_token_key("srv-http")));
    assert!(store.snapshot().contains_key(&bearer_token_key("srv-ws")));

    // Simulated restart loads persisted configs and reconnects both servers cleanly.
    let mgr2 = McpManager::new()
        .with_config_file(cfg_file.clone())
        .with_secret_store(Arc::clone(&store) as Arc<dyn McpSecretStore>)
        .with_test_net_guard_policy(test_policy);
    let loaded = mgr2.load_persisted_configs().await.unwrap();
    assert_eq!(loaded.len(), 2);
    for cfg in loaded {
        mgr2.connect_persisted_server(cfg).await.unwrap();
    }
    assert_eq!(mgr2.server_configs().await.len(), 2);

    // disconnect_server deletes vault secrets & removes from disk.
    assert!(mgr2.disconnect_server("srv-http").await);
    assert!(mgr2.disconnect_server("srv-ws").await);
    assert!(
        store.snapshot().is_empty(),
        "all vaulted secrets must be cleaned up on disconnect"
    );
    assert_eq!(std::fs::read_to_string(&cfg_file).unwrap().trim(), "[]");

    http_srv.abort();
    ws_srv.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

async fn check_replacement_leases(mgr: &McpManager, sidecar: McpServerConfig) {
    let name = &sidecar.name;
    let registration = mgr.servers.read().await[name].registration;
    let mut changed = sidecar.clone();
    let McpTransportConfig::StreamableHttp { headers, .. } = &mut changed.transport else {
        unreachable!()
    };
    headers.insert("X-Api-Key".to_owned(), "different".to_owned());
    for (owner, config) in [
        ("other:two", sidecar.clone()),
        ("test:one", sidecar.clone()),
        ("test:two", changed),
    ] {
        assert!(mgr
            .connect_replacement_sidecar(owner, config)
            .await
            .is_err());
    }
    assert_eq!(mgr.sidecar_status("test:one", name).await, Some(1));
    assert_eq!(mgr.sidecar_status("test:two", name).await, None);

    // First abort the candidate, then commit a second attempt. Cleanup of
    // either activation must leave the other and its catalog entry intact.
    for (candidate, released, survivor) in [
        ("test:aborted", "test:aborted", "test:one"),
        ("test:two", "test:one", "test:two"),
    ] {
        let tools = mgr
            .connect_replacement_sidecar(candidate, sidecar.clone())
            .await
            .unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(mgr.sidecar_status(candidate, name).await, Some(1));
        assert!(mgr
            .connect_replacement_sidecar("test:three", sidecar.clone())
            .await
            .is_err());
        assert!(mgr.disconnect_sidecar(released, name).await);
        assert!(!mgr.disconnect_sidecar(released, name).await);
        assert_eq!(mgr.sidecar_status(released, name).await, None);
        assert_eq!(mgr.sidecar_status(survivor, name).await, Some(1));
        assert_eq!(mgr.servers.read().await[name].registration, registration);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn failed_sidecar_probe_preserves_the_running_process_and_old_tool_binding() {
    // The server answers discovery once, ignores the next probe, then
    // reports a different schema. Existing tool calls remain available.
    let script = r#"
    probes=0
    while IFS= read -r line; do
        id=${line#*\"id\":}
        id=${id%%,*}
        case "$line" in
            *'"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
            *'"tools/list"'*)
                probes=$((probes + 1))
                case "$probes" in
                    1) result='{"tools":[{"name":"pid","inputSchema":{"type":"object"}}]}' ;;
                    2) continue ;;
                    *) result='{"tools":[{"name":"pid","inputSchema":{"type":"string"}}]}' ;;
                esac ;;
            *'"tools/call"'*) result=$$ ;;
            *) continue ;;
        esac
        printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
    done
    "#;
    let mgr = McpManager::new();
    let config = McpServerConfig {
        name: "probe".into(),
        transport: McpTransportConfig::Stdio {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: None,
            env: BTreeMap::new(),
        },
        call_timeout_ms: 500,
        enabled: true,
    };
    mgr.connect_sidecar("test:old", config.clone())
        .await
        .unwrap();
    let (tool, binding) = mgr.bound_definitions().await.unwrap().pop().unwrap();
    let pid = mgr
        .call_bound(&tool.name, &binding, json!({}))
        .await
        .unwrap();
    assert!(pid.is_u64());
    let mut changed = config.clone();
    let McpTransportConfig::Stdio { command, .. } = &mut changed.transport else {
        unreachable!()
    };
    *command = "/nonexistent/missing-sidecar".to_owned();
    assert!(matches!(
        mgr.connect_replacement_sidecar("test:new", changed).await,
        Err(McpError::Rpc { .. })
    ));
    assert!(matches!(
        mgr.connect_replacement_sidecar("test:new", config.clone())
            .await,
        Err(McpError::TimedOut(_))
    ));
    assert!(mgr
        .connect_replacement_sidecar("test:new", config)
        .await
        .is_err());
    assert!(!mgr.disconnect_sidecar("test:new", "probe").await);
    assert_eq!(mgr.sidecar_status("test:old", "probe").await, Some(1));
    assert_eq!(
        mgr.call_bound(&tool.name, &binding, json!({}))
            .await
            .unwrap(),
        pid
    );
    assert!(mgr.disconnect_sidecar("test:old", "probe").await);
}

#[test]
fn mcp_annotations_derive_risk_fail_closed_and_parse_media_blocks() {
    use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
    use agistack_core::agent::types::MediaAttachment;
    use serde_json::json;

    use crate::protocol::{derive_mcp_risk, parse_mcp_call_result, McpToolAnnotations};

    // 1. Risk truth table.
    assert_eq!(derive_mcp_risk(None), ToolRiskMetadata::fail_closed());
    assert_eq!(
        derive_mcp_risk(Some(&McpToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: Some(false),
            ..Default::default()
        })),
        ToolRiskMetadata::read_only()
    );
    assert_eq!(
        derive_mcp_risk(Some(&McpToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: None,
            ..Default::default()
        })),
        ToolRiskMetadata::read_only()
    );
    // Contradictory readOnlyHint + destructiveHint fails closed.
    assert_eq!(
        derive_mcp_risk(Some(&McpToolAnnotations {
            read_only_hint: Some(true),
            destructive_hint: Some(true),
            ..Default::default()
        })),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(
        derive_mcp_risk(Some(&McpToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(false),
            ..Default::default()
        })),
        ToolRiskMetadata::workspace_write()
    );
    assert_eq!(
        derive_mcp_risk(Some(&McpToolAnnotations {
            read_only_hint: Some(false),
            destructive_hint: Some(true),
            ..Default::default()
        })),
        ToolRiskMetadata::elevated()
    );

    // 2. Deserialization of McpToolInfo with annotations + unknown future fields.
    let info: McpToolInfo = serde_json::from_value(json!({
        "name": "probe_read",
        "description": "read probe",
        "inputSchema": { "type": "object" },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "futureExtraField": 42
        }
    }))
    .unwrap();
    assert_eq!(info.risk_metadata(), ToolRiskMetadata::read_only());

    // 3. Image block produces MediaAttachment without bloating output_json.
    let img_res = parse_mcp_call_result(&json!({
        "content": [
            { "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" }
        ],
        "isError": false
    }))
    .unwrap();
    assert_eq!(img_res.media.len(), 1);
    assert_eq!(
        img_res.media[0],
        MediaAttachment {
            artifact_path: "data:image/png;base64,iVBORw0KGgo=".into(),
            mime_type: "image/png".into(),
        }
    );
    assert!(!img_res.output_json.contains("iVBORw0KGgo="));
    assert!(img_res.output_json.contains("\"media_count\":1"));

    // 4. Resource file:// URI strips file:// prefix (CUA round-trip), blob base64 -> data: URI, text resource stays text.
    let res_mixed = parse_mcp_call_result(&json!({
        "content": [
            { "type": "resource", "resource": { "uri": "file:///tmp/shot.png", "mimeType": "image/png" } },
            { "type": "resource", "resource": { "uri": "mcp://img/1", "mimeType": "image/webp", "blob": "UklGRg==" } },
            { "type": "resource", "resource": { "uri": "mcp://doc/1", "mimeType": "text/plain", "text": "notes" } }
        ]
    }))
    .unwrap();
    assert_eq!(res_mixed.output_json, "notes");
    assert_eq!(
        res_mixed.media,
        vec![
            MediaAttachment {
                artifact_path: "/tmp/shot.png".into(),
                mime_type: "image/png".into(),
            },
            MediaAttachment {
                artifact_path: "data:image/webp;base64,UklGRg==".into(),
                mime_type: "image/webp".into(),
            },
        ]
    );

    // 5. isError: true surfaces as CoreError::Tool.
    let err = parse_mcp_call_result(&json!({
        "content": [{ "type": "text", "text": "cua_target_forbidden" }],
        "isError": true
    }))
    .unwrap_err();
    assert!(err.to_string().contains("cua_target_forbidden"));
}

#[test]
fn mcp_inline_media_enforces_size_cap_and_rejects_non_image_resource_blobs() {
    use crate::protocol::{parse_mcp_call_result, MAX_MCP_INLINE_MEDIA_BASE64_BYTES};
    use agistack_core::agent::types::MediaAttachment;

    // 1. Oversized image block is dropped without leaking raw base64 into output_json.
    let huge_img = "A".repeat(MAX_MCP_INLINE_MEDIA_BASE64_BYTES + 1);
    let res_huge_img = parse_mcp_call_result(&json!({
        "content": [
            { "type": "image", "data": huge_img, "mimeType": "image/png" }
        ]
    }))
    .unwrap();
    assert!(res_huge_img.media.is_empty());
    assert!(res_huge_img
        .output_json
        .contains("\"dropped_oversized_media\":1"));
    assert!(!res_huge_img.output_json.contains("AAAA"));

    // 2. Oversized image resource.blob is dropped without leaking raw base64.
    let huge_blob = "B".repeat(MAX_MCP_INLINE_MEDIA_BASE64_BYTES + 1);
    let res_huge_blob = parse_mcp_call_result(&json!({
        "content": [
            { "type": "resource", "resource": { "uri": "mcp://img/big", "mimeType": "image/png", "blob": huge_blob } }
        ]
    }))
    .unwrap();
    assert!(res_huge_blob.media.is_empty());
    assert!(res_huge_blob
        .output_json
        .contains("\"dropped_oversized_media\":1"));
    assert!(!res_huge_blob.output_json.contains("BBBB"));

    // 3. resource.blob with omitted mimeType is NOT attached and does not leak raw blob.
    let res_omitted = parse_mcp_call_result(&json!({
        "content": [
            { "type": "resource", "resource": { "uri": "mcp://bin/1", "blob": "U0VDUkVUX0JM T0I=" } }
        ]
    }))
    .unwrap();
    assert!(res_omitted.media.is_empty());
    assert!(!res_omitted.output_json.contains("U0VDUkVUX0JM"));

    // 4. resource.blob with non-image mimeType (application/pdf) is NOT attached and does not leak.
    let res_pdf = parse_mcp_call_result(&json!({
        "content": [
            { "type": "resource", "resource": { "uri": "mcp://doc/1", "mimeType": "application/pdf", "blob": "JVBERi0xLjQ=" } }
        ]
    }))
    .unwrap();
    assert!(res_pdf.media.is_empty());
    assert!(!res_pdf.output_json.contains("JVBERi0xLjQ="));

    // 5. Valid image/jpeg resource.blob within cap attaches cleanly.
    let res_ok = parse_mcp_call_result(&json!({
        "content": [
            { "type": "resource", "resource": { "uri": "mcp://img/ok", "mimeType": "image/jpeg", "blob": "/9j/4AAQ" } }
        ]
    }))
    .unwrap();
    assert_eq!(
        res_ok.media,
        vec![MediaAttachment {
            artifact_path: "data:image/jpeg;base64,/9j/4AAQ".into(),
            mime_type: "image/jpeg".into(),
        }]
    );
    assert!(!res_ok.output_json.contains("/9j/4AAQ"));
}

#[test]
fn binding_changes_with_endpoint_or_schema() {
    let mut cfg = McpServerConfig {
        name: "test".into(),
        enabled: true,
        call_timeout_ms: 500,
        transport: McpTransportConfig::WebSocket {
            url: "wss://server.invalid".into(),
            bearer_token: None,
        },
    };
    let mut info = McpToolInfo {
        name: "search".into(),
        description: None,
        input_schema: json!({"type":"object"}),
        annotations: None,
    };
    let initial = binding(&endpoint_digest(&cfg).unwrap(), &info).unwrap();
    cfg.transport = McpTransportConfig::WebSocket {
        url: "wss://elsewhere.invalid".into(),
        bearer_token: None,
    };
    let changed = binding(&endpoint_digest(&cfg).unwrap(), &info).unwrap();
    assert_ne!(initial, changed);
    info.input_schema["required"] = json!(["query"]);
    assert_ne!(
        changed,
        binding(&endpoint_digest(&cfg).unwrap(), &info).unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn independent_sidecars_cannot_replay_each_others_discovery_or_cancellation() {
    let script = r#"
    last=0
    while IFS= read -r line; do
        id=${line#*\"id\":}
        id=${id%%,*}
        case "$line" in
            *'"initialize"'*) result='{"protocolVersion":"2025-03-26"}' ;;
            *'"tools/list"'*) result='{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}' ;;
            *'"notifications/cancelled"'*) last=${line#*\"requestId\":}; last=${last%%\}*}; continue ;;
            *'"stall":true'*) continue ;;
            *'"tools/call"'*) result=$last ;;
            *) continue ;;
        esac
        printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
    done
    "#;
    let config = McpServerConfig {
        name: "same".into(),
        enabled: true,
        call_timeout_ms: 2_000,
        transport: McpTransportConfig::Stdio {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd: None,
            env: BTreeMap::new(),
        },
    };
    let a = McpManager::new();
    let b = McpManager::new();
    a.connect_sidecar("test:a", config.clone()).await.unwrap();
    b.connect_sidecar("test:b", config).await.unwrap();
    let (tool, _, receipt) = a.catalog_entries(false).await.unwrap().pop().unwrap();
    let (_, _, other) = b.catalog_entries(false).await.unwrap().pop().unwrap();
    assert_ne!(receipt, other);
    assert!(b
        .call_discovered(&tool.name, Some(&receipt), None, json!({}))
        .await
        .is_err());
    let stalled = a.call_discovered(&tool.name, Some(&receipt), None, json!({"stall":true}));
    assert!(tokio::time::timeout(Duration::from_millis(80), stalled)
        .await
        .is_err());
    for (manager, key, expected) in [(&b, &other, "0"), (&a, &receipt, "3")] {
        let result = manager
            .call_discovered(&tool.name, Some(key), None, json!({}))
            .await
            .unwrap();
        assert_eq!(result.output_json, expected);
    }
}
