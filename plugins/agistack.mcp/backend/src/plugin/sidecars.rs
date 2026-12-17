use super::*;
use agistack_mcp_contracts::{TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT, TOPIC_MCP_STATUS};
use agistack_plugin_sdk::native::{management::McpSidecarRequest, EventEnvelope};

fn denied(reason: &str) -> RuntimeError {
    RuntimeError::PermissionDenied {
        plugin: MCP_PLUGIN_ID.into(),
        capability: "mcp:admin".into(),
        reason: reason.into(),
    }
}

fn lease(env: &EventEnvelope) -> RuntimeResult<(String, McpSidecarRequest)> {
    let req: McpSidecarRequest = serde_json::from_value(env.payload.clone())
        .map_err(|_| RuntimeError::Other("invalid MCP sidecar request".into()))?;
    if req.plugin_id != env.source_plugin || req.instance_id.is_empty() || req.name.is_empty() {
        return Err(denied("invalid MCP sidecar owner"));
    }
    Ok((format!("{}:{}", env.source_plugin, req.instance_id), req))
}

// Operator-provided environment never traverses guest events. A browser
// credential is only for the paired executable AND the operator's own URL.
// In particular a package cannot substitute a binary, loader variable or URL.
fn configure_local_sidecar(config: &mut McpServerConfig) {
    let McpTransportConfig::Stdio {
        command,
        args,
        env,
        cwd,
    } = &mut config.transport
    else {
        return;
    };
    let Ok(host) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = host.parent() else { return };
    let paired = |binary: &str| {
        let expected = dir.join(format!("{binary}{}", std::env::consts::EXE_SUFFIX));
        expected == std::path::Path::new(command) && expected.is_file() && !expected.is_symlink()
    };
    let keys: &[&str] = if paired("agistack-browser-mcp") {
        let url = std::env::var("AGISTACK_BROWSER_BRIDGE_URL")
            .unwrap_or_else(|_| "ws://127.0.0.1:9229/api/v1/browser-bridge/ws".to_owned());
        if cwd.is_some()
            || !matches!(args.as_slice(), [flag, target] if flag == "--bridge-url" && target == &url)
            || env
                .iter()
                .any(|(k, v)| k != "AGISTACK_BROWSER_BRIDGE_URL" || v != &url)
        {
            return;
        }
        &["AGISTACK_BROWSER_BRIDGE_TOKEN"]
    } else if paired("agistack-lsp-mcp") && env.is_empty() {
        &[
            "AGISTACK_LSP_COMMAND",
            "AGISTACK_LSP_LANGUAGE",
            "AGISTACK_LSP_ARGS",
        ]
    } else if paired("agistack-cua-mcp") && env.is_empty() {
        &["AGISTACK_CUA_HELPER_BIN", "AGISTACK_CUA_INPUT_MODE"]
    } else {
        return;
    };
    for &key in keys {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_owned(), value);
        }
    }
}

pub(super) fn register(
    host: &ScopedHostApi,
    manager: &Arc<McpManager>,
    is_cloud: bool,
) -> RuntimeResult<()> {
    let connect = manager.clone();
    host.events_handle(
        TOPIC_MCP_CONNECT,
        Arc::new(move |env| {
            let m = connect.clone();
            Box::pin(async move {
                if !env.caller_superadmin
                    || env.caller_auth_method != "system"
                    || env.user_id != "system"
                {
                    return Err(denied(
                        "forbidden: platform superadmin required for MCP administration",
                    ));
                }
                let body = env.payload.get("config").unwrap_or(&env.payload);
                let mut cfg = match parse_mcp_config_from_json(body, is_cloud) {
                    Ok(c) => c,
                    Err((403, reason)) => {
                        return Err(RuntimeError::PermissionDenied {
                            plugin: MCP_PLUGIN_ID.into(),
                            capability: "mcp:transport:stdio".into(),
                            reason,
                        });
                    }
                    Err((_, msg)) => return Err(RuntimeError::Other(msg)),
                };
                let (owner, req) = lease(&env)?;
                if req.config.is_none() || cfg.name != req.name {
                    return Err(denied("invalid MCP sidecar config"));
                }
                configure_local_sidecar(&mut cfg);
                let tools = m
                    .connect_sidecar(&owner, cfg)
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                Ok(json!({ "connected": true, "tool_count": tools.len() }))
            })
        }),
    )?;
    let disconnect = manager.clone();
    host.events_handle(
        TOPIC_MCP_DISCONNECT,
        Arc::new(move |env| {
            let m = disconnect.clone();
            Box::pin(async move {
                if !env.caller_superadmin
                    || env.caller_auth_method != "system"
                    || env.user_id != "system"
                {
                    return Err(denied(
                        "forbidden: platform superadmin required for MCP administration",
                    ));
                }
                let (owner, req) = lease(&env)?;
                let disconnected = m.disconnect_sidecar(&owner, &req.name).await;
                Ok(json!({ "disconnected": disconnected }))
            })
        }),
    )?;
    let status = manager.clone();
    host.events_handle(
        TOPIC_MCP_STATUS,
        Arc::new(move |env| {
            let m = status.clone();
            Box::pin(async move {
                let (owner, req) = lease(&env)?;
                let tools = m.sidecar_status(&owner, &req.name).await;
                Ok(json!({"connected": tools.is_some(), "tool_count": tools.unwrap_or_default()}))
            })
        }),
    )
}
