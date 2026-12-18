//! One configuration writer per manager. The caller holds registration_lock
//! across the durable change and replacement of the in-memory connection.
use super::*;

impl McpManager {
    /// Replacement preparation cannot migrate secrets or write the shared file.
    /// A credential from one endpoint must never be used to probe another.
    pub async fn replacement_configs(
        &self,
        previous: &Self,
    ) -> Result<Vec<McpServerConfig>, McpError> {
        let path = self
            .current_config_path()
            .ok_or_else(|| McpError::SecretStore("missing config path".into()))?;
        let entries: Vec<DiskMcpServerConfig> = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e.into()),
        };
        let store = self.current_secret_store();
        let expected = previous.durable_settings().await;
        if entries.len() != expected.len() {
            return Err(McpError::Disconnected("MCP registrations changed".into()));
        }
        let mut staged = BTreeMap::new();
        let mut configs = vec![];
        for item in entries {
            let (saved, legacy) = migrate_disk_entry(item, None).await?;
            let approved = expected
                .get(&saved.name)
                .ok_or_else(|| McpError::Disconnected("unapproved MCP server".into()))?;
            if legacy
                || serde_json::to_vec(approved)? != serde_json::to_vec(&saved)?
                || staged.insert(saved.name.clone(), saved.clone()).is_some()
            {
                return Err(McpError::SecretStore(
                    "uncommitted MCP configuration".into(),
                ));
            }
            if !saved.enabled {
                continue;
            }
            let config = hydrate_persisted_config(&saved, store.as_deref()).await?;
            let digest = endpoint_digest(&config)?;
            if previous
                .servers
                .read()
                .await
                .get(&config.name)
                .is_some_and(|e| e.endpoint != digest)
            {
                return Err(McpError::Disconnected("MCP endpoint changed".into()));
            }
            configs.push(config);
        }
        *self.inactive_persisted.write().await = staged;
        Ok(configs)
    }

    async fn durable_settings(&self) -> BTreeMap<String, PersistedMcpServerConfig> {
        let mut combined: BTreeMap<String, PersistedMcpServerConfig> = {
            let inactive = self.inactive_persisted.read().await;
            inactive.clone()
        };
        {
            let active = self.servers.read().await;
            for (name, entry) in active.iter() {
                if entry.sidecar_owners.is_empty() {
                    combined.insert(name.clone(), entry.persisted.clone());
                }
            }
        }
        combined
    }

    pub(super) async fn existing_secret_keys(&self, name: &str) -> BTreeSet<String> {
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

    pub(super) async fn commit_settings(
        &self,
        name: &str,
        selection: Option<&PersistedMcpServerConfig>,
        secrets: &[(String, String)],
    ) -> Result<(), McpError> {
        let _persist_guard = self.persist_lock.lock().await;
        let update = if let Some(path) = self.current_config_path() {
            if self.has_unmigrated_legacy.load(Ordering::SeqCst) {
                return Err(McpError::SecretStore(
                    "cannot replace unmigrated MCP settings".into(),
                ));
            }
            let mut settings = self.durable_settings().await;
            if let Some(selection) = selection {
                settings.insert(name.into(), selection.clone());
            } else {
                settings.remove(name);
            }
            let values: Vec<_> = settings.into_values().collect();
            Some((path, serde_json::to_vec_pretty(&values)?))
        } else {
            None
        };
        let store = self.current_secret_store();
        let mut before = vec![];
        if let Some(store) = store.as_deref() {
            for (key, _) in secrets {
                before.push((key, store.get_secret(key).await?));
            }
        }
        let mut applied = 0;
        let commit = async {
            if let Some(store) = store.as_deref() {
                for (key, value) in secrets {
                    store.set_secret(key, value).await?;
                    applied += 1;
                }
            }
            if let Some((path, bytes)) = update {
                write_private_atomic(&path, &bytes)?;
            }
            Ok(())
        }
        .await;
        if commit.is_err() {
            if let Some(store) = store.as_deref() {
                for (key, prior) in before.into_iter().take(applied).rev() {
                    match prior {
                        Some(value) => store.set_secret(key, &value).await?,
                        None => {
                            store.delete_secret(key).await?;
                        }
                    }
                }
            }
        }
        commit
    }

    pub async fn disconnect_server(&self, name: &str) -> bool {
        self.try_disconnect_server(name).await.unwrap_or(false)
    }

    pub async fn try_disconnect_server(&self, name: &str) -> Result<bool, McpError> {
        let _registration = self.registration_lock.lock().await;
        self.reject_sidecar(name).await?;
        if !self.reserves_server_name(name).await {
            return Ok(false);
        }
        let keys = self.existing_secret_keys(name).await;
        self.commit_settings(name, None, &[]).await?;
        self.servers.write().await.remove(name);
        self.inactive_persisted.write().await.remove(name);
        self.rebuild_cached_defs().await;
        if let Some(store) = self.current_secret_store() {
            for key in keys {
                if store.delete_secret(&key).await.is_err() {
                    tracing::warn!(server=%name,"failed to remove an unused MCP credential");
                }
            }
        }
        Ok(true)
    }
}
