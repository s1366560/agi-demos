//! Shared `#[cfg(test)]` helpers for `apps/host/src/plugins/*_tests.rs`.

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_runtime::PluginFactory;
use agistack_runtime::{
    PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;

use agistack_llm_router::LLM_PLUGIN_ID;
use agistack_llm_router_contracts::BoundModelHandle;

/// Lightweight test factory providing optional `capability:llm` in unit tests
/// without clobbering custom mock models wired into `HarnessRuntime`.
pub(crate) struct TestLlmCapabilityFactory {
    bound_model: Option<Arc<dyn SurfaceModelPort>>,
}

impl TestLlmCapabilityFactory {
    /// Satisfy `capability:llm` without overwriting the `HarnessRuntime` mock model.
    pub(crate) fn passthrough() -> Arc<dyn PluginFactory> {
        Arc::new(Self { bound_model: None })
    }
}

struct TestLlmCapabilityPlugin {
    bound_model: Option<Arc<dyn SurfaceModelPort>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for TestLlmCapabilityPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            LLM_PLUGIN_ID,
            "Test LLM Capability",
            "0.2.0",
            PluginRuntimeKind::NativeModule,
        );
        m.provides = vec!["capability:llm".into()];
        m.permissions.required = vec!["llm:bind".into()];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        if let Some(port) = &self.bound_model {
            host.model_bind(
                "local",
                "test-model",
                false,
                None,
                Arc::new(BoundModelHandle(Arc::clone(port))),
            )?;
        }
        Ok(())
    }
}

impl PluginFactory for TestLlmCapabilityFactory {
    fn manifest(&self) -> PluginManifestV2 {
        TestLlmCapabilityPlugin { bound_model: None }.manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(TestLlmCapabilityPlugin {
            bound_model: self.bound_model.clone(),
        })
    }
}

/// Boot the real profile's packaged factories offline, using SQLite for local test state.
pub(super) async fn boot_packaged_profile(
    profile: crate::cli::HostProfile,
    dir: &std::path::Path,
) -> Arc<agistack_plugins::PluginManager> {
    boot_packaged_profile_inner(profile, dir, false).await
}

/// Boot the real profile with `AgentRuntimeFactory` registered for legacy
/// in-host agent lifecycle and delegation tests.
pub(super) async fn boot_packaged_profile_with_agent(
    profile: crate::cli::HostProfile,
    dir: &std::path::Path,
) -> Arc<agistack_plugins::PluginManager> {
    boot_packaged_profile_inner(profile, dir, true).await
}

async fn boot_packaged_profile_inner(
    profile: crate::cli::HostProfile,
    dir: &std::path::Path,
    with_agent: bool,
) -> Arc<agistack_plugins::PluginManager> {
    use crate::cli::HostProfile;
    use agistack_core::SandboxMode;
    use agistack_harness::{HarnessConfig, HarnessRuntime};
    use agistack_llm::ModelsDevRegistry;
    use agistack_plugins::PluginManager;
    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::HostKernel;
    use agistack_storage_sqlite::SqliteStore;

    use crate::adapters::SqliteScopedStorageAdapter;
    use crate::mock_model::LocalEchoModel;

    use crate::wiring::{load_runtime_profile, SqliteScheduleAdapter, SqliteStateAdapter};

    let ws = dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();
    let kernel = HostKernel::new(profile.as_str());
    kernel.events().set_emit_spawner(|f| {
        tokio::spawn(f);
    });
    kernel.attach_journal_port(Arc::new(sqlite.journal()));
    kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(sqlite.state())));
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .with_durable_inbox(Arc::new(crate::wiring::SqliteDurableInboxAdapter(
        sqlite.state(),
    )))
    .into_arc();

    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new(profile.as_str(), dir, kernel.clone(), ptc.clone());
    crate::session_document::register(&pm, Arc::new(sqlite.plugin_documents()), None).unwrap();
    agistack_guest_adapters::Resources {
        runtime_profile: profile.as_str().to_string(),
        workspace_root: ws,
        data_dir: dir.to_path_buf(),
        desktop_arbiter: None,
        harness: Arc::clone(&harness),
        models_registry: Arc::new(ModelsDevRegistry::new(None, None)),
        ptc_runtime: ptc,
        memories: Arc::new(sqlite.memories()),
        memory_resolver: None,
        graph: Arc::new(sqlite.graph()),
        vectors: None,
        embedder: None,
        image_resolver: None,
        legacy_plans: crate::session_document::legacy_document(
            Arc::new(sqlite.plugin_documents()),
            "plans",
        ),
        legacy_todos: crate::session_document::legacy_document(
            Arc::new(sqlite.plugin_documents()),
            "todos",
        ),
        session_documents: None,
        state_persistence: Arc::new(SqliteStateAdapter(sqlite.state())),
        schedule_ledger: Arc::new(crate::wiring::schedule::ScheduleJournal::new(
            Arc::new(sqlite.journal()),
            harness.session_project_id().to_owned(),
        )),
        schedule_persistence: Arc::new(SqliteScheduleAdapter(sqlite.schedules())),
        tunnel_relay: None,
        default_provider: "local".to_string(),
        default_model: "echo".to_string(),
        default_base_url: String::new(),
        default_permission_preset: "full_access".to_string(),
        default_sandbox_backend: if profile == HostProfile::Cloud {
            "docker"
        } else {
            "local"
        }
        .to_string(),
        default_sandbox_mode: SandboxMode::WorkspaceWrite,
        default_allow_network: false,
        default_timeout_ms: 30_000,
        default_docker_image: "agistack/execd:latest".to_string(),
        enforce_docker_sandbox: profile == HostProfile::Cloud,
        docker_hardening: agistack_sandbox_docker::DockerHardeningPolicy::default(),
    }
    .bind(pm.kernel())
    .unwrap();

    if let Ok(mut config) = pm.get_plugin_config(LLM_PLUGIN_ID).await {
        if config["auto_sync_catalog"] != false {
            config["auto_sync_catalog"] = serde_json::json!(false);
            pm.update_plugin_config(LLM_PLUGIN_ID, config)
                .await
                .unwrap();
        }
    }
    let mut cfg_plugins = load_runtime_profile(profile).unwrap().plugins;
    if with_agent {
        pm.register_native_plugin(Arc::new(
            crate::plugins::agent_runtime::AgentRuntimeFactory::new(
                harness,
                "full_access".to_string(),
            ),
        ));
        cfg_plugins.push("agistack.agent-runtime".to_string());
    }
    pm.bootstrap_all(&cfg_plugins).await;
    pm
}
