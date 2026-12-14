//! Multi-server `McpManager` with vault-backed secret persistence, atomic `0o600`
//! scrubbed config storage, live `tools/list_changed` resync, and `ToolHost` adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::http_ws::{StreamableHttpMcpClient, WebSocketMcpClient};
use crate::protocol::{
    parse_mcp_call_result, parse_namespaced_tool, McpError, McpServerConfig, McpToolInfo,
    McpTransportConfig,
};
use crate::secret_store::{
    hydrate_persisted_config, migrate_disk_entry, plan_scrubbed_config, write_private_atomic,
    DiskMcpServerConfig, McpSecretStore, PersistedMcpServerConfig,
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

// Bind grants to the endpoint and its current authorization at connection
// time. Avoid retaining hydrated MCP credentials just to compare approvals.
fn endpoint_digest(config: &McpServerConfig) -> Result<[u8; 32], McpError> {
    Ok(Sha256::digest(serde_json::to_vec(config)?).into())
}

fn binding(endpoint: &[u8; 32], tool: &McpToolInfo) -> CoreResult<String> {
    let bytes =
        serde_json::to_vec(&(endpoint, tool)).map_err(|e| CoreError::Tool(e.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

struct ServerEntry {
    endpoint: [u8; 32],
    persisted: PersistedMcpServerConfig,
    /// Only populated in pure ephemeral in-memory mode (`config_path` and `secret_store` both `None`).
    ephemeral_config: Option<McpServerConfig>,
    client: Arc<ConnectedTransport>,
    last_synced_gen: u64,
    tools: Vec<McpToolInfo>,
}

/// Manages all connected MCP servers and exposes their tools behind `ToolHost`.
#[derive(Default)]
pub struct McpManager {
    servers: tokio::sync::RwLock<BTreeMap<String, ServerEntry>>,
    inactive_persisted: tokio::sync::RwLock<BTreeMap<String, PersistedMcpServerConfig>>,
    cached_defs: RwLock<Vec<ToolDefinition>>,
    cached_tool_infos: RwLock<BTreeMap<String, McpToolInfo>>,
    config_path: RwLock<Option<PathBuf>>,
    secret_store: RwLock<Option<Arc<dyn McpSecretStore>>>,
    persist_lock: tokio::sync::Mutex<()>,
    has_unmigrated_legacy: AtomicBool,
    #[cfg(test)]
    net_guard_policy_override: RwLock<Option<agistack_net_guard::NetGuardPolicy>>,
}

impl McpManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach a JSON config file where scrubbed MCP server definitions are persisted
    /// atomically with `0o600` permissions across host restarts.
    pub fn with_config_file(self, path: PathBuf) -> Self {
        if let Ok(mut guard) = self.config_path.write() {
            *guard = Some(path);
        }
        self
    }

    /// Attach a scoped secret store (backed by `ApplicationCredentialVault` via `ScopedHostApi`).
    pub fn with_secret_store(self, store: Arc<dyn McpSecretStore>) -> Self {
        self.set_secret_store(store);
        self
    }

    /// Attach or replace the scoped secret store after construction (e.g. during plugin `activate()`).
    pub fn set_secret_store(&self, store: Arc<dyn McpSecretStore>) {
        if let Ok(mut guard) = self.secret_store.write() {
            *guard = Some(store);
        }
    }

    #[cfg(test)]
    pub(crate) fn with_test_net_guard_policy(
        self,
        policy: agistack_net_guard::NetGuardPolicy,
    ) -> Self {
        if let Ok(mut guard) = self.net_guard_policy_override.write() {
            *guard = Some(policy);
        }
        self
    }

    fn current_config_path(&self) -> Option<PathBuf> {
        self.config_path.read().ok().and_then(|g| g.clone())
    }

    fn current_secret_store(&self) -> Option<Arc<dyn McpSecretStore>> {
        self.secret_store.read().ok().and_then(|g| g.clone())
    }

    async fn connect_transport(
        &self,
        config: &McpServerConfig,
    ) -> Result<ConnectedTransport, McpError> {
        match &config.transport {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => Ok(ConnectedTransport::Stdio(
                StdioMcpClient::connect(command, args, env, cwd.as_deref(), config.call_timeout_ms)
                    .await?,
            )),
            McpTransportConfig::StreamableHttp {
                url,
                bearer_token,
                headers,
            } => {
                #[cfg(test)]
                if let Some(policy) = self
                    .net_guard_policy_override
                    .read()
                    .ok()
                    .and_then(|g| g.clone())
                {
                    return Ok(ConnectedTransport::Http(
                        StreamableHttpMcpClient::connect_with_policy(
                            url.clone(),
                            bearer_token.clone(),
                            headers.clone(),
                            config.call_timeout_ms,
                            policy,
                        )
                        .await?,
                    ));
                }
                Ok(ConnectedTransport::Http(
                    StreamableHttpMcpClient::connect(
                        url.clone(),
                        bearer_token.clone(),
                        headers.clone(),
                        config.call_timeout_ms,
                    )
                    .await?,
                ))
            }
            McpTransportConfig::WebSocket { url, bearer_token } => {
                #[cfg(test)]
                if let Some(policy) = self
                    .net_guard_policy_override
                    .read()
                    .ok()
                    .and_then(|g| g.clone())
                {
                    return Ok(ConnectedTransport::Ws(
                        WebSocketMcpClient::connect_with_policy(
                            url,
                            bearer_token.as_deref(),
                            config.call_timeout_ms,
                            policy,
                        )
                        .await?,
                    ));
                }
                Ok(ConnectedTransport::Ws(
                    WebSocketMcpClient::connect(
                        url,
                        bearer_token.as_deref(),
                        config.call_timeout_ms,
                    )
                    .await?,
                ))
            }
        }
    }

    /// Load persisted MCP server configs from disk, transparently migrating any legacy
    /// plaintext secrets into the attached secret store and atomically scrubbing `mcp_servers.json`
    /// to `0o600`, then hydrating all healthy entries for boot reconnection.
    pub async fn load_persisted_configs(&self) -> Result<Vec<McpServerConfig>, McpError> {
        let _persist_guard = self.persist_lock.lock().await;
        let Some(path) = self.current_config_path() else {
            return Ok(Vec::new());
        };
        let raw = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(McpError::Io(err)),
        };
        let disk_entries: Vec<DiskMcpServerConfig> = serde_json::from_str(&raw)?;
        let store = self.current_secret_store();

        // Pass 1: Migrate legacy plaintext fields into vault and validate all secret keys.
        let mut scrubbed_entries = Vec::with_capacity(disk_entries.len());
        let mut migrated_any = false;
        let mut migration_failed = false;
        let mut failed_servers = BTreeSet::new();

        for disk_entry in disk_entries {
            let entry_name = disk_entry.name.clone();
            match migrate_disk_entry(disk_entry, store.as_deref()).await {
                Ok((persisted, migrated)) => {
                    if migrated {
                        migrated_any = true;
                    }
                    scrubbed_entries.push(persisted);
                }
                Err(err) => {
                    migration_failed = true;
                    failed_servers.insert(entry_name.clone());
                    tracing::error!(
                        server = %entry_name,
                        error = %err,
                        "failed to migrate legacy MCP server secrets; preserving disk file without overwriting"
                    );
                }
            }
        }

        self.has_unmigrated_legacy
            .store(migration_failed, Ordering::SeqCst);
        if migrated_any && !migration_failed {
            let bytes = serde_json::to_vec_pretty(&scrubbed_entries)?;
            write_private_atomic(&path, &bytes)?;
        }

        // Pass 2: Record persisted entries as inactive until connected, and hydrate healthy configs.
        {
            let active = self.servers.read().await;
            let mut inactive = self.inactive_persisted.write().await;
            for persisted in &scrubbed_entries {
                if !active.contains_key(&persisted.name) {
                    inactive.insert(persisted.name.clone(), persisted.clone());
                }
            }
        }

        let mut hydrated = Vec::new();
        for persisted in &scrubbed_entries {
            if failed_servers.contains(&persisted.name) {
                continue;
            }
            match hydrate_persisted_config(persisted, store.as_deref()).await {
                Ok(cfg) => hydrated.push(cfg),
                Err(err) => {
                    tracing::warn!(
                        server = %persisted.name,
                        error = %err,
                        "failed to hydrate persisted MCP server secrets; skipping server"
                    );
                }
            }
        }

        Ok(hydrated)
    }

    /// Connect a server already loaded by [`Self::load_persisted_configs`] during plugin startup
    /// without redundantly re-writing vault secrets or clobbering sibling persisted servers.
    pub async fn connect_persisted_server(
        &self,
        config: McpServerConfig,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        let transport = self.connect_transport(&config).await?;
        let tools = transport.list_tools().await?;
        let gen = transport.tools_changed_generation();
        let name = config.name.clone();

        let persisted = {
            let mut inactive = self.inactive_persisted.write().await;
            match inactive.remove(&name) {
                Some(p) => p,
                None => plan_scrubbed_config(&config)?.0,
            }
        };

        {
            let mut guard = self.servers.write().await;
            guard.insert(
                name,
                ServerEntry {
                    endpoint: endpoint_digest(&config)?,
                    persisted,
                    ephemeral_config: None,
                    client: Arc::new(transport),
                    last_synced_gen: gen,
                    tools: tools.clone(),
                },
            );
        }
        self.rebuild_cached_defs().await;
        Ok(tools)
    }

    async fn persist_configs(&self) -> Result<(), McpError> {
        let _persist_guard = self.persist_lock.lock().await;
        let Some(path) = self.current_config_path() else {
            return Ok(());
        };
        if self.has_unmigrated_legacy.load(Ordering::SeqCst) {
            return Err(McpError::SecretStore(
                "refusing to overwrite mcp_servers.json while unmigrated legacy secret entries remain on disk"
                    .into(),
            ));
        }
        let mut combined: BTreeMap<String, PersistedMcpServerConfig> = {
            let inactive = self.inactive_persisted.read().await;
            inactive.clone()
        };
        {
            let active = self.servers.read().await;
            for (name, entry) in active.iter() {
                combined.insert(name.clone(), entry.persisted.clone());
            }
        }
        let ordered: Vec<PersistedMcpServerConfig> = combined.into_values().collect();
        let bytes = serde_json::to_vec_pretty(&ordered)?;
        write_private_atomic(&path, &bytes)
    }

    pub async fn connect_server(
        &self,
        config: McpServerConfig,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        // Step 1: Pre-flight fail-closed secret & key validation BEFORE dialing transport.
        let (persisted, secrets) = plan_scrubbed_config(&config)?;
        let has_secrets = !secrets.is_empty();
        let has_config_path = self.current_config_path().is_some();
        let store = self.current_secret_store();
        if has_config_path && self.has_unmigrated_legacy.load(Ordering::SeqCst) {
            return Err(McpError::SecretStore(
                "cannot persist new MCP server while unmigrated legacy secret entries remain on disk"
                    .into(),
            ));
        }
        if has_secrets && has_config_path && store.is_none() {
            return Err(McpError::SecretStore(
                "cannot persist MCP server secrets without an attached secret store".into(),
            ));
        }

        // Step 2: Connect transport & verify tools list (vault & disk untouched on failure).
        let transport = self.connect_transport(&config).await?;
        let tools = transport.list_tools().await?;
        let gen = transport.tools_changed_generation();

        // Step 3: Persist secrets into vault BEFORE mutating active state or disk.
        let old_keys = self.existing_secret_keys(&config.name).await;
        let new_keys = persisted.secret_keys();
        if has_secrets {
            if let Some(secret_store) = store.as_deref() {
                let mut newly_created: Vec<String> = Vec::new();
                for (k, v) in &secrets {
                    if let Err(err) = secret_store.set_secret(k, v).await {
                        for created in &newly_created {
                            let _ = secret_store.delete_secret(created).await;
                        }
                        return Err(err);
                    }
                    if !old_keys.contains(k) {
                        newly_created.push(k.clone());
                    }
                }
            }
        }

        // Step 4: Commit in-memory state, atomically persist scrubbed config, clean up orphan keys.
        let ephemeral_config = if store.is_none() && !has_config_path {
            Some(config.clone())
        } else {
            None
        };
        let name = config.name.clone();
        {
            let mut guard = self.servers.write().await;
            guard.insert(
                name.clone(),
                ServerEntry {
                    endpoint: endpoint_digest(&config)?,
                    persisted,
                    ephemeral_config,
                    client: Arc::new(transport),
                    last_synced_gen: gen,
                    tools: tools.clone(),
                },
            );
        }
        self.inactive_persisted.write().await.remove(&name);
        self.rebuild_cached_defs().await;
        self.persist_configs().await?;

        if let Some(secret_store) = store.as_deref() {
            for orphan in old_keys.difference(&new_keys) {
                if let Err(err) = secret_store.delete_secret(orphan).await {
                    tracing::warn!(
                        server = %name,
                        secret_key = %orphan,
                        error = %err,
                        "failed to clean up orphaned MCP secret key"
                    );
                }
            }
        }
        Ok(tools)
    }

    async fn existing_secret_keys(&self, name: &str) -> BTreeSet<String> {
        if let Some(keys) = self
            .servers
            .read()
            .await
            .get(name)
            .map(|e| e.persisted.secret_keys())
        {
            return keys;
        }
        self.inactive_persisted
            .read()
            .await
            .get(name)
            .map(PersistedMcpServerConfig::secret_keys)
            .unwrap_or_default()
    }

    pub async fn disconnect_server(&self, name: &str) -> bool {
        let removed_active = self.servers.write().await.remove(name);
        let removed_inactive = self.inactive_persisted.write().await.remove(name);
        let mut keys_to_delete = BTreeSet::new();
        if let Some(entry) = &removed_active {
            keys_to_delete.extend(entry.persisted.secret_keys());
        }
        if let Some(persisted) = &removed_inactive {
            keys_to_delete.extend(persisted.secret_keys());
        }
        let removed = removed_active.is_some() || removed_inactive.is_some();
        if removed {
            self.rebuild_cached_defs().await;
            // Persist updated disk file BEFORE deleting vault keys so a crash cannot resurrect
            // an entry pointing to already-deleted keys.
            if let Err(err) = self.persist_configs().await {
                tracing::warn!(server = %name, error = %err, "failed to persist mcp_servers.json after disconnect");
            }
            if !keys_to_delete.is_empty() {
                if let Some(secret_store) = self.current_secret_store() {
                    for key in &keys_to_delete {
                        if let Err(err) = secret_store.delete_secret(key).await {
                            tracing::warn!(
                                server = %name,
                                secret_key = %key,
                                error = %err,
                                "failed to delete vaulted MCP secret on disconnect"
                            );
                        }
                    }
                }
            }
        }
        removed
    }

    /// Close all live MCP transports and subprocesses in memory WITHOUT modifying
    /// `mcp_servers.json` or deleting vaulted secrets (for host shutdown / plugin unload).
    pub async fn shutdown_all(&self) {
        self.servers.write().await.clear();
        if let Ok(mut cache) = self.cached_defs.write() {
            cache.clear();
        }
        if let Ok(mut infos) = self.cached_tool_infos.write() {
            infos.clear();
        }
    }

    /// Reconnect an already-registered MCP server by re-hydrating its latest vaulted secrets
    /// and refreshing its tool definitions live.
    pub async fn reload_server(&self, name: &str) -> Result<Vec<McpToolInfo>, McpError> {
        let (persisted, ephemeral_config) = {
            let guard = self.servers.read().await;
            guard
                .get(name)
                .map(|entry| (entry.persisted.clone(), entry.ephemeral_config.clone()))
                .ok_or_else(|| McpError::UnknownServer(name.to_string()))?
        };
        let config = match ephemeral_config {
            Some(cfg) => cfg,
            None => {
                let store = self.current_secret_store();
                hydrate_persisted_config(&persisted, store.as_deref()).await?
            }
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
            if let Some(entry) = guard
                .get_mut(&name)
                .filter(|e| Arc::ptr_eq(&e.client, &client) && gen > e.last_synced_gen)
            {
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

    /// Tool definitions and stable fingerprints for callers using scoped grants.
    pub async fn bound_definitions(&self) -> CoreResult<Vec<(ToolDefinition, String)>> {
        let entries = self.servers.read().await;
        let mut tools = Vec::new();
        for (name, entry) in entries.iter() {
            if !entry.persisted.enabled
                || entry.client.tools_changed_generation() != entry.last_synced_gen
            {
                continue;
            }
            for info in &entry.tools {
                tools.push((
                    info.to_tool_definition(name),
                    binding(&entry.endpoint, info)?,
                ));
            }
        }
        Ok(tools)
    }

    /// Capture the checked client under the catalog lock, then release it
    /// before awaiting the remote request.
    pub async fn call_bound(&self, tool: &str, expected: &str, args: Value) -> CoreResult<Value> {
        let (server, raw_tool) = parse_namespaced_tool(tool)
            .ok_or_else(|| CoreError::ToolObservation("Invalid MCP tool name".into()))?;
        let client = {
            let guard = self.servers.read().await;
            let entry = guard
                .get(server)
                .filter(|e| e.persisted.enabled)
                .ok_or_else(|| CoreError::ToolObservation("MCP server unavailable".into()))?;
            let info = entry
                .tools
                .iter()
                .find(|info| info.name == raw_tool)
                .ok_or_else(|| CoreError::ToolObservation("MCP tool unavailable".into()))?;
            if binding(&entry.endpoint, info)? != expected
                || entry.last_synced_gen != entry.client.tools_changed_generation()
            {
                return Err(CoreError::ToolObservation(
                    "MCP tool changed after authorization".into(),
                ));
            }
            Arc::clone(&entry.client)
        };
        client
            .call_tool(raw_tool, args)
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))
    }

    /// Return redacted configs for all live servers (zero secrets exposed).
    pub async fn server_configs(&self) -> Vec<McpServerConfig> {
        self.servers
            .read()
            .await
            .values()
            .map(|e| e.persisted.redacted_config())
            .collect()
    }

    /// Return each registered server's redacted config alongside its active tool count.
    pub async fn server_summaries(&self) -> Vec<(McpServerConfig, usize)> {
        self.servers
            .read()
            .await
            .values()
            .map(|e| (e.persisted.redacted_config(), e.tools.len()))
            .collect()
    }

    /// Return all cached live MCP tool descriptors keyed by namespaced name (`mcp__{server}__{tool}`).
    pub fn tool_infos(&self) -> BTreeMap<String, McpToolInfo> {
        self.cached_tool_infos
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    async fn rebuild_cached_defs(&self) {
        let guard = self.servers.read().await;
        let mut defs = Vec::new();
        let mut infos = BTreeMap::new();
        for (server, entry) in guard.iter() {
            for t in &entry.tools {
                defs.push(t.to_tool_definition(server));
                infos.insert(t.namespaced_name(server), t.clone());
            }
        }
        if let Ok(mut cache) = self.cached_defs.write() {
            *cache = defs;
        }
        if let Ok(mut info_cache) = self.cached_tool_infos.write() {
            *info_cache = infos;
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

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        self.cached_tool_infos
            .read()
            .ok()
            .and_then(|g| g.get(name).map(McpToolInfo::risk_metadata))
            .unwrap_or_else(ToolRiskMetadata::fail_closed)
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.call_with_content(tool, input_json)
            .await
            .map(|r| r.output_json)
    }

    async fn call_with_content(&self, tool: &str, input_json: &str) -> CoreResult<ToolResult> {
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
        parse_mcp_call_result(&result)
    }
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod tests;
