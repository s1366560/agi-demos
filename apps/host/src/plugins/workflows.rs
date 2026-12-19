//! Host ports for the packaged agistack.workflows factory.

use agistack_harness::{state_ports::workflow_storage, StatePersistencePort};
use agistack_runtime::PluginFactory;
use agistack_runtime::{PluginManifestV2, ZeroPrivilegePlugin};
use agistack_workflows_plugin as plugin;
#[cfg(test)]
pub use plugin::WORKFLOWS_PLUGIN_ID;
use std::path::PathBuf;
use std::sync::Arc;

pub struct WorkflowsFactory(plugin::WorkflowsFactory);

impl WorkflowsFactory {
    pub fn new(
        workspace_root: PathBuf,
        persistence: Option<Arc<dyn StatePersistencePort>>,
    ) -> Self {
        Self(plugin::WorkflowsFactory::new(
            super::dev_workspace_registry::canonicalize_or_keep(&workspace_root),
            Arc::new(super::workspace_sync::WorkspaceAdapter),
            persistence.map(workflow_storage),
        ))
    }
}

impl PluginFactory for WorkflowsFactory {
    fn retains_policy(&self) -> bool {
        self.0.retains_policy()
    }
    fn journal_retention(&self) -> Option<agistack_runtime::journal::JournalRetention> {
        self.0.journal_retention()
    }
    fn policy_in_use(&self, artifact: &str) -> agistack_runtime::RuntimeResult<bool> {
        self.0.policy_in_use(artifact)
    }

    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn legacy_guest_contract(&self, profile: &str, base_version: &str) -> Option<PluginManifestV2> {
        self.0.legacy_guest_contract(profile, base_version)
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}
