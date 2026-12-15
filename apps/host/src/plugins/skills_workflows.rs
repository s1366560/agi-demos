//! Host ports for the packaged agistack.skills-rules factory.

use agistack_runtime::PluginFactory;
use agistack_runtime::{PluginManifestV2, ZeroPrivilegePlugin};
use agistack_skills_rules_plugin as plugin;
#[cfg(test)]
pub use plugin::SKILLS_PLUGIN_ID;
use std::path::PathBuf;
use std::sync::Arc;

pub struct SkillsRulesFactory(plugin::SkillsRulesFactory);

impl SkillsRulesFactory {
    pub fn new(workspace_root: PathBuf) -> Self {
        Self(plugin::SkillsRulesFactory::new(
            super::dev_workspace_registry::canonicalize_or_keep(&workspace_root),
            Arc::new(super::workspace_sync::WorkspaceAdapter),
        ))
    }
}

impl PluginFactory for SkillsRulesFactory {
    fn manifest(&self) -> PluginManifestV2 {
        self.0.manifest()
    }
    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        self.0.build()
    }
}
