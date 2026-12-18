//! Platform service ports. A service has no independent routes, grants, or
//! lifecycle. Only a matching installed guest can request its continuation.
pub mod agent_runtime;
pub mod bot_bridges;
#[cfg(test)]
mod bot_ports;
#[cfg(test)]
pub mod deliverables;
pub mod dev_workspace;
mod dev_workspace_registry;
#[cfg(test)]
mod llm_catalog_routes_tests;
#[cfg(test)]
pub mod optional_adapters;
pub mod orchestration;
pub mod plan_todo;
mod provider_migration;
#[cfg(test)]
pub mod skills_workflows;
mod task_services;
pub mod workflows;
mod workspace_services;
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
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_sandbox_docker::DockerHardeningPolicy;

pub use self::provider_migration::migrate_legacy_provider_keys_to_plugin_secrets;
pub(crate) const DUPLEX_ENDPOINT_SOURCES: &[(&str, &str)] = &[bot_bridges::ACP_ENDPOINT_SOURCE];
use crate::storage_wiring::TenantMemoryResolver;

// ---------------------------------------------------------------------------
// Host Capability Seams (ZERO statically packaged plugins!)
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

pub fn register_all_packaged_plugins(manager: &Arc<PluginManager>, input: PackagedPluginsInput) {
    workspace_services::register(manager, &input);
    task_services::register(manager, &input);
    let kernel = manager.kernel();
    kernel.register_guest_service(
        "agent-runtime",
        Arc::new(agent_runtime::AgentRuntimeFactory::new(
            input.harness,
            input.default_permission_preset,
        )),
    );
    kernel.register_guest_service(
        "llm-router",
        Arc::new(agistack_llm_router::LlmRouterFactory::new(
            input.models_registry,
            input.image_resolver,
            input.default_provider,
            input.default_model,
            input.default_base_url,
        )),
    );
    if input.runtime_profile == "cloud" {
        kernel.register_guest_service(
            "cloud-sandbox",
            Arc::new(agistack_cloud_sandbox::CloudSandboxFactory::new(
                input.default_docker_image,
                input.docker_hardening,
            )),
        );
    }
    if input.runtime_profile == "cloud" || input.runtime_profile == "desktop" {
        kernel.register_guest_service(
            "cloud-edge",
            Arc::new(agistack_cloud_edge::CloudEdgeFactory::new(
                input.runtime_profile.clone(),
            )),
        );
    }
    if input.runtime_profile == "desktop" {
        kernel.register_guest_service(
            "dev-workspace",
            Arc::new(dev_workspace::DevWorkspaceFactory::new(
                input.workspace_root,
            )),
        );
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
