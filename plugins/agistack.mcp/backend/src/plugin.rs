//! Zero-privilege `agistack.mcp` plugin:
//! Concurrent multiplexed stdio, Streamable HTTP, and WebSocket MCP client manager
//! with `mcp.server.{connect,disconnect}` EventBus handlers and `/api/v1/p/agistack.mcp/*`.

use agistack_bot_contracts::ports as bot_ports;
use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::path::PathBuf;
use std::sync::Arc;

use crate::{build_execd_mcp_config, ExecdMountSpec, ExecdTransportMode};
use agistack_agent_runtime_contracts::TOPIC_TOOLS_CATALOG;

use agistack_mcp::{McpError, McpManager, McpSecretStore, McpServerConfig, McpTransportConfig};
use agistack_mcp_contracts::{
    AddMcpServerRequest, ConnectExecdRequest, McpCapabilitiesDto, McpServerSummaryDto,
};
mod desktop_bridge;
mod dispatch;
mod pool;
mod sidecars;
use async_trait::async_trait;
use pool::{Instance, Shared};
use serde::Deserialize;
use serde_json::{json, Value};

pub const MCP_PLUGIN_ID: &str = "agistack.mcp";
const MCP_SECRET_TENANT_ID: &str = "default";

struct ScopedHostMcpSecretStore {
    host: ScopedHostApi,
}

#[async_trait]
impl McpSecretStore for ScopedHostMcpSecretStore {
    async fn get_secret(&self, key: &str) -> Result<Option<String>, McpError> {
        self.host
            .secret_get(MCP_SECRET_TENANT_ID, key)
            .await
            .map_err(|e| McpError::SecretStore(e.to_string()))
    }

    async fn set_secret(&self, key: &str, value: &str) -> Result<(), McpError> {
        self.host
            .secret_set(MCP_SECRET_TENANT_ID, key, value)
            .await
            .map_err(|e| McpError::SecretStore(e.to_string()))
    }

    async fn delete_secret(&self, key: &str) -> Result<bool, McpError> {
        self.host
            .secret_delete(MCP_SECRET_TENANT_ID, key)
            .await
            .map_err(|e| McpError::SecretStore(e.to_string()))
    }
}

pub struct McpClientPlugin {
    instance: Arc<Instance>,
}

impl McpClientPlugin {
    pub fn new(config_file: PathBuf) -> Self {
        Self {
            instance: Instance::new(config_file, Arc::default()),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut manifest = crate::manifest();
        manifest.runtime.parallel = false;
        manifest
    }
}

fn require_cloud_superadmin(
    is_cloud: bool,
    principal: &PrincipalContext,
) -> Option<PluginHttpResponse> {
    if is_cloud && !principal.is_platform_superadmin() {
        Some(PluginHttpResponse::error(
            403,
            "forbidden: platform superadmin required for cloud MCP administration",
        ))
    } else {
        None
    }
}

fn parse_mcp_config_from_json(v: &Value, is_cloud: bool) -> Result<McpServerConfig, (u16, String)> {
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .filter(|s| !s.contains("__") && !s.chars().any(char::is_control))
        .ok_or_else(|| (400, "missing or invalid MCP server name".to_string()))?
        .to_string();
    let transport_kind = v
        .get("transport")
        .and_then(Value::as_str)
        .unwrap_or("stdio")
        .to_ascii_lowercase();
    let call_timeout_ms = v
        .get("call_timeout_ms")
        .and_then(Value::as_u64)
        .unwrap_or(30_000);
    let transport = match transport_kind.as_str() {
        "http" | "streamable_http" => {
            let url = v
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| (400, "http transport requires url".to_string()))?
                .to_string();
            let bearer_token = v
                .get("bearer_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let headers = v
                .get("headers")
                .and_then(Value::as_object)
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            McpTransportConfig::StreamableHttp {
                url,
                bearer_token,
                headers,
            }
        }
        "ws" | "websocket" | "web_socket" => {
            let url = v
                .get("url")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| (400, "ws transport requires url".to_string()))?
                .to_string();
            let bearer_token = v
                .get("bearer_token")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            McpTransportConfig::WebSocket { url, bearer_token }
        }
        "stdio" => {
            if is_cloud {
                return Err((
                    403,
                    "stdio MCP servers are disabled in cloud profile; use http or ws transport"
                        .to_string(),
                ));
            }
            let command = v
                .get("command")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| (400, "stdio transport requires command".to_string()))?
                .to_string();
            let args = v
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let env = v
                .get("env")
                .and_then(Value::as_object)
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            let cwd = v.get("cwd").and_then(Value::as_str).map(str::to_string);
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            }
        }
        other => {
            return Err((400, format!("unsupported MCP transport '{other}'")));
        }
    };
    Ok(McpServerConfig {
        name,
        transport,
        call_timeout_ms,
        enabled: true,
    })
}

#[async_trait]
impl ZeroPrivilegePlugin for McpClientPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.instance
            .managed
            .set_secret_store(Arc::new(ScopedHostMcpSecretStore { host: host.clone() }));
        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        self.instance.prepare(host, is_cloud).await?;
        dispatch::register(host, &self.instance)?;
        sidecars::register(host, &self.instance, is_cloud)?;

        // HTTP routes under `/api/v1/p/agistack.mcp/*`.
        // An older profile may have pinned a smaller set of route grants.
        if host
            .require_capability(
                host.scope().tenant_id().unwrap_or("*"),
                "route:register:/capabilities",
            )
            .is_ok()
        {
            let h = host.clone();
            host.routes_register(
                "GET",
                "/capabilities",
                route_handler(move |req| {
                    let can_manage = require_cloud_superadmin(is_cloud, &req.principal).is_none()
                        && h.check_principal_permission(&req.principal, "agistack.mcp:manage")
                            .is_ok();
                    async move {
                        let (transports, execd_modes) = match (can_manage, is_cloud) {
                            (false, _) => (vec![], vec![]),
                            (true, true) => (vec!["http", "ws"], vec!["docker", "ssh"]),
                            (true, false) => {
                                (vec!["stdio", "http", "ws"], vec!["local", "docker", "ssh"])
                            }
                        };
                        PluginHttpResponse::ok_json(&McpCapabilitiesDto {
                            can_manage,
                            transports: transports.into_iter().map(String::from).collect(),
                            execd_modes: execd_modes.into_iter().map(String::from).collect(),
                        })
                    }
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.instance);
            let h = host.clone();
            host.routes_register(
                "GET",
                "/servers",
                route_handler(move |_| {
                    let m = Arc::clone(&mgr);
                    let h = h.clone();
                    async move {
                        let mut summaries = m.managed.server_summaries().await;
                        for peer in m.selected(&h) {
                            summaries.extend(peer.manager.server_summaries().await)
                        }
                        let list: Vec<McpServerSummaryDto> = summaries
                            .into_iter()
                            .map(|(cfg, tool_count)| {
                                let transport = match cfg.transport {
                                    McpTransportConfig::Stdio { .. } => "stdio",
                                    McpTransportConfig::StreamableHttp { .. } => "http",
                                    McpTransportConfig::WebSocket { .. } => "ws",
                                }
                                .to_string();
                                McpServerSummaryDto {
                                    name: cfg.name,
                                    transport,
                                    enabled: cfg.enabled,
                                    call_timeout_ms: cfg.call_timeout_ms,
                                    tool_count,
                                }
                            })
                            .collect();
                        PluginHttpResponse::ok_json(&list)
                    }
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.instance);
            let h = host.clone();
            host.routes_register(
                "POST",
                "/servers",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    let h = h.clone();
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
                        let _writer = match m.enter_writer(&h).await {
                            Ok(guard) => guard,
                            Err(resp) => return resp,
                        };
                        let _registration = m.registration.lock().await;
                        #[derive(Deserialize)]
                        struct AddMcpServerHttpPayload {
                            #[serde(flatten)]
                            base: AddMcpServerRequest,
                            #[serde(default)]
                            headers: std::collections::BTreeMap<String, String>,
                            #[serde(default)]
                            env: std::collections::BTreeMap<String, String>,
                        }
                        let payload: AddMcpServerHttpPayload = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let mut body =
                            serde_json::to_value(&payload.base).unwrap_or_else(|_| json!({}));
                        if let Some(obj) = body.as_object_mut() {
                            if !payload.headers.is_empty() {
                                obj.insert("headers".into(), json!(payload.headers));
                            }
                            if !payload.env.is_empty() {
                                obj.insert("env".into(), json!(payload.env));
                            }
                        }
                        let cfg = match parse_mcp_config_from_json(&body, is_cloud) {
                            Ok(c) => c,
                            Err((status, msg)) => return PluginHttpResponse::error(status, msg),
                        };
                        let name = cfg.name.clone();
                        if m.reserved(&cfg.name) {
                            return PluginHttpResponse::error(
                                409,
                                "name belongs to an MCP sidecar",
                            );
                        }
                        match m.managed.connect_server(cfg).await {
                            Ok(tools) => PluginHttpResponse::ok_json(&json!({
                                "name": name,
                                "tool_count": tools.len(),
                            })),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.instance);
            let h = host.clone();
            host.routes_register(
                "DELETE",
                "/servers/{name}",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    let h = h.clone();
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
                        let _writer = match m.enter_writer(&h).await {
                            Ok(guard) => guard,
                            Err(resp) => return resp,
                        };
                        let _registration = m.registration.lock().await;
                        let name = req.param("name").unwrap_or("");
                        // An administrator can disconnect a live sidecar. Only
                        // remove the activation selected by this request. A
                        // retained task still owns its earlier client.
                        let removed = if let Some(peer) =
                            m.selected(&h).into_iter().find(|p| p.lease.name == name)
                        {
                            m.remove(&peer.lease, peer.activation)
                        } else {
                            match m.managed.try_disconnect_server(name).await {
                                Ok(removed) => removed,
                                Err(_) => {
                                    return PluginHttpResponse::error(
                                        503,
                                        "failed to persist MCP removal",
                                    )
                                }
                            }
                        };
                        PluginHttpResponse::ok_json(&json!({ "name": name, "removed": removed }))
                    }
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.instance);
            let h = host.clone();
            host.routes_register(
                "POST",
                "/servers/{name}/reload",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    let h = h.clone();
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
                        let _writer = match m.enter_writer(&h).await {
                            Ok(guard) => guard,
                            Err(resp) => return resp,
                        };
                        let _registration = m.registration.lock().await;
                        let name = req.param("name").unwrap_or("");
                        match m.managed.reload_server(name).await {
                            Ok(tools) => PluginHttpResponse::ok_json(&json!({
                                "name": name,
                                "tool_count": tools.len(),
                            })),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.instance);
            let h = host.clone();
            host.routes_register(
                "POST",
                "/execd/mount",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    let h = h.clone();
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
                        let _writer = match m.enter_writer(&h).await {
                            Ok(guard) => guard,
                            Err(resp) => return resp,
                        };
                        let _registration = m.registration.lock().await;
                        let body: ConnectExecdRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let Some(mode) = ExecdTransportMode::parse(&body.mode) else {
                            return PluginHttpResponse::error(
                                400,
                                format!("invalid mode '{}'", body.mode),
                            );
                        };
                        if is_cloud && mode == ExecdTransportMode::Local {
                            return PluginHttpResponse::error(
                                403,
                                "local execd mount is disabled in cloud profile; use docker or ssh mode",
                            );
                        }
                        let spec = ExecdMountSpec {
                            name: body.name,
                            mode,
                            target: body.target,
                            workspace_root: body.workspace_root,
                            binary_path: body.binary_path,
                            call_timeout_ms: body.call_timeout_ms.unwrap_or(30_000),
                        };
                        let cfg = match build_execd_mcp_config(&spec) {
                            Ok(c) => c,
                            Err(e) => return PluginHttpResponse::error(400, e.to_string()),
                        };
                        if m.reserved(&cfg.name) {
                            return PluginHttpResponse::error(
                                409,
                                "name belongs to an MCP sidecar",
                            );
                        }
                        match m.managed.connect_server(cfg).await {
                            Ok(tools) => PluginHttpResponse::ok_json(&json!({
                                "name": spec.name,
                                "tool_count": tools.len(),
                            })),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}

pub struct McpClientFactory {
    config_file: PathBuf,
    shared: Arc<Shared>,
}

impl McpClientFactory {
    pub fn new(config_file: PathBuf) -> Self {
        Self {
            config_file,
            shared: Arc::default(),
        }
    }
}

impl PluginFactory for McpClientFactory {
    fn manifest(&self) -> PluginManifestV2 {
        McpClientPlugin::build_manifest()
    }
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(McpClientPlugin {
            instance: Instance::new(self.config_file.clone(), self.shared.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_registration_rejects_both_explicit_and_default_stdio() {
        let local = json!({"name":"local","command":"helper"});
        assert!(parse_mcp_config_from_json(&local, false).is_ok());
        assert!(matches!(
            parse_mcp_config_from_json(&local, true),
            Err((403, _))
        ));
        let local = json!({"name":"local","transport":"StDiO","command":"helper"});
        assert!(matches!(
            parse_mcp_config_from_json(&local, true),
            Err((403, _))
        ));
        let remote =
            json!({"name":"remote","transport":"https","url":"https://example.invalid/mcp"});
        assert!(matches!(
            parse_mcp_config_from_json(&remote, true),
            Err((400, _))
        ));
        let remote =
            json!({"name":"remote","transport":"http","url":"https://example.invalid/mcp"});
        assert!(matches!(
            parse_mcp_config_from_json(&remote, true).unwrap().transport,
            McpTransportConfig::StreamableHttp { .. }
        ));
    }
}
