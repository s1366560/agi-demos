//! Overlapping signed revisions must share the same physical helper, input
//! ownership, grants and handles. The observer and policy belong to a revision.
use super::*;
use agistack_adapters_cua::CuaSessionState;

#[derive(Clone, Default)]
pub(super) struct Desktop(Arc<tokio::sync::Mutex<Option<Mount>>>);

struct Mount {
    helper: String,
    client: Option<Arc<CuaClient>>,
    registry: Arc<CuaProviderRegistry>,
    permissions: Arc<CuaPermissionStore>,
    sessions: Arc<CuaSessionState>,
    users: usize,
}

impl Mount {
    fn open(plugin: &CuaPlugin, helper: String, settings: &Value) -> RuntimeResult<Self> {
        let (permissions, first_setup) = match &plugin.permissions_path {
            Some(path) => {
                let exists = path.try_exists().map_err(|e| {
                    RuntimeError::Other(format!("cannot check Computer Use permissions: {e}"))
                })?;
                (Arc::new(CuaPermissionStore::open(path)), !exists)
            }
            None => (Arc::new(CuaPermissionStore::in_memory()), true),
        };
        if first_setup {
            let blocked = settings
                .get("system_input_blocked")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            permissions
                .set_system_input_blocked(blocked)
                .map_err(RuntimeError::Other)?;
        }
        let registry = Arc::new(CuaProviderRegistry::new());
        let mut client = None;
        let provider: Arc<dyn CuaProvider> = if let Some(p) = &plugin.override_provider {
            Arc::clone(p)
        } else {
            let mut builder = CuaClient::builder();
            if !helper.is_empty() {
                builder = builder.helper_path(PathBuf::from(&helper));
            }
            if let Some(arbiter) = &plugin.hardware_arbiter {
                builder = builder.hardware_arbiter(Arc::clone(arbiter));
            }
            let connection = Arc::new(builder.build());
            client = Some(Arc::clone(&connection));
            Arc::new(HelperCuaProvider::new(
                connection,
                (!helper.is_empty()).then(|| helper.clone()),
            ))
        };
        registry
            .register(provider.provider_name().to_owned(), provider)
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(Self {
            helper,
            client,
            registry,
            permissions,
            sessions: Arc::new(CuaSessionState::new()),
            users: 0,
        })
    }
}

impl Desktop {
    pub(super) async fn active_client(&self) -> Option<Arc<CuaClient>> {
        self.0
            .lock()
            .await
            .as_ref()
            .and_then(|mount| mount.client.clone())
    }

    pub(super) async fn acquire(
        &self,
        plugin: &CuaPlugin,
        host: &ScopedHostApi,
        helper: String,
        settings: &Value,
    ) -> RuntimeResult<DshCuaEngine> {
        let mut slot = self.0.lock().await;
        let active = match slot.as_mut() {
            Some(mount) if mount.helper != helper => {
                return Err(RuntimeError::Other(
                    "Disable Computer Use before changing the native helper".into(),
                ));
            }
            Some(mount) => mount,
            None => slot.insert(Mount::open(plugin, helper, settings)?),
        };
        let mut engine = DshCuaEngine::new(
            Arc::clone(&active.registry),
            Arc::clone(&active.permissions),
            active.helper.clone(),
        );
        engine.sessions = Arc::clone(&active.sessions);
        active.users += 1;
        let shared = self.clone();
        host.on_dispose_async(move || async move { shared.release().await });
        Ok(engine)
    }

    async fn release(&self) {
        // Admission waits for the old helper to release held input on last
        // unload. No operation takes this lifecycle lock.
        let mut slot = self.0.lock().await;
        let Some(active) = slot.as_mut() else { return };
        active.users -= 1;
        if active.users == 0 {
            if let Some(client) = slot.take().and_then(|mount| mount.client) {
                client.begin_shutdown();
                client.stop_all_sessions("plugin unloaded").await;
                client.shutdown().await;
            }
        }
    }
}
