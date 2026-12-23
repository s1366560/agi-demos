//! Plugin activation, grants and cascade transactions.

use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    PluginManifestV2, RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;

pub(crate) mod artifacts;
mod batch;
pub(crate) mod bootstrap;
mod disk_rows;
pub(crate) mod first_boot;
pub(crate) mod install;
mod instances;
mod permissions;
mod provision;
mod replacement;
mod restart;
mod session_modules;
mod staged;
mod toggle;
mod ui_contract;
mod uninstall;

/// Time out the activation callback *inside* the runtime's mount boundary.
/// Cancelling the entire mount would skip the Fiber's effect-stack cleanup.
pub(crate) struct TimedActivation {
    pub(crate) plugin: Arc<dyn ZeroPrivilegePlugin>,
    pub(crate) timeout: Duration,
}

#[async_trait]
impl ZeroPrivilegePlugin for TimedActivation {
    fn manifest(&self) -> PluginManifestV2 {
        self.plugin.manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        tokio::time::timeout(self.timeout, self.plugin.activate(host))
            .await
            .map_err(|_| RuntimeError::Other("plugin activation timed out".into()))?
    }
}
