//! Public agistack.skills-rules contracts.
use serde::{Deserialize, Serialize};

pub const TOPIC_SKILLS_MOUNT_DIR: &str = "skills.mount_dir";
pub const TOPIC_SKILLS_UNMOUNT_DIR: &str = "skills.unmount_dir";
pub const TOPIC_RULES_MOUNT_DIR: &str = "rules.mount_dir";
pub const TOPIC_RULES_UNMOUNT_DIR: &str = "rules.unmount_dir";

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillSummaryDto {
    pub name: String,
    pub description: String,
    pub source_scope: String,
    pub enabled: bool,
    pub allowed_tools: Vec<String>,
    pub resources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ToggleSkillRequest {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for ToggleSkillRequest {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ProjectRuleDto {
    pub name: String,
    pub path: String,
    pub byte_len: usize,
}

pub const LOAD_SKILL_TOOL: &str = "load_skill";
pub const READ_SKILL_RESOURCE_TOOL: &str = "read_skill_resource";
