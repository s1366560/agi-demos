//! agistack.skills-rules plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(feature = "in-host")]
pub use plugin::*;

mod project_rules;
mod skills;
pub use project_rules::{ProjectRuleEntry, ProjectRulesCatalog};
pub use skills::{
    SkillCatalog, SkillSummary, SkillTools, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL,
};
