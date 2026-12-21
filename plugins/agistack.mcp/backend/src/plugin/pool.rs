//! The factory shares only writer admission, device serialization and a weak
//! reference for preparing a successor. Each MCP activation owns its clients.
use super::*;
use agistack_plugin_sdk::native::management::McpSidecarRequest;
use std::{
    collections::BTreeMap,
    sync::{Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

#[derive(Default)]
pub(super) struct Shared {
    pub writer: Arc<AsyncMutex<()>>,
    current: Mutex<Weak<Instance>>,
    pub device: Arc<AsyncMutex<()>>,
}

pub(super) struct Instance {
    pub managed: Arc<McpManager>,
    pub shared: Arc<Shared>,
    pub registration: AsyncMutex<()>,
    // A retained task may keep an earlier workspace connection alive after a
    // refresh. Its weak identity is never used as an authorization grant.
    peers: Mutex<BTreeMap<(String, u64), Arc<Peer>>>,
    tasks: Mutex<Vec<Weak<Snapshot>>>,
}

pub(super) struct Peer {
    pub activation: u64,
    pub lease: McpSidecarRequest,
    pub manager: Arc<McpManager>,
    pub device_id: Option<String>,
    pub signed: bool,
    pub isolated_chrome: bool,
}

struct Snapshot {
    matches: Box<dyn Fn(&ScopedHostApi) -> bool + Send + Sync>,
    peers: Vec<Arc<Peer>>,
}

impl Peer {
    pub fn selected(&self, host: &ScopedHostApi) -> bool {
        host.execution_activation(&self.lease.plugin_id) == Some(self.activation)
    }
}

impl Instance {
    pub fn new(config_file: PathBuf, shared: Arc<Shared>) -> Arc<Self> {
        Arc::new(Self {
            managed: Arc::new(McpManager::new().with_config_file(config_file)),
            shared,
            registration: AsyncMutex::default(),
            peers: Mutex::default(),
            tasks: Mutex::default(),
        })
    }

    pub async fn enter_writer(
        &self,
        host: &ScopedHostApi,
    ) -> Result<OwnedMutexGuard<()>, PluginHttpResponse> {
        let permit = self.shared.writer.clone().lock_owned().await;
        if !host.is_current() {
            return Err(PluginHttpResponse::error(
                409,
                "MCP configuration changed owner",
            ));
        }
        Ok(permit)
    }

    pub fn reserved(&self, name: &str) -> bool {
        self.peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .any(|p| p.lease.name == name)
    }

    pub fn all(&self) -> Vec<Arc<Peer>> {
        self.peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub fn install(self: &Arc<Self>, host: &ScopedHostApi, peer: Peer) -> RuntimeResult<()> {
        let key = (peer.lease.name.clone(), peer.activation);
        // Repeated workspace changes share a disposal hook. The activation
        // key, not a server name or the latest execution, controls its scope.
        if !self
            .peers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&key)
        {
            let weak = Arc::downgrade(self);
            let cleanup_key = key.clone();
            host.on_activation_dispose(&peer.lease.plugin_id, peer.activation, move || {
                if let Some(instance) = weak.upgrade() {
                    instance
                        .peers
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&cleanup_key);
                }
            })?;
        }
        let token = Arc::new(peer);
        let mut peers = self.peers.lock().unwrap_or_else(|p| p.into_inner());
        if !token.selected(host) {
            return Err(RuntimeError::Other(
                "MCP owner retired while connecting".into(),
            ));
        }
        peers.insert(key, token);
        Ok(())
    }

    pub fn remove(&self, lease: &McpSidecarRequest, activation: u64) -> bool {
        let mut peers = self.peers.lock().unwrap_or_else(|p| p.into_inner());
        let key = (lease.name.clone(), activation);
        if peers.get(&key).is_some_and(|p| {
            p.lease.plugin_id == lease.plugin_id && p.lease.instance_id == lease.instance_id
        }) {
            peers.remove(&key);
            return true;
        }
        false
    }

    pub fn selected(&self, host: &ScopedHostApi) -> Vec<Arc<Peer>> {
        self.all()
            .into_iter()
            .filter(|p| p.selected(host))
            .collect()
    }

    pub fn for_task(&self, host: &ScopedHostApi) -> RuntimeResult<Vec<Arc<Peer>>> {
        let Some(id) = host.execution_identity() else {
            return Ok(self.selected(host));
        };
        let mut tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.retain(|item| item.strong_count() != 0);
        if let Some(view) = tasks
            .iter()
            .filter_map(Weak::upgrade)
            .find(|s| (s.matches)(host))
        {
            return Ok(view
                .peers
                .iter()
                .filter(|p| p.selected(host))
                .cloned()
                .collect());
        }
        let peers = self.selected(host);
        let view = Arc::new(Snapshot {
            peers: peers.clone(),
            matches: Box::new(move |h| h.same_execution(&id)),
        });
        tasks.push(Arc::downgrade(&view));
        host.on_execution_end(move || drop(view))?;
        Ok(peers)
    }

    pub async fn prepare(
        self: &Arc<Self>,
        host: &ScopedHostApi,
        is_cloud: bool,
    ) -> RuntimeResult<()> {
        let writer = self.shared.writer.clone().lock_owned().await;
        let previous = self
            .shared
            .current
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .upgrade();
        let first = previous.is_none();
        if let Some(previous) = previous {
            let configs = self
                .managed
                .replacement_configs(&previous.managed)
                .await
                .map_err(|_| RuntimeError::Other("cannot restore MCP configurations".into()))?;
            for config in configs {
                if is_cloud && matches!(config.transport, McpTransportConfig::Stdio { .. }) {
                    continue;
                }
                let name = config.name.clone();
                if self.managed.connect_persisted_server(config).await.is_err()
                    && previous
                        .managed
                        .server_configs()
                        .await
                        .iter()
                        .any(|e| e.name == name)
                {
                    return Err(RuntimeError::Other(
                        "MCP server could not be handed over".into(),
                    ));
                }
            }
            for peer in previous.selected(host) {
                if sidecars::connect(host, self, peer.lease.clone(), is_cloud).await? == 0 {
                    return Err(RuntimeError::Other("lost MCP sidecar tools".into()));
                }
            }
        }
        let instance = self.clone();
        host.on_published(move || async move {
            *instance
                .shared
                .current
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Arc::downgrade(&instance);
            // Only the live first installation can migrate legacy plaintext
            // settings. Replacements use a strictly read-only prepare path.
            if first {
                if let Ok(configs) = instance.managed.load_persisted_configs().await {
                    for cfg in configs {
                        if !cfg.enabled
                            || instance.reserved(&cfg.name)
                            || (is_cloud
                                && matches!(cfg.transport, McpTransportConfig::Stdio { .. }))
                        {
                            continue;
                        }
                        if instance
                            .managed
                            .connect_persisted_server(cfg)
                            .await
                            .is_err()
                        {
                            tracing::warn!("MCP server unavailable during bootstrap");
                        }
                    }
                } else {
                    tracing::warn!("MCP configuration unavailable during bootstrap");
                }
            }
            drop(writer);
        })?;
        let instance = self.clone();
        host.on_dispose_async(move || async move {
            {
                let mut current = instance
                    .shared
                    .current
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if current.ptr_eq(&Arc::downgrade(&instance)) {
                    *current = Weak::new();
                }
            }
            instance
                .peers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            instance.managed.shutdown_all().await;
        });
        Ok(())
    }
}
