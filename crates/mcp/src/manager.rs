//! Multi-server `McpManager` with live `tools/list_changed` resync and `ToolHost` adapter.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::Value;

use crate::http_ws::{StreamableHttpMcpClient, WebSocketMcpClient};
use crate::protocol::{
    parse_namespaced_tool, McpError, McpServerConfig, McpToolInfo, McpTransportConfig,
};
use crate::stdio::StdioMcpClient;

enum ConnectedTransport {
    Stdio(StdioMcpClient),
    Http(StreamableHttpMcpClient),
    Ws(WebSocketMcpClient),
}

impl ConnectedTransport {
    async fn list_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        match self {
            Self::Stdio(c) => c.list_tools().await,
            Self::Http(c) => c.list_tools().await,
            Self::Ws(c) => c.list_tools().await,
        }
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Result<Value, McpError> {
        match self {
            Self::Stdio(c) => c.call_tool(name, arguments).await,
            Self::Http(c) => c.call_tool(name, arguments).await,
            Self::Ws(c) => c.call_tool(name, arguments).await,
        }
    }

    fn tools_changed_generation(&self) -> u64 {
        match self {
            Self::Stdio(c) => c.tools_changed_generation(),
            Self::Http(_) => 0,
            Self::Ws(c) => c.tools_changed_generation(),
        }
    }
}

struct ServerEntry {
    config: McpServerConfig,
    client: Arc<ConnectedTransport>,
    last_synced_gen: u64,
    tools: Vec<McpToolInfo>,
}

/// Manages all connected MCP servers and exposes their tools behind `ToolHost`.
#[derive(Default)]
pub struct McpManager {
    servers: tokio::sync::RwLock<BTreeMap<String, ServerEntry>>,
    cached_defs: RwLock<Vec<ToolDefinition>>,
    config_path: RwLock<Option<PathBuf>>,
}

impl McpManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a JSON config file where dynamically added/removed MCP server
    /// definitions are persisted across host restarts.
    pub fn with_config_file(self, path: PathBuf) -> Self {
        if let Ok(mut guard) = self.config_path.write() {
            *guard = Some(path);
        }
        self
    }

    /// Read previously persisted MCP server configs (if any) without mutating live state.
    pub fn read_persisted_configs(&self) -> Vec<McpServerConfig> {
        let path = self.config_path.read().ok().and_then(|g| g.clone());
        let Some(path) = path else {
            return Vec::new();
        };
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    async fn persist_configs(&self) {
        let path = self.config_path.read().ok().and_then(|g| g.clone());
        let Some(path) = path else {
            return;
        };
        let configs = self.server_configs().await;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(&configs) {
            let _ = std::fs::write(&path, json);
        }
    }

    pub async fn connect_server(
        &self,
        config: McpServerConfig,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        let transport = match &config.transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => ConnectedTransport::Stdio(
                StdioMcpClient::connect(command, args, env, cwd.as_deref(), config.call_timeout_ms)
                    .await?,
            ),
            McpTransportConfig::StreamableHttp {
                url,
                bearer_token,
                headers,
            } => ConnectedTransport::Http(
                StreamableHttpMcpClient::connect(
                    url.clone(),
                    bearer_token.clone(),
                    headers.clone(),
                    config.call_timeout_ms,
                )
                .await?,
            ),
            McpTransportConfig::WebSocket { url, bearer_token } => ConnectedTransport::Ws(
                WebSocketMcpClient::connect(url, bearer_token.as_deref(), config.call_timeout_ms)
                    .await?,
            ),
        };
        let tools = transport.list_tools().await?;
        let gen = transport.tools_changed_generation();
        let name = config.name.clone();
        {
            let mut guard = self.servers.write().await;
            guard.insert(
                name,
                ServerEntry {
                    config,
                    client: Arc::new(transport),
                    last_synced_gen: gen,
                    tools: tools.clone(),
                },
            );
        }
        self.rebuild_cached_defs().await;
        self.persist_configs().await;
        Ok(tools)
    }

    pub async fn disconnect_server(&self, name: &str) -> bool {
        let removed = self.servers.write().await.remove(name).is_some();
        if removed {
            self.rebuild_cached_defs().await;
            self.persist_configs().await;
        }
        removed
    }

    /// Reconnect an already-registered MCP server using its saved config and
    /// refresh its tool definitions live.
    pub async fn reload_server(&self, name: &str) -> Result<Vec<McpToolInfo>, McpError> {
        let config = {
            let guard = self.servers.read().await;
            guard
                .get(name)
                .map(|entry| entry.config.clone())
                .ok_or_else(|| McpError::UnknownServer(name.to_string()))?
        };
        self.connect_server(config).await
    }

    /// Re-fetch tool lists for any server that emitted `notifications/tools/list_changed`.
    pub async fn sync_changed_catalogs(&self) -> Result<usize, McpError> {
        let to_refresh: Vec<(String, Arc<ConnectedTransport>, u64)> = {
            let guard = self.servers.read().await;
            guard
                .iter()
                .filter_map(|(name, entry)| {
                    let current = entry.client.tools_changed_generation();
                    (current > entry.last_synced_gen)
                        .then(|| (name.clone(), Arc::clone(&entry.client), current))
                })
                .collect()
        };

        let mut refreshed = 0usize;
        for (name, client, gen) in to_refresh {
            let tools = client.list_tools().await?;
            let mut guard = self.servers.write().await;
            if let Some(entry) = guard.get_mut(&name) {
                entry.tools = tools;
                entry.last_synced_gen = gen;
                refreshed += 1;
            }
        }
        if refreshed > 0 {
            self.rebuild_cached_defs().await;
        }
        Ok(refreshed)
    }

    pub async fn server_configs(&self) -> Vec<McpServerConfig> {
        self.servers
            .read()
            .await
            .values()
            .map(|e| e.config.clone())
            .collect()
    }

    /// Return each registered server config alongside its active tool count.
    pub async fn server_summaries(&self) -> Vec<(McpServerConfig, usize)> {
        self.servers
            .read()
            .await
            .values()
            .map(|e| (e.config.clone(), e.tools.len()))
            .collect()
    }

    async fn rebuild_cached_defs(&self) {
        let guard = self.servers.read().await;
        let defs: Vec<ToolDefinition> = guard
            .iter()
            .flat_map(|(server, entry)| {
                entry
                    .tools
                    .iter()
                    .map(move |t| t.to_tool_definition(server))
            })
            .collect();
        if let Ok(mut cache) = self.cached_defs.write() {
            *cache = defs;
        }
    }
}

#[async_trait]
impl ToolHost for McpManager {
    fn list_tools(&self) -> Vec<String> {
        self.cached_defs
            .read()
            .map(|g| g.iter().map(|d| d.name.clone()).collect())
            .unwrap_or_default()
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.cached_defs
            .read()
            .ok()
            .and_then(|g| g.iter().find(|d| d.name == name).cloned())
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let (server, raw_tool) = parse_namespaced_tool(tool)
            .ok_or_else(|| CoreError::Tool(format!("not an MCP tool: {tool}")))?;
        let arguments: Value = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid MCP tool JSON args: {e}")))?;

        let client = {
            let guard = self.servers.read().await;
            guard
                .get(server)
                .map(|e| Arc::clone(&e.client))
                .ok_or_else(|| CoreError::Tool(format!("unknown MCP server: {server}")))?
        };

        let result = client
            .call_tool(raw_tool, arguments)
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        serde_json::to_string(&result).map_err(|e| CoreError::Tool(e.to_string()))
    }
}
