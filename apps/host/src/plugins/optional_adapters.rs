//! Host ports for the packaged agistack.lsp factory.

pub use agistack_browser_plugin::BrowserAdapterFactory;
#[cfg(test)]
pub use agistack_browser_plugin::BROWSER_PLUGIN_ID;
pub use agistack_cua_plugin::CuaAdapterFactory;
use agistack_lsp_plugin as plugin;
use agistack_runtime::PluginFactory;
use agistack_runtime::{PluginManifestV2, ZeroPrivilegePlugin};
use std::path::PathBuf;
use std::sync::Arc;

pub struct LspFactory(plugin::LspFactory);

impl LspFactory {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self(plugin::LspFactory::new(
            workspace_root,
            Arc::new(super::workspace_sync::WorkspaceAdapter),
        ))
    }
}

impl PluginFactory for LspFactory {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}
