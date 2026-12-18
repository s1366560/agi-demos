//! Ephemeral MCP connections leased by plugin activations. Neither their
//! credentials nor their commands are saved as user-managed MCP servers.
use super::*;

fn name_in_use() -> McpError {
    McpError::Rpc {
        code: -32602,
        message: "MCP server name in use by another registration".into(),
    }
}

impl McpManager {
    pub async fn reserves_server_name(&self, name: &str) -> bool {
        self.check_available(name).await.is_err()
    }

    pub(super) async fn reject_sidecar(&self, name: &str) -> Result<(), McpError> {
        if self
            .servers
            .read()
            .await
            .get(name)
            .is_some_and(|e| !e.sidecar_owners.is_empty())
        {
            return Err(name_in_use());
        }
        Ok(())
    }

    async fn check_available(&self, name: &str) -> Result<(), McpError> {
        if self.servers.read().await.contains_key(name)
            || self.inactive_persisted.read().await.contains_key(name)
        {
            return Err(name_in_use());
        }
        Ok(())
    }

    pub async fn connect_sidecar(
        &self,
        owner: &str,
        config: McpServerConfig,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        self.connect_verified_sidecar(owner, config, None).await
    }

    pub async fn connect_verified_sidecar(
        &self,
        owner: &str,
        config: McpServerConfig,
        expected: Option<&str>,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        self.check_available(&config.name).await?;
        let (persisted, _) = plan_scrubbed_config(&config)?;
        let client = match (expected, &config.transport) {
            (None, _) => self.connect_transport(&config).await?,
            (
                Some(hash),
                McpTransportConfig::Stdio {
                    command,
                    args,
                    env,
                    cwd,
                },
            ) => ConnectedTransport::Stdio(
                StdioMcpClient::connect_verified(
                    command,
                    args,
                    env,
                    cwd.as_deref(),
                    config.call_timeout_ms,
                    Some(hash),
                )
                .await?,
            ),
            _ => return Err(McpError::Disconnected("sidecar requires stdio".into())),
        };
        let tools = client.list_tools().await?;
        let entry = ServerEntry {
            registration: NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed),
            sidecar_owners: BTreeSet::from([owner.to_owned()]),
            endpoint: match expected {
                Some(hash) => {
                    Sha256::digest(serde_json::to_vec(&(endpoint_digest(&config)?, hash))?).into()
                }
                None => endpoint_digest(&config)?,
            },
            persisted,
            ephemeral_config: None,
            last_synced_gen: client.tools_changed_generation(),
            client: Arc::new(client),
            tools: tools.clone(),
        };
        let _registration = self.registration_lock.lock().await;
        self.check_available(&config.name).await?;
        if !entry.ready() {
            return Err(McpError::Disconnected("MCP sidecar unavailable".into()));
        }
        self.servers.write().await.insert(config.name, entry);
        self.rebuild_cached_defs().await;
        Ok(tools)
    }

    /// A live upgrade can reuse an initialized transport only when the
    /// resolved endpoint (including credentials, arguments and cwd) matches.
    /// The original lease stays valid until commit or candidate rollback.
    pub async fn connect_replacement_sidecar(
        &self,
        owner: &str,
        config: McpServerConfig,
    ) -> Result<Vec<McpToolInfo>, McpError> {
        let (plugin, _) = owner.rsplit_once(':').ok_or_else(name_in_use)?;
        let endpoint = endpoint_digest(&config)?;
        let (registration, previous, client) = {
            let active = self.servers.read().await;
            let Some(entry) = active.get(&config.name) else {
                drop(active);
                return self.connect_sidecar(owner, config).await;
            };
            let previous = entry.sidecar_owners.first().ok_or_else(name_in_use)?;
            if entry.sidecar_owners.len() != 1
                || previous == owner
                || previous.rsplit_once(':').map(|(id, _)| id) != Some(plugin)
                || entry.endpoint != endpoint
            {
                return Err(name_in_use());
            }
            (
                entry.registration,
                previous.clone(),
                Arc::clone(&entry.client),
            )
        };

        // Do not hold the catalog lock while probing a live server. A
        // workspace switch or another activation may have replaced it.
        let tools = tokio::time::timeout(std::time::Duration::from_secs(3), client.list_tools())
            .await
            .map_err(|_| McpError::TimedOut(3_000))??;
        let mut active = self.servers.write().await;
        let entry = active.get_mut(&config.name).ok_or_else(name_in_use)?;
        if entry.registration != registration
            || entry.sidecar_owners.len() != 1
            || !entry.sidecar_owners.contains(&previous)
        {
            return Err(name_in_use());
        }
        if !entry.ready() || entry.tools != tools {
            return Err(McpError::Disconnected(
                "MCP sidecar capabilities unavailable or changed".into(),
            ));
        }
        entry.sidecar_owners.insert(owner.to_owned());
        Ok(tools)
    }

    pub async fn disconnect_sidecar(&self, owner: &str, name: &str) -> bool {
        let mut active = self.servers.write().await;
        let Some(entry) = active.get_mut(name) else {
            return false;
        };
        if !entry.sidecar_owners.remove(owner) {
            return false;
        }
        if !entry.sidecar_owners.is_empty() {
            return true;
        }
        active.remove(name);
        drop(active);
        self.rebuild_cached_defs().await;
        true
    }

    pub async fn sidecar_status(&self, owner: &str, name: &str) -> Option<usize> {
        let (client, count) = {
            let active = self.servers.read().await;
            let entry = active
                .get(name)
                .filter(|e| e.sidecar_owners.contains(owner))?;
            (Arc::clone(&entry.client), entry.tools.len())
        };
        match client.as_ref() {
            ConnectedTransport::Stdio(c) => c.is_connected().then_some(count),
            ConnectedTransport::Ws(c) => c.is_connected().then_some(count),
            ConnectedTransport::Http(c) => {
                tokio::time::timeout(std::time::Duration::from_secs(3), c.list_tools())
                    .await
                    .ok()?
                    .ok()
                    .map(|tools| tools.len())
            }
        }
    }
}
