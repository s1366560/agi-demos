//! Host ports for the packaged agistack.orchestration factory.

use agistack_harness::{state_ports::goal_storage, StatePersistencePort};
use agistack_orchestration_contracts::SchedulePersistencePort;
use agistack_orchestration_plugin as plugin;
use agistack_runtime::PluginFactory;
use agistack_runtime::{PluginManifestV2, ZeroPrivilegePlugin};
#[cfg(test)]
pub use plugin::{OrchestrationPlugin, PLUGIN_ID};
use std::sync::Arc;

pub struct OrchestrationFactory(plugin::OrchestrationFactory);

impl OrchestrationFactory {
    pub fn new(
        state_store: Option<Arc<dyn StatePersistencePort>>,
        schedule_store: Option<Arc<dyn SchedulePersistencePort>>,
    ) -> Self {
        Self(plugin::OrchestrationFactory::new(
            state_store.map(goal_storage),
            schedule_store,
        ))
    }
    pub fn with_ledger(self, ledger: Arc<dyn plugin::ScheduleLedger>) -> Self {
        Self(self.0.with_ledger(ledger))
    }

    #[cfg(test)]
    pub(crate) fn jobs(&self) -> plugin::JobsService {
        self.0.jobs()
    }
}

impl PluginFactory for OrchestrationFactory {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn legacy_guest_contract(&self, profile: &str, base_version: &str) -> Option<PluginManifestV2> {
        self.0.legacy_guest_contract(profile, base_version)
    }
    fn guest_contract(&self) -> PluginManifestV2 {
        self.0.guest_contract()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}
