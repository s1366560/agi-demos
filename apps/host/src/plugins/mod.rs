//! Packaged zero-privilege `native_module` plugin registry and concrete Host
//! port adapters (`ScopedSecretPort`, `ScopedStoragePort`, `ScopedSandboxPort`).
//!
//! Architectural invariant: Every plugin registered here is a 100% zero-privilege
//! `ZeroPrivilegePlugin` compiled into the single binary strictly for zero-latency
//! shipping -- NONE have `protected: true`, NONE bypass `ScopedHostApi`, and ANY
//! can be disabled, unloaded, or replaced by a third-party plugin.

pub mod agent_runtime;
mod agent_runtime_routes;
pub mod deliverables_team;
pub mod dev_workspace;
mod dev_workspace_fs;
mod dev_workspace_registry;
pub mod llm_and_tools;
pub mod llm_catalog_dto;
pub mod llm_catalog_routes;
pub mod mcp_plugin;
pub mod memory_observability;
pub mod optional_adapters;
pub mod orchestration;
pub mod plan_todo;
pub mod skills_workflows;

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
use self::llm_and_tools::{
    LlmRouterFactory, PtcWasmFactory, SharedModelSlot, WorkspaceToolsFactory,
};
use self::mcp_plugin::McpClientFactory;
use self::memory_observability::{MemoryGraphFactory, ObservabilityFactory};
use self::optional_adapters::{BrowserAdapterFactory, CuaAdapterFactory, LspFactory};
use self::orchestration::OrchestrationFactory;
use self::plan_todo::PlanTodoFactory;
use self::skills_workflows::{SkillsRulesFactory, WorkflowsFactory};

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
        let rows = self
            .state_store
            .load_settings()
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(rows
            .into_iter()
            .find(|r| r.namespace == target)
            .and_then(|r| serde_json::from_str(&r.value_json).ok()))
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
            .save_setting(
                &target,
                &value.to_string(),
                chrono::Utc::now().timestamp_millis(),
            )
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
            .save_setting(&target, "null", chrono::Utc::now().timestamp_millis())
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(true)
    }

    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>> {
        let ns_prefix = format!("kv:{tenant_id}:{plugin_id}:{prefix}");
        let base = format!("kv:{tenant_id}:{plugin_id}:");
        let rows = self
            .state_store
            .load_settings()
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        Ok(rows
            .into_iter()
            .filter(|r| r.namespace.starts_with(&ns_prefix) && r.value_json != "null")
            .filter_map(|r| r.namespace.strip_prefix(&base).map(str::to_string))
            .collect())
    }
}

/// Extract ordered canonical workspace folder roots from a `workspace.switched`
/// or `workspace.reload` event payload (falling back to single `root` field).
pub(crate) fn extract_workspace_roots(payload: &Value) -> Vec<PathBuf> {
    if let Some(arr) = payload.get("roots").and_then(Value::as_array) {
        let roots: Vec<PathBuf> = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
            .map(PathBuf::from)
            .collect();
        if !roots.is_empty() {
            return roots;
        }
    }
    if let Some(root) = payload
        .get("root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return vec![PathBuf::from(root)];
    }
    Vec::new()
}

/// Bridges `agistack_sandbox_local::LocalSandboxRunner` into `ScopedSandboxPort`.
pub struct LocalScopedSandboxAdapter {
    workspace_root: PathBuf,
    builtin_tools: Option<Arc<BuiltinToolsHost>>,
}

impl LocalScopedSandboxAdapter {
    #[allow(dead_code)]
    pub fn new(workspace_root: PathBuf) -> Self {
        Self {
            workspace_root,
            builtin_tools: None,
        }
    }

    pub fn from_builtin_tools(tools: Arc<BuiltinToolsHost>) -> Self {
        Self {
            workspace_root: tools.workspace_root(),
            builtin_tools: Some(tools),
        }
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
        let roots = self
            .builtin_tools
            .as_ref()
            .map(|t| t.workspace_roots())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| vec![self.workspace_root.clone()]);
        let mut policy = SandboxPolicy::for_workspace(&roots[0]);
        policy.writable_paths = roots.into_iter().skip(1).collect();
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
    pub workspace_root: PathBuf,
    pub initial_active_roots: Vec<PathBuf>,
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
    pub initial_workspaces: BTreeMap<String, Vec<String>>,
}

/// Register all 18 packaged zero-privilege `native_module` plugin factories
/// into `PluginManager`. None are privileged or protected; `bootstrap_all`
/// activates ONLY the profile-selected (and user-enabled) subset.
pub fn register_all_packaged_plugins(manager: &Arc<PluginManager>, input: PackagedPluginsInput) {
    let active_roots = if input.initial_active_roots.is_empty() {
        vec![input.workspace_root.clone()]
    } else {
        input.initial_active_roots
    };
    let factories: Vec<Arc<dyn PluginFactory>> = vec![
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
        Arc::new(MemoryGraphFactory::new(
            input.memories,
            input.graph,
            input.vectors,
            input.embedder,
        )),
        Arc::new(DevWorkspaceFactory::new(
            input.workspace_root.clone(),
            input.initial_recent_workspaces,
            input.initial_workspaces,
            input.ws_registry,
        )),
        Arc::new(McpClientFactory::new(
            input.data_dir.join("mcp_servers.json"),
        )),
        Arc::new(LspFactory::new(input.workspace_root)),
        Arc::new(BrowserAdapterFactory),
        Arc::new(CuaAdapterFactory),
        Arc::new(ObservabilityFactory),
        Arc::new(PluginToolsFactory::new(Arc::clone(manager))),
    ];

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
        .filter_map(|row| {
            serde_json::from_str::<Value>(&row.value_json)
                .ok()
                .map(|v| (row.namespace, v))
        })
        .collect()
}
