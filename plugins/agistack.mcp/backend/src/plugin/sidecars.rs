//! A sidecar lease is an opaque caller nonce within one trusted activation.
//! The name alone cannot select, replace or release a connection.
use super::pool::{Instance, Peer};
use super::*;
use agistack_mcp::stdio::program_sha256;
use agistack_mcp_contracts::{TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT, TOPIC_MCP_STATUS};
use agistack_plugin_sdk::native::{management::McpSidecarRequest, EventEnvelope};
use std::path::Path;

fn denied(reason: &str) -> RuntimeError {
    RuntimeError::PermissionDenied {
        plugin: MCP_PLUGIN_ID.into(),
        capability: "mcp:admin".into(),
        reason: reason.into(),
    }
}

fn lease(env: &EventEnvelope) -> RuntimeResult<McpSidecarRequest> {
    let req: McpSidecarRequest = serde_json::from_value(env.payload.clone())
        .map_err(|_| denied("missing or invalid MCP sidecar lease"))?;
    if req.plugin_id != env.source_plugin
        || req.instance_id.is_empty()
        || req.instance_id.contains(':')
        || req.name.is_empty()
    {
        return Err(denied("invalid MCP sidecar owner"));
    }
    Ok(req)
}

fn require_system(env: &EventEnvelope) -> RuntimeResult<()> {
    if !env.caller_superadmin || env.caller_auth_method != "system" || env.user_id != "system" {
        return Err(denied(
            "forbidden: platform superadmin required for MCP administration",
        ));
    }
    Ok(())
}

fn paired(program: &Path, expected: &Path, hash: Option<&str>) -> bool {
    if !expected.is_file() || expected.is_symlink() || program.file_name() != expected.file_name() {
        return false;
    }
    match hash {
        None => program == expected,
        Some(hash) => program_sha256(expected).is_ok_and(|digest| digest == hash),
    }
}

// Never send host credentials through a guest event. The platform's paired
// executable and its exact operator-approved invocation must both match.
fn configure(
    config: &mut McpServerConfig,
    req: &McpSidecarRequest,
    hash: Option<&str>,
) -> RuntimeResult<Option<String>> {
    let McpTransportConfig::Stdio {
        command,
        args,
        env,
        cwd,
    } = &mut config.transport
    else {
        if hash.is_some() {
            return Err(denied("MCP sidecar program requires stdio"));
        }
        return Ok(None);
    };
    if hash.is_some() {
        // A device lock and authenticated instance must not move to an
        // alternate application home or an environment chosen by the package.
        for key in env.keys() {
            let reserved = matches!(
                key.to_ascii_uppercase().as_str(),
                "HOME"
                    | "USERPROFILE"
                    | "AGISTACK_MCP_INSTANCE_ID"
                    | "AGISTACK_DEVICE_ID"
                    | "AGISTACK_BROWSER_BRIDGE_TOKEN"
                    | "AGISTACK_WORKSPACE_REVISION"
                    | "AGISTACK_WORKSPACE_ROOT"
            );
            let unexpected = match req.plugin_id.as_str() {
                "agistack.browser" => key != "AGISTACK_BROWSER_BRIDGE_URL",
                "agistack.cua" | "agistack.lsp" => true,
                _ => false,
            };
            if reserved || unexpected {
                return Err(denied("unapproved sidecar environment"));
            }
        }
    }
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_owned));
    let approved = |binary: &str| {
        dir.as_ref().is_some_and(|dir| {
            paired(
                Path::new(command),
                &dir.join(format!("{binary}{}", std::env::consts::EXE_SUFFIX)),
                hash,
            )
        })
    };
    let mut device = None;
    let keys: &[&str] = match req.plugin_id.as_str() {
        "agistack.browser" if approved("agistack-browser-mcp") => {
            let url = std::env::var("AGISTACK_BROWSER_BRIDGE_URL")
                .unwrap_or_else(|_| "ws://127.0.0.1:9229/api/v1/browser-bridge/ws".to_string());
            if cwd.is_none()
                && matches!(args.as_slice(),[flag,target] if flag=="--bridge-url" && target==&url)
                && env
                    .iter()
                    .all(|(k, v)| k == "AGISTACK_BROWSER_BRIDGE_URL" && v == &url)
            {
                &["AGISTACK_BROWSER_BRIDGE_TOKEN"]
            } else {
                &[]
            }
        }
        "agistack.lsp" if env.is_empty() && args.is_empty() && approved("agistack-lsp-mcp") => &[
            "AGISTACK_LSP_COMMAND",
            "AGISTACK_LSP_LANGUAGE",
            "AGISTACK_LSP_ARGS",
        ],
        "agistack.cua"
            if env.is_empty()
                && args.is_empty()
                && cwd.is_none()
                && approved("agistack-cua-mcp") =>
        {
            &["AGISTACK_CUA_HELPER_BIN", "AGISTACK_CUA_INPUT_MODE"]
        }
        _ => &[],
    };
    for &key in keys {
        if let Ok(value) = std::env::var(key) {
            env.insert(key.to_string(), value);
        }
    }
    if req.plugin_id == "agistack.cua" {
        let id = std::env::var("AGISTACK_DEVICE_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "local-device".into());
        env.insert("AGISTACK_DEVICE_ID".into(), id.clone());
        device = Some(id);
    }
    if hash.is_some() {
        env.insert("AGISTACK_MCP_INSTANCE_ID".into(), req.instance_id.clone());
        if req.plugin_id == "agistack.lsp" {
            let root = cwd
                .as_ref()
                .filter(|r| Path::new(r).is_absolute())
                .ok_or_else(|| denied("missing LSP root"))?;
            let revision = req
                .config
                .as_ref()
                .and_then(|cfg| cfg["workspace_revision"].as_u64())
                .filter(|r| *r > 0)
                .ok_or_else(|| denied("missing LSP revision"))?;
            env.insert("AGISTACK_WORKSPACE_REVISION".into(), revision.to_string());
            env.insert("AGISTACK_WORKSPACE_ROOT".into(), root.clone());
        }
    }
    Ok(device)
}

pub(super) async fn connect(
    host: &ScopedHostApi,
    instance: &Arc<Instance>,
    req: McpSidecarRequest,
    is_cloud: bool,
) -> RuntimeResult<usize> {
    let activation = host
        .execution_activation(&req.plugin_id)
        .ok_or_else(|| denied("unavailable MCP owner"))?;
    let body = req
        .config
        .as_ref()
        .ok_or_else(|| denied("missing MCP config"))?;
    let mut cfg = parse_mcp_config_from_json(body, is_cloud).map_err(|(status, reason)| {
        if status == 403 {
            denied(&reason)
        } else {
            RuntimeError::Other(reason)
        }
    })?;
    if cfg.name != req.name {
        return Err(denied("invalid MCP sidecar config"));
    }
    let hash = body
        .get("program_sha256")
        .map(|value| {
            value
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| denied("invalid MCP program digest"))
        })
        .transpose()?;
    let _registration = instance.registration.lock().await;
    if instance.managed.reserves_server_name(&req.name).await {
        return Err(denied("MCP server name already configured"));
    }
    for old in instance
        .all()
        .into_iter()
        .filter(|p| p.lease.name == req.name)
    {
        if old.lease.plugin_id != req.plugin_id
            || (old.activation == activation && old.lease.instance_id != req.instance_id)
        {
            return Err(denied("MCP sidecar name belongs to another owner"));
        }
        if old.activation == activation {
            let mut prior = old.lease.config.clone().unwrap_or_default();
            if req.plugin_id == "agistack.lsp" {
                for k in ["cwd", "workspace_revision"] {
                    prior[k] = body[k].clone()
                }
            }
            if prior != *body {
                return Err(denied("cannot retarget an MCP lease"));
            }
        }
    }
    let device_id = configure(&mut cfg, &req, hash)?;
    let isolated_chrome = desktop_bridge::configure(host, &req, &mut cfg, hash);
    let manager = Arc::new(McpManager::new());
    let owner = format!("{}:{}", req.plugin_id, req.instance_id);
    let tools = manager
        .connect_verified_sidecar(&owner, cfg, hash)
        .await
        .map_err(|error| {
            // A peer that exited after spawn is distinct from a missing or
            // modified program, an invalid RPC reply or a handshake timeout.
            let reason = match error {
                agistack_mcp::McpError::Disconnected(message)
                    if message == "MCP connection closed" =>
                {
                    "MCP sidecar closed during handshake"
                }
                _ => "MCP sidecar handshake failed",
            };
            RuntimeError::Other(reason.into())
        })?;
    if tools.is_empty() {
        return Ok(0);
    }
    let signed = hash.is_some();
    instance.install(
        host,
        Peer {
            activation,
            lease: req,
            manager,
            device_id,
            signed,
            isolated_chrome,
        },
    )?;
    Ok(tools.len())
}

async fn handle(
    host: &ScopedHostApi,
    instance: &Arc<Instance>,
    env: EventEnvelope,
    is_cloud: bool,
) -> RuntimeResult<Value> {
    if env.topic != TOPIC_MCP_STATUS {
        require_system(&env)?;
    }
    let req = lease(&env)?;
    match env.topic.as_str() {
        TOPIC_MCP_CONNECT => {
            let count = connect(host, instance, req, is_cloud).await?;
            if count == 0 {
                return Ok(json!({"connected":false, "tool_count":0, "error":"no_tools"}));
            }
            Ok(json!({"connected":true, "tool_count":count}))
        }
        TOPIC_MCP_DISCONNECT => {
            let _registration = instance.registration.lock().await;
            let disconnected = host
                .execution_activation(&req.plugin_id)
                .is_some_and(|id| instance.remove(&req, id));
            Ok(json!({"disconnected":disconnected}))
        }
        TOPIC_MCP_STATUS => {
            let mut count = None;
            if let Some(peer) = instance.selected(host).into_iter().find(|peer| {
                peer.lease.instance_id == req.instance_id
                    && peer.lease.plugin_id == req.plugin_id
                    && peer.lease.name == req.name
            }) {
                let owner = format!("{}:{}", req.plugin_id, req.instance_id);
                count = peer.manager.sidecar_status(&owner, &req.name).await;
            }
            Ok(json!({"connected":count.is_some(), "tool_count":count.unwrap_or_default()}))
        }
        _ => Err(denied("unknown MCP sidecar operation")),
    }
}

pub(super) fn register(
    host: &ScopedHostApi,
    instance: &Arc<Instance>,
    is_cloud: bool,
) -> RuntimeResult<()> {
    for topic in [TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT, TOPIC_MCP_STATUS] {
        let h = host.clone();
        let m = instance.clone();
        host.events_handle(
            topic,
            Arc::new(move |env| {
                let h = h.clone();
                let m = m.clone();
                Box::pin(async move { handle(&h, &m, env, is_cloud).await })
            }),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signed_program_cannot_override_device_ownership_or_isolation_paths() {
        for (plugin, key) in [
            ("cua", "HOME"),
            ("cua", "USERPROFILE"),
            ("cua", "Agistack_Device_Id"),
            ("cua", "AGISTACK_MCP_INSTANCE_ID"),
            ("browser", "AGISTACK_BROWSER_BRIDGE_TOKEN"),
            ("lsp", "AGISTACK_WORKSPACE_ROOT"),
        ] {
            let mut cfg = McpServerConfig {
                name: format!("agistack_{plugin}"),
                enabled: true,
                call_timeout_ms: 1000,
                transport: McpTransportConfig::Stdio {
                    command: "/private/program".into(),
                    args: vec![],
                    cwd: None,
                    env: [(key.into(), "injected".into())].into(),
                },
            };
            let req = McpSidecarRequest {
                plugin_id: format!("agistack.{plugin}"),
                instance_id: "lease".into(),
                name: cfg.name.clone(),
                replacing: false,
                config: Some(json!({})),
            };
            assert!(
                configure(&mut cfg, &req, Some(&"0".repeat(64))).is_err(),
                "{key}"
            );
        }
    }
}
