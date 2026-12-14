//! Packaged zero-privilege `native_module` plugin registry and concrete Host
//! port adapters (`ScopedSecretPort`, `ScopedStoragePort`, `ScopedSandboxPort`).
//!
//! Architectural invariant: Every plugin registered here is a 100% zero-privilege
//! `ZeroPrivilegePlugin` compiled into the single binary strictly for zero-latency
//! shipping -- NONE have `protected: true`, NONE bypass `ScopedHostApi`, and ANY
//! can be disabled, unloaded, or replaced by a third-party plugin.

pub mod agent_runtime;
mod agent_runtime_auth;
mod agent_runtime_events;
mod agent_runtime_routes;
pub mod deliverables;
pub mod dev_workspace;
pub mod dev_workspace_auth;
mod dev_workspace_fs;
mod dev_workspace_registry;
mod dev_workspace_ws;
pub mod llm_and_tools;
pub mod llm_catalog_config_routes;
pub mod llm_catalog_dto;
pub mod llm_catalog_routes;
mod llm_network;
pub mod llm_secrets;
pub mod mcp_plugin;
mod memory_graph_tools;
pub mod memory_observability;
pub mod model_handle;
pub mod observability;
pub mod optional_adapters;
pub mod orchestration;
mod orchestration_schedules;
pub mod plan_todo;
mod plan_todo_events;
pub mod ptc_wasm_plugin;
pub mod sandbox_adapter;
pub mod scoped_subprocess;
pub mod skills_workflows;
pub mod subagent_team;
pub mod tools_workspace;
pub mod workflows;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::ports::{EmbeddingPort, GraphStore, MemoryRepository, VectorIndexPort};
use agistack_core::SandboxMode;
use agistack_harness::{HarnessRuntime, SchedulePersistencePort, StatePersistencePort};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_plugins::{PluginFactory, PluginManager, PluginToolsFactory};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{RuntimeError, RuntimeResult, ScopedSecretPort, ScopedStoragePort};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_storage_sqlite::SqliteStateStore;
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;
use serde_json::Value;

pub use self::llm_secrets::migrate_legacy_provider_keys_to_plugin_secrets;
pub use self::sandbox_adapter::{HostSandboxConfig, HostScopedSandboxAdapter};
use crate::storage_wiring::TenantMemoryResolver;

use self::agent_runtime::AgentRuntimeFactory;
use self::deliverables::DeliverablesFactory;
use self::dev_workspace::DevWorkspaceFactory;
use self::llm_and_tools::LlmRouterFactory;
use self::mcp_plugin::McpClientFactory;
use self::memory_observability::MemoryGraphFactory;
use self::observability::ObservabilityFactory;
use self::optional_adapters::{BrowserAdapterFactory, CuaAdapterFactory, LspFactory};
use self::orchestration::OrchestrationFactory;
use self::plan_todo::PlanTodoFactory;
use self::ptc_wasm_plugin::PtcWasmFactory;
use self::skills_workflows::SkillsRulesFactory;
use self::subagent_team::SubagentTeamFactory;
use self::tools_workspace::WorkspaceToolsFactory;
use self::workflows::WorkflowsFactory;

// ---------------------------------------------------------------------------
// Host Concrete Scoped Port Adapters
// ---------------------------------------------------------------------------

/// Bridges `ApplicationCredentialVault` into `ScopedSecretPort` with strict
/// `(tenant_id, plugin_id, key)` AES-256-GCM AAD namespace isolation.
pub struct VaultScopedSecretAdapter {
    vault: Arc<ApplicationCredentialVault>,
}

impl VaultScopedSecretAdapter {
    pub fn new(vault: Arc<ApplicationCredentialVault>) -> Self {
        Self { vault }
    }
}

#[async_trait]
impl ScopedSecretPort for VaultScopedSecretAdapter {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        self.vault
            .get_scoped(tenant_id, plugin_id, key)
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.vault
            .put_scoped(tenant_id, plugin_id, key, value)
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        self.vault
            .clear_scoped(tenant_id, plugin_id, key)
            .map(|()| true)
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }
}

/// Bridges `SqliteStateStore` into `ScopedStoragePort` using isolated
/// `kv:{tenant_id}:{plugin_id}:{key}` namespaces in `runtime_settings`.
pub struct SqliteScopedStorageAdapter {
    state_store: SqliteStateStore,
}

impl SqliteScopedStorageAdapter {
    pub fn new(state_store: SqliteStateStore) -> Self {
        Self { state_store }
    }

    fn key_ns(tenant_id: &str, plugin_id: &str, key: &str) -> String {
        format!("kv:{tenant_id}:{plugin_id}:{key}")
    }
}

#[async_trait]
impl ScopedStoragePort for SqliteScopedStorageAdapter {
    async fn get_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>> {
        let target = Self::key_ns(tenant_id, plugin_id, key);
        let row = self
            .state_store
            .get_setting_async(target)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(row.and_then(|r| serde_json::from_str(&r.value_json).ok()))
    }

    async fn set_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: Value,
    ) -> RuntimeResult<()> {
        let target = Self::key_ns(tenant_id, plugin_id, key);
        self.state_store
            .save_setting_async(
                target,
                value.to_string(),
                chrono::Utc::now().timestamp_millis(),
            )
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn delete_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        let target = Self::key_ns(tenant_id, plugin_id, key);
        self.state_store
            .delete_setting_async(target)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))
    }

    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>> {
        let base = format!("kv:{tenant_id}:{plugin_id}:");
        let ns_prefix = format!("{base}{prefix}");
        let rows = self
            .state_store
            .list_settings_prefix_async(ns_prefix)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(rows
            .into_iter()
            .filter_map(|r| r.namespace.strip_prefix(&base).map(str::to_string))
            .collect())
    }
}

// ---------------------------------------------------------------------------
// Packaged Plugin Registration (ZERO privileged handles!)
// ---------------------------------------------------------------------------

pub struct PackagedPluginsInput {
    pub runtime_profile: String,
    pub workspace_root: PathBuf,
    pub data_dir: PathBuf,
    pub harness: Arc<HarnessRuntime>,
    pub models_registry: Arc<ModelsDevRegistry>,
    pub ptc_runtime: Arc<WasmtimePtcRuntime>,
    pub memories: Arc<dyn MemoryRepository>,
    pub memory_resolver: Option<Arc<dyn TenantMemoryResolver>>,
    pub graph: Arc<dyn GraphStore>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub embedder: Option<Arc<dyn EmbeddingPort>>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub state_persistence: Arc<dyn StatePersistencePort>,
    pub schedule_persistence: Arc<dyn SchedulePersistencePort>,
    pub default_provider: String,
    pub default_model: String,
    pub default_base_url: String,
    pub default_permission_preset: String,
    pub default_sandbox_backend: String,
    pub default_sandbox_mode: SandboxMode,
    pub default_allow_network: bool,
    pub default_timeout_ms: u64,
    pub default_docker_image: String,
    pub enforce_docker_sandbox: bool,
    pub docker_hardening: DockerHardeningPolicy,
    pub initial_recent_workspaces: Vec<String>,
    pub initial_workspaces: BTreeMap<String, Vec<String>>,
}

/// Register all 18 packaged zero-privilege `native_module` plugin factories
/// into `PluginManager`. None are privileged or protected; `bootstrap_all`
/// activates ONLY the profile-selected (and user-enabled) subset.
pub fn register_all_packaged_plugins(manager: &Arc<PluginManager>, input: PackagedPluginsInput) {
    let active_roots = if input.runtime_profile.eq_ignore_ascii_case("cloud") {
        vec![dev_workspace_registry::canonicalize_or_keep(
            &input.workspace_root,
        )]
    } else {
        dev_workspace_registry::WorkspaceRegistryState::new(
            input.workspace_root.clone(),
            input.initial_recent_workspaces.clone(),
            input.initial_workspaces.clone(),
        )
        .active_roots()
    };
    if let [primary, extra @ ..] = active_roots.as_slice() {
        if !extra.is_empty() || input.harness.default_workspace_root().as_ref() != Some(primary) {
            input.harness.switch_workspace_roots(primary, extra);
        }
    }
    let mut memory_factory =
        MemoryGraphFactory::new(input.memories, input.graph, input.vectors, input.embedder);
    if let Some(resolver) = input.memory_resolver {
        memory_factory = memory_factory.with_memory_resolver(resolver);
    }

    let mut factories: Vec<Arc<dyn PluginFactory>> = vec![
        Arc::new(LlmRouterFactory::new(
            input.models_registry,
            input.image_resolver,
            input.default_provider,
            input.default_model,
            input.default_base_url,
        )),
        Arc::new(
            WorkspaceToolsFactory::new(
                input.workspace_root.clone(),
                input.default_sandbox_backend,
                input.default_sandbox_mode,
                input.default_allow_network,
                input.default_timeout_ms,
                input.default_docker_image,
            )
            .with_workspace_roots(active_roots.clone())
            .with_enforce_docker(input.enforce_docker_sandbox)
            .with_docker_hardening(input.docker_hardening),
        ),
        Arc::new(PtcWasmFactory::new(input.ptc_runtime)),
        Arc::new(AgentRuntimeFactory::new(
            input.harness,
            input.default_permission_preset,
        )),
        Arc::new(PlanTodoFactory::new(Some(Arc::clone(
            &input.state_persistence,
        )))),
        Arc::new(OrchestrationFactory::new(
            Some(Arc::clone(&input.state_persistence)),
            Some(input.schedule_persistence),
        )),
        Arc::new(SkillsRulesFactory::new_multi(active_roots.clone())),
        Arc::new(WorkflowsFactory::new_multi(
            active_roots.clone(),
            Some(Arc::clone(&input.state_persistence)),
        )),
        Arc::new(DeliverablesFactory::new_multi(
            active_roots,
            Some(input.state_persistence),
        )),
        Arc::new(SubagentTeamFactory),
        Arc::new(memory_factory),
        Arc::new(DevWorkspaceFactory::new(
            input.workspace_root.clone(),
            input.initial_recent_workspaces,
            input.initial_workspaces,
        )),
        Arc::new(McpClientFactory::new(
            input.data_dir.join("mcp_servers.json"),
        )),
        Arc::new(LspFactory::new(input.workspace_root)),
        Arc::new(BrowserAdapterFactory),
        Arc::new(CuaAdapterFactory),
        Arc::new(ObservabilityFactory),
    ];
    // Defense-in-depth: never register host-global plugin management tools in Cloud profile.
    if !input.runtime_profile.eq_ignore_ascii_case("cloud") {
        factories.push(Arc::new(PluginToolsFactory::new()));
    }

    for factory in factories {
        manager.register_native_plugin(factory);
    }
}

/// Read any previously saved settings from SQLite so first-boot migration into
/// per-plugin Schema v2 settings is lossless.
pub fn load_legacy_settings_map(state_store: &SqliteStateStore) -> BTreeMap<String, Value> {
    state_store
        .load_settings()
        .unwrap_or_default()
        .into_iter()
        .filter(|row| {
            !row.namespace
                .starts_with(agistack_harness::DURABLE_INBOX_KEY_PREFIX)
        })
        .filter_map(|row| {
            serde_json::from_str::<Value>(&row.value_json)
                .ok()
                .map(|v| (row.namespace, v))
        })
        .collect()
}

#[cfg(test)]
mod agent_runtime_tests;
#[cfg(test)]
mod agent_runtime_workspace_tests;
#[cfg(test)]
mod agent_runtime_ws_tests;
#[cfg(test)]
mod cloud_admin_gate_tests;
#[cfg(test)]
mod cloud_hardening_tests;
#[cfg(test)]
mod cross_plugin_tenant_tests;
#[cfg(test)]
mod m3a_llm_secrets_tests;
#[cfg(test)]
mod m3a_zero_priv_tests;
#[cfg(test)]
mod m3b_iter2_tests;
#[cfg(test)]
mod mcp_vault_secrets_tests;
#[cfg(test)]
mod plan_todo_dynamic_tests;
#[cfg(test)]
mod session_concurrency_tests;
#[cfg(test)]
mod session_delete_race_tests;
#[cfg(test)]
mod session_distill_plugin_cleanup_tests;
#[cfg(test)]
mod session_plugin_toctou_tests;
#[cfg(test)]
mod session_subagent_approval_race_tests;
#[cfg(test)]
mod session_wire_fork_race_tests;
#[cfg(test)]
mod ssrf_guard_tests;
#[cfg(test)]
mod ssrf_regression_tests;
#[cfg(test)]
mod subagent_team_e2e_tests;
#[cfg(test)]
mod test_support;

#[cfg(test)]
mod scoped_storage_adapter_tests {
    use super::*;
    use agistack_storage_sqlite::SqliteStore;
    use serde_json::json;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sqlite_scoped_storage_adapter_uses_indexed_kv_and_physical_deletes() {
        let dir = std::env::temp_dir().join(format!("agistack-scoped-kv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SqliteStore::open(&dir.join("scoped_kv.db")).unwrap();
        let adapter = SqliteScopedStorageAdapter::new(store.state());

        adapter
            .set_value("tenant_a", "plug_1", "k_b", json!({"n": 2}))
            .await
            .unwrap();
        adapter
            .set_value("tenant_a", "plug_1", "k_a", json!(null))
            .await
            .unwrap();
        adapter
            .set_value("tenant_a", "plug_1", "K_a", json!("upper"))
            .await
            .unwrap();
        adapter
            .set_value("tenant_a", "plugX1", "k_b", json!("cross_plugin"))
            .await
            .unwrap();
        adapter
            .set_value("tenant_b", "plug_1", "k_b", json!("cross_tenant"))
            .await
            .unwrap();

        assert_eq!(
            adapter
                .get_value("tenant_a", "plug_1", "k_b")
                .await
                .unwrap(),
            Some(json!({"n": 2}))
        );
        assert_eq!(
            adapter
                .get_value("tenant_a", "plug_1", "k_a")
                .await
                .unwrap(),
            Some(Value::Null)
        );
        assert_eq!(
            adapter.list_keys("tenant_a", "plug_1", "k_").await.unwrap(),
            vec!["k_a".to_string(), "k_b".to_string()]
        );
        assert_eq!(
            adapter.list_keys("tenant_a", "plug_1", "K_").await.unwrap(),
            vec!["K_a".to_string()]
        );

        assert!(adapter
            .delete_value("tenant_a", "plug_1", "k_b")
            .await
            .unwrap());
        assert!(!adapter
            .delete_value("tenant_a", "plug_1", "k_b")
            .await
            .unwrap());
        assert_eq!(
            adapter
                .get_value("tenant_a", "plug_1", "k_b")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            adapter.list_keys("tenant_a", "plug_1", "k_").await.unwrap(),
            vec!["k_a".to_string()]
        );
        drop(adapter);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
