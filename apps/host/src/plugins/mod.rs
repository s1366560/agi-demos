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
pub mod deliverables_team;
pub mod dev_workspace;
pub mod dev_workspace_auth;
mod dev_workspace_fs;
pub mod llm_and_tools;
pub mod llm_catalog_dto;
pub mod llm_catalog_routes;
pub mod mcp_plugin;
pub mod memory_observability;
pub mod observability;
pub mod optional_adapters;
pub mod orchestration;
mod orchestration_schedules;
pub mod plan_todo;
mod plan_todo_events;
pub mod skills_workflows;
pub mod tools_workspace;
pub mod workflows;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agistack_api::state::HostWsRegistry;
use agistack_core::ports::{EmbeddingPort, GraphStore, MemoryRepository, VectorIndexPort};
use agistack_harness::{HarnessRuntime, SchedulePersistencePort, StatePersistencePort};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_plugins::{PluginFactory, PluginManager, PluginToolsFactory};
use agistack_runtime::{
    PrincipalContext, RuntimeError, RuntimeResult, SandboxExecRequest, SandboxExecResult,
    ScopedSandboxPort, ScopedSecretPort, ScopedStoragePort,
};
use agistack_sandbox_local::{LocalSandboxRunner, SandboxPolicy};
use agistack_storage_sqlite::SqliteStateStore;
use agistack_tools_builtin::BuiltinToolsHost;
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;
use serde_json::Value;

use self::agent_runtime::AgentRuntimeFactory;
use self::deliverables_team::{DeliverablesFactory, SubagentTeamFactory};
use self::dev_workspace::DevWorkspaceFactory;
use self::llm_and_tools::{LlmRouterFactory, SharedModelSlot};
use self::mcp_plugin::McpClientFactory;
use self::memory_observability::MemoryGraphFactory;
use self::observability::ObservabilityFactory;
use self::optional_adapters::{BrowserAdapterFactory, CuaAdapterFactory, LspFactory};
use self::orchestration::OrchestrationFactory;
use self::plan_todo::PlanTodoFactory;
use self::skills_workflows::SkillsRulesFactory;
use self::tools_workspace::{PtcWasmFactory, WorkspaceToolsFactory};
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

/// Bridges `agistack_sandbox_local::LocalSandboxRunner` into `ScopedSandboxPort`.
pub struct LocalScopedSandboxAdapter {
    workspace_root: PathBuf,
}

impl LocalScopedSandboxAdapter {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self { workspace_root }
    }
}

#[async_trait]
impl ScopedSandboxPort for LocalScopedSandboxAdapter {
    async fn exec(
        &self,
        _principal: &PrincipalContext,
        _plugin_id: &str,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult> {
        let mut policy = SandboxPolicy::for_workspace(&self.workspace_root);
        policy.allow_network = request.allow_network;
        if let Some(ms) = request.timeout_ms {
            policy.timeout_ms = ms.clamp(500, 300_000);
        }
        let runner =
            LocalSandboxRunner::new(policy).map_err(|e| RuntimeError::Other(e.to_string()))?;
        let cwd_buf = request.cwd.as_deref().map(PathBuf::from);
        let out = runner
            .run(&request.command, &request.args, cwd_buf.as_deref())
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(SandboxExecResult {
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            timed_out: out.timed_out,
        })
    }
}

// ---------------------------------------------------------------------------
// Packaged Plugin Registration
// ---------------------------------------------------------------------------

pub struct PackagedPluginsInput {
    pub runtime_profile: String,
    pub workspace_root: PathBuf,
    pub data_dir: PathBuf,
    pub harness: Arc<HarnessRuntime>,
    pub model_slot: SharedModelSlot,
    pub models_registry: Arc<ModelsDevRegistry>,
    pub builtin_tools: Arc<BuiltinToolsHost>,
    pub memories: Arc<dyn MemoryRepository>,
    pub graph: Arc<dyn GraphStore>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub embedder: Option<Arc<dyn EmbeddingPort>>,
    pub vault: Option<Arc<ApplicationCredentialVault>>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub state_persistence: Arc<dyn StatePersistencePort>,
    pub schedule_persistence: Arc<dyn SchedulePersistencePort>,
    pub ws_registry: HostWsRegistry,
    pub default_provider: String,
    pub default_model: String,
    pub default_base_url: String,
    pub default_permission_preset: String,
    pub default_sandbox_backend: String,
    pub default_allow_network: bool,
    pub default_timeout_ms: u64,
    pub initial_recent_workspaces: Vec<String>,
}

/// Register all 18 packaged zero-privilege `native_module` plugin factories
/// into `PluginManager`. None are privileged or protected; `bootstrap_all`
/// activates ONLY the profile-selected (and user-enabled) subset.
pub fn register_all_packaged_plugins(manager: &Arc<PluginManager>, input: PackagedPluginsInput) {
    let mut factories: Vec<Arc<dyn PluginFactory>> = vec![
        Arc::new(LlmRouterFactory::new(
            input.model_slot.clone(),
            input.models_registry,
            input.vault,
            input.image_resolver,
            input.default_provider,
            input.default_model,
            input.default_base_url,
        )),
        Arc::new(WorkspaceToolsFactory::new(
            input.builtin_tools,
            input.default_sandbox_backend,
            input.default_allow_network,
            input.default_timeout_ms,
        )),
        Arc::new(PtcWasmFactory),
        Arc::new(AgentRuntimeFactory::new(
            input.harness,
            input.model_slot,
            input.default_permission_preset,
        )),
        Arc::new(PlanTodoFactory::new(Some(Arc::clone(
            &input.state_persistence,
        )))),
        Arc::new(OrchestrationFactory::new(
            Some(Arc::clone(&input.state_persistence)),
            Some(input.schedule_persistence),
        )),
        Arc::new(SkillsRulesFactory::new(input.workspace_root.clone())),
        Arc::new(WorkflowsFactory::new(
            input.workspace_root.clone(),
            Some(Arc::clone(&input.state_persistence)),
        )),
        Arc::new(DeliverablesFactory::new(
            input.workspace_root.clone(),
            Some(input.state_persistence),
        )),
        Arc::new(SubagentTeamFactory),
        Arc::new(MemoryGraphFactory::new(
            input.memories,
            input.graph,
            input.vectors,
            input.embedder,
        )),
        Arc::new(DevWorkspaceFactory::new(
            input.workspace_root.clone(),
            input.initial_recent_workspaces,
            input.ws_registry,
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
        factories.push(Arc::new(PluginToolsFactory::new(Arc::clone(manager))));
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
        // Explicit Value::Null round-trips cleanly.
        assert_eq!(
            adapter
                .get_value("tenant_a", "plug_1", "k_a")
                .await
                .unwrap(),
            Some(Value::Null)
        );
        // Wildcard `_` in plugin_id and case-sensitivity in prefix must isolate strictly.
        assert_eq!(
            adapter.list_keys("tenant_a", "plug_1", "k_").await.unwrap(),
            vec!["k_a".to_string(), "k_b".to_string()]
        );
        assert_eq!(
            adapter.list_keys("tenant_a", "plug_1", "K_").await.unwrap(),
            vec!["K_a".to_string()]
        );

        // Physical delete returns true once, false thereafter, and leaves get_value == None.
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
