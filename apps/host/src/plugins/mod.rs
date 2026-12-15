//! Packaged zero-privilege `native_module` plugin registry.
//!
//! Architectural invariant: Every plugin registered here is a 100% zero-privilege
//! `ZeroPrivilegePlugin` compiled into the single binary strictly for zero-latency
//! shipping -- NONE have `protected: true`, NONE bypass `ScopedHostApi`, and ANY
//! can be disabled, unloaded, or replaced by a third-party plugin.

pub mod agent_runtime;
use agistack_bot as bot;
pub mod bot_bridges;
#[cfg(test)]
mod bot_ports;
pub mod deliverables;
pub mod dev_workspace;
mod dev_workspace_registry;
#[cfg(test)]
mod llm_catalog_routes_tests;
pub mod optional_adapters;
pub mod orchestration;
pub mod plan_todo;
mod provider_migration;
pub mod skills_workflows;
pub mod workflows;
mod workspace_sync;
#[cfg(test)]
mod workspace_tools_tests;

use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::ports::{EmbeddingPort, GraphStore, MemoryRepository, VectorIndexPort};
use agistack_core::SandboxMode;
use agistack_harness::{HarnessRuntime, StatePersistencePort};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_orchestration_contracts::SchedulePersistencePort;
use agistack_plugin_tools::PluginToolsFactory;
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::PluginFactory;
use agistack_sandbox_docker::DockerHardeningPolicy;

pub use self::provider_migration::migrate_legacy_provider_keys_to_plugin_secrets;
pub(crate) const DUPLEX_ENDPOINT_SOURCES: &[(&str, &str)] = &[bot_bridges::ACP_ENDPOINT_SOURCE];
use crate::storage_wiring::TenantMemoryResolver;

use self::agent_runtime::AgentRuntimeFactory;
use self::deliverables::DeliverablesFactory;
use self::dev_workspace::DevWorkspaceFactory;
use self::optional_adapters::{BrowserAdapterFactory, CuaAdapterFactory, LspFactory};
use self::orchestration::OrchestrationFactory;
use self::plan_todo::PlanTodoFactory;
use self::skills_workflows::SkillsRulesFactory;
use self::workflows::WorkflowsFactory;
use agistack_llm_router::LlmRouterFactory;
use agistack_mcp_plugin::McpClientFactory;
use agistack_memory_graph_plugin::MemoryGraphFactory;
use agistack_observability::ObservabilityFactory;
use agistack_ptc_wasm_plugin::PtcWasmFactory;
use agistack_subagent_team_plugin::SubagentTeamFactory;
use agistack_tools_workspace::WorkspaceToolsFactory;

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
}

/// Register all packaged zero-privilege `native_module` plugin factories
/// into `PluginManager`. None are privileged or protected; `bootstrap_all`
/// activates ONLY the profile-selected (and user-enabled) subset.
pub fn register_all_packaged_plugins(manager: &Arc<PluginManager>, input: PackagedPluginsInput) {
    let mut memory_factory =
        MemoryGraphFactory::new(input.memories, input.graph, input.vectors, input.embedder);
    if let Some(resolver) = input.memory_resolver {
        memory_factory = memory_factory.with_memory_resolver(resolver);
    }

    let (plugin, legacy, current) = bot::LEGACY_GRANT;
    manager.rename_legacy_grant(plugin, legacy, current);
    let mut factories: Vec<Arc<dyn PluginFactory>> = vec![
        Arc::new(bot::BotFactory),
        Arc::new(LlmRouterFactory::new(
            input.models_registry,
            input.image_resolver,
            input.default_provider,
            input.default_model,
            input.default_base_url,
        )),
        Arc::new(
            WorkspaceToolsFactory::new(
                std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
                input.workspace_root.clone(),
                input.default_sandbox_backend,
                input.default_sandbox_mode,
                input.default_allow_network,
                input.default_timeout_ms,
                input.default_docker_image,
            )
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
        Arc::new(memory_factory),
        Arc::new(DevWorkspaceFactory::new(input.workspace_root.clone())),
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

    for factory in factories.into_iter().chain(bot_bridges::factories()) {
        manager.register_native_plugin(factory);
    }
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
mod profile_snapshot_tests;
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
