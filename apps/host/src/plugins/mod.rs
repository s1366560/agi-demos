//! Platform service ports. A service has no independent routes, grants, or
//! lifecycle. Only a matching installed guest can request its continuation.
#[cfg(test)]
pub mod agent_runtime;
#[cfg(test)]
pub mod bot_bridges;
#[cfg(test)]
mod bot_ports;
#[cfg(test)]
pub mod deliverables;
#[cfg(test)]
pub mod dev_workspace;
#[cfg(test)]
mod dev_workspace_registry;
#[cfg(test)]
mod llm_catalog_routes_tests;
#[cfg(test)]
pub mod optional_adapters;
#[cfg(test)]
pub mod orchestration;
#[cfg(test)]
pub mod plan_todo;
mod provider_migration;
#[cfg(test)]
pub mod skills_workflows;
#[cfg(test)]
pub mod workflows;
#[cfg(test)]
use agistack_guest_adapters::workspace_sync;
#[cfg(test)]
mod workspace_tools_tests;

pub use self::provider_migration::migrate_legacy_provider_keys_to_plugin_secrets;
pub use agistack_guest_adapters::DUPLEX_ENDPOINT_SOURCES;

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
