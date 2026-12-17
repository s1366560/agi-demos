//! Ephemeral MCP connections tied to one plugin activation. Neither their
//! credentials nor their commands are saved as user-managed MCP servers.
use super::*;

fn name_in_use() -> McpError {
    McpError::Rpc {
        code: -32602,
        message: "MCP server name in use by another registration".into(),
    }
}

impl McpManager {
    pub(super) async fn reject_sidecar(&self, name: &str) -> Result<(), McpError> {
        if self
            .servers
            .read()
            .await
            .get(name)
            .is_some_and(|e| e.sidecar_owner.is_some())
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
        self.check_available(&config.name).await?;
        let (persisted, _) = plan_scrubbed_config(&config)?;
        let client = self.connect_transport(&config).await?;
        let tools = client.list_tools().await?;
        let entry = ServerEntry {
            registration: self.next_registration.fetch_add(1, Ordering::Relaxed),
            sidecar_owner: Some(owner.to_owned()),
            endpoint: endpoint_digest(&config)?,
            persisted,
            ephemeral_config: None,
            last_synced_gen: client.tools_changed_generation(),
            client: Arc::new(client),
            tools: tools.clone(),
        };
        let _registration = self.registration_lock.lock().await;
        self.check_available(&config.name).await?;
        self.servers.write().await.insert(config.name, entry);
        self.rebuild_cached_defs().await;
        Ok(tools)
    }

    pub async fn disconnect_sidecar(&self, owner: &str, name: &str) -> bool {
        let mut active = self.servers.write().await;
        if active
            .get(name)
            .and_then(|entry| entry.sidecar_owner.as_deref())
            != Some(owner)
        {
            return false;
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
                .filter(|e| e.sidecar_owner.as_deref() == Some(owner))?;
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
