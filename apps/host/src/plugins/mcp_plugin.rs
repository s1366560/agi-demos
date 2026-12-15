//! Zero-privilege `agistack.mcp` plugin:
//! Concurrent multiplexed stdio, Streamable HTTP, and WebSocket MCP client manager
//! with `mcp.server.{connect,disconnect}` EventBus handlers and `/api/v1/p/agistack.mcp/*`.

use super::bot_ports;
use std::path::PathBuf;
use std::sync::Arc;

use agistack_contracts::{AddMcpServerRequest, ConnectExecdRequest, McpServerSummaryDto};
use agistack_core::ports::ToolHost;
use agistack_harness::event_contracts::{
    TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT, TOPIC_TOOLS_CATALOG,
};
use agistack_harness::{build_execd_mcp_config, ExecdMountSpec, ExecdTransportMode};
use agistack_mcp::{McpError, McpManager, McpSecretStore, McpServerConfig, McpTransportConfig};
use agistack_plugins::PluginFactory;
use agistack_runtime::{
    route_handler, EventHandleSpec, EventInterceptSpec, PluginHttpResponse, PluginManifestV2,
    PluginRouteSpec, PluginRuntimeKind, PluginUiRenderer, PluginUiViewChrome, PluginUiViewSpec,
    PrincipalContext, RouteAuthMode, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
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
    manager: Arc<McpManager>,
}

impl McpClientPlugin {
    pub fn new(config_file: PathBuf) -> Self {
        Self {
            manager: Arc::new(McpManager::new().with_config_file(config_file)),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            MCP_PLUGIN_ID,
            "MCP Client Manager",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Concurrent multiplexed stdio, Streamable HTTP, and WebSocket MCP server client."
                .into();
        m.events.metadata_only_topics = vec!["tools.*".into(), "mcp.*".into()];
        m.category = "integrations".into();
        m.provides = vec!["capability:mcp".into()];
        m.permissions.required = vec![
            format!("event:intercept:{TOPIC_TOOLS_CATALOG}"),
            "event:handle:tools.invoke.mcp__*".into(),
            format!("event:handle:{TOPIC_MCP_CONNECT}"),
            format!("event:handle:{TOPIC_MCP_DISCONNECT}"),
            "route:register:/servers*".into(),
            "route:register:/execd/*".into(),
            "secret:self".into(),
            "ui:view".into(),
        ];
        m.events.intercepts = vec![EventInterceptSpec {
            short_circuit: false,
            topic: TOPIC_TOOLS_CATALOG.into(),
            priority: 35,
            description: "Advertise live connected MCP server tools".into(),
        }];
        m.events.handles = vec![
            EventHandleSpec {
                topic: "tools.invoke.mcp__*".into(),
                description: "Dispatch namespaced MCP tool invocations".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: TOPIC_MCP_CONNECT.into(),
                description: "Connect an MCP server on behalf of an external MCP plugin".into(),
                input_schema: None,
                output_schema: None,
            },
            EventHandleSpec {
                topic: TOPIC_MCP_DISCONNECT.into(),
                description: "Disconnect an MCP server on plugin unload".into(),
                input_schema: None,
                output_schema: None,
            },
        ];
        m.permissions.declares = vec![
            agistack_runtime::DeclaredPermission {
                id: format!("{MCP_PLUGIN_ID}:read"),
                description: "Inspect connected MCP servers".into(),
                default_roles: vec![
                    "owner".into(),
                    "admin".into(),
                    "member".into(),
                    "viewer".into(),
                ],
            },
            agistack_runtime::DeclaredPermission {
                id: format!("{MCP_PLUGIN_ID}:manage"),
                description: "Connect, reload, disconnect MCP servers and mount execd".into(),
                default_roles: vec!["owner".into(), "admin".into()],
            },
        ];
        let perm_read = format!("{MCP_PLUGIN_ID}:read");
        let perm_manage = format!("{MCP_PLUGIN_ID}:manage");
        let route = |method: &str, path: &str, perm: &str, desc: &str| PluginRouteSpec {
            response_mode: Default::default(),
            method: method.into(),
            path: path.into(),
            auth: RouteAuthMode::Required,
            permission: Some(perm.into()),
            description: desc.into(),
            request_schema: None,
            response_schema: None,
        };
        m.routes = vec![
            route("GET", "/servers", &perm_read, "List connected MCP servers"),
            route("POST", "/servers", &perm_manage, "Connect a new MCP server"),
            route(
                "DELETE",
                "/servers/{name}",
                &perm_manage,
                "Disconnect an MCP server",
            ),
            route(
                "POST",
                "/servers/{name}/reload",
                &perm_manage,
                "Reload an MCP server",
            ),
            route(
                "POST",
                "/execd/mount",
                &perm_manage,
                "Mount agistack-execd over local, docker, or ssh",
            ),
        ];
        m.ui.views.push(PluginUiViewSpec {
            id: "mcp".into(),
            title: "MCP Servers".into(),
            description: "Manage stdio, Streamable HTTP, WebSocket, and execd MCP servers".into(),
            icon: "plug".into(),
            nav_group: "workspace".into(),
            order: 65,
            chrome: PluginUiViewChrome::Standard,
            renderer: PluginUiRenderer::ClientModule,
            entry: None,
            declarative_spec: None,
        });
        bot_ports::declare(&mut m, &[bot_ports::MCP]);
        m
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
        .ok_or_else(|| (400, "missing MCP server name".to_string()))?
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
        self.manager
            .set_secret_store(Arc::new(ScopedHostMcpSecretStore { host: host.clone() }));

        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        match self.manager.load_persisted_configs().await {
            Ok(configs) => {
                for cfg in configs {
                    if !cfg.enabled {
                        continue;
                    }
                    if is_cloud && matches!(cfg.transport, McpTransportConfig::Stdio { .. }) {
                        tracing::warn!(
                            server = %cfg.name,
                            "skipping persisted stdio MCP server in cloud profile"
                        );
                        continue;
                    }
                    if let Err(err) = self.manager.connect_persisted_server(cfg.clone()).await {
                        tracing::warn!(
                            server = %cfg.name,
                            error = %err,
                            "failed to reconnect persisted MCP server"
                        );
                    }
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to load persisted MCP server configs");
            }
        }

        let bot_enabled = bot_ports::enabled(host, &[bot_ports::MCP]);
        if bot_enabled {
            bot_ports::register_mcp(host, self.manager.clone())?;
        }

        // Dynamic `tools.catalog` interceptor querying live connected MCP tools.
        {
            let mgr = Arc::clone(&self.manager);
            let provider = host.clone();
            host.events_intercept(
                TOPIC_TOOLS_CATALOG,
                35,
                Arc::new(move |mut env, next| {
                    let m = Arc::clone(&mgr);
                    let is_bot = env.source_plugin == "agistack.bot";
                    let allowed = !is_bot
                        || (bot_enabled && bot_ports::mcp_enabled(&provider, &env.to_principal()));
                    Box::pin(async move {
                        if !allowed {
                            return next(env).await;
                        }
                        let _ = m.sync_changed_catalogs().await;
                        let defs = if is_bot {
                            m.bound_definitions().await.unwrap_or_default()
                        } else {
                            m.tool_definitions()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|d| (d, String::new()))
                                .collect()
                        };
                        let mut arr = env
                            .payload
                            .get("tools")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        for (d, binding) in defs {
                            let risk = m.tool_risk(&d.name);
                            let mut item = json!({
                                "plugin_id": MCP_PLUGIN_ID,
                                "name": d.name,
                                "description": d.description,
                                "input_schema": d.input_schema,
                                "read_only": risk.read_only,
                                "mutating": risk.mutating,
                                "elevated": risk.elevated,
                            });
                            if !binding.is_empty() {
                                item["binding"] = Value::String(binding);
                            }
                            arr.push(item);
                        }
                        env.payload["tools"] = Value::Array(arr);
                        next(env).await
                    })
                }),
            )?;
        }

        // Close live MCP subprocesses/sockets on plugin unload WITHOUT wiping persisted
        // server definitions or vaulted secrets.
        {
            let mgr = Arc::clone(&self.manager);
            host.on_dispose_async(move || async move {
                mgr.shutdown_all().await;
            });
        }

        // Wildcard `tools.invoke.mcp__*` handler.
        {
            let mgr = Arc::clone(&self.manager);
            host.events_handle(
                "tools.invoke.mcp__*",
                Arc::new(move |env| {
                    let m = Arc::clone(&mgr);
                    Box::pin(async move {
                        let tool_name = env
                            .topic
                            .strip_prefix("tools.invoke.")
                            .unwrap_or(&env.topic);
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let raw = serde_json::to_string(&args)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let result = m
                            .call_with_content(tool_name, &raw)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let mut resp = json!({ "output": result.output_json });
                        if !result.media.is_empty() {
                            resp["media"] = serde_json::to_value(&result.media)
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        }
                        Ok(resp)
                    })
                }),
            )?;
        }

        // External & sidecar MCP plugin connect / disconnect handlers.
        {
            let mgr = Arc::clone(&self.manager);
            host.events_handle(
                TOPIC_MCP_CONNECT,
                Arc::new(move |env| {
                    let m = Arc::clone(&mgr);
                    Box::pin(async move {
                        if is_cloud && !env.caller_superadmin {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: MCP_PLUGIN_ID.into(),
                                capability: "mcp:admin".into(),
                                reason: "forbidden: platform superadmin required for cloud MCP administration"
                                    .into(),
                            });
                        }
                        let cfg_json = env.payload.get("config").unwrap_or(&env.payload);
                        let cfg = match parse_mcp_config_from_json(cfg_json, is_cloud) {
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
                        let tools = m
                            .connect_server(cfg)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "connected": true, "tool_count": tools.len() }))
                    })
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.manager);
            host.events_handle(
                TOPIC_MCP_DISCONNECT,
                Arc::new(move |env| {
                    let m = Arc::clone(&mgr);
                    Box::pin(async move {
                        if is_cloud && !env.caller_superadmin {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: MCP_PLUGIN_ID.into(),
                                capability: "mcp:admin".into(),
                                reason: "forbidden: platform superadmin required for cloud MCP administration"
                                    .into(),
                            });
                        }
                        let name = env
                            .payload
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let disconnected = m.disconnect_server(name).await;
                        Ok(json!({ "disconnected": disconnected }))
                    })
                }),
            )?;
        }

        // HTTP routes under `/api/v1/p/agistack.mcp/*`.
        {
            let mgr = Arc::clone(&self.manager);
            host.routes_register(
                "GET",
                "/servers",
                route_handler(move |_| {
                    let m = Arc::clone(&mgr);
                    async move {
                        let list: Vec<McpServerSummaryDto> = m
                            .server_summaries()
                            .await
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
            let mgr = Arc::clone(&self.manager);
            host.routes_register(
                "POST",
                "/servers",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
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
                        match m.connect_server(cfg).await {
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
            let mgr = Arc::clone(&self.manager);
            host.routes_register(
                "DELETE",
                "/servers/{name}",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
                        let name = req.param("name").unwrap_or("");
                        let removed = m.disconnect_server(name).await;
                        PluginHttpResponse::ok_json(&json!({ "name": name, "removed": removed }))
                    }
                }),
            )?;
        }
        {
            let mgr = Arc::clone(&self.manager);
            host.routes_register(
                "POST",
                "/servers/{name}/reload",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
                        let name = req.param("name").unwrap_or("");
                        match m.reload_server(name).await {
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
            let mgr = Arc::clone(&self.manager);
            host.routes_register(
                "POST",
                "/execd/mount",
                route_handler(move |req| {
                    let m = Arc::clone(&mgr);
                    async move {
                        if let Some(resp) = require_cloud_superadmin(is_cloud, &req.principal) {
                            return resp;
                        }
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
                        match m.connect_server(cfg).await {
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
}

impl McpClientFactory {
    pub fn new(config_file: PathBuf) -> Self {
        Self { config_file }
    }
}

impl PluginFactory for McpClientFactory {
    fn manifest(&self) -> PluginManifestV2 {
        McpClientPlugin::build_manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(McpClientPlugin::new(self.config_file.clone()))
    }
}
