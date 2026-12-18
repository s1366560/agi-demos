//! agistack.skills-rules plugin.

pub fn manifest() -> agistack_plugin_sdk::PluginManifestV2 {
    agistack_plugin_sdk::plugin_manifest!()
}

#[cfg(feature = "in-host")]
mod plugin;
#[cfg(any(feature = "in-host", target_arch = "wasm32"))]
mod policy;
#[cfg(feature = "in-host")]
pub use plugin::*;

#[cfg(feature = "in-host")]
mod catalog;
#[cfg(feature = "in-host")]
mod project_rules;
#[cfg(feature = "in-host")]
mod skills;
#[cfg(feature = "in-host")]
pub use project_rules::{ProjectRuleEntry, ProjectRulesCatalog};
#[cfg(feature = "in-host")]
pub use skills::{
    SkillCatalog, SkillSummary, SkillTools, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL,
};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;
