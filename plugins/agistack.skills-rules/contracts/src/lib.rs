//! Public `agistack.skills-rules` contracts (shared across Rust plugins, Harness, and generated TypeScript).
use serde::{Deserialize, Serialize};

pub const SKILL_TOOL: &str = "skill";

pub const TOPIC_SKILLS_MOUNT_DIR: &str = "skills.mount_dir";
pub const TOPIC_SKILLS_UNMOUNT_DIR: &str = "skills.unmount_dir";
pub const TOPIC_SKILLS_REGISTER_RUNTIME: &str = "skills.register_runtime";
pub const TOPIC_SKILLS_UNREGISTER_RUNTIME: &str = "skills.unregister_runtime";
pub const TOPIC_SKILLS_REGISTER_PROVIDER: &str = "skills.register_provider";
pub const TOPIC_SKILLS_UNREGISTER_PROVIDER: &str = "skills.unregister_provider";
pub const TOPIC_SKILLS_PROVIDER_INVALIDATE: &str = "skills.provider.invalidate";
pub const TOPIC_SKILLS_CHANGED: &str = "skills.changed";
pub const TOPIC_SKILLS_ACTIVATED: &str = "skills.activated";
pub const TOPIC_WORKSPACE_FILE_MUTATED: &str = "workspace.file_mutated";

pub const TOPIC_RULES_MOUNT_DIR: &str = "rules.mount_dir";
pub const TOPIC_RULES_UNMOUNT_DIR: &str = "rules.unmount_dir";

pub const SKILL_CATALOG_PRODUCER: &str = "skill-catalog";
pub const SKILL_INVOCATION_PRODUCER: &str = "skill-invocation";

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillInvocationPolicyDto {
    #[serde(default = "default_true")]
    pub model_invocable: bool,
    #[serde(default = "default_true")]
    pub user_invocable: bool,
}

impl Default for SkillInvocationPolicyDto {
    fn default() -> Self {
        Self {
            model_invocable: true,
            user_invocable: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum SkillResourceBaseDto {
    Directory {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(test, ts(optional))]
        host: Option<String>,
    },
    Url {
        url: String,
    },
    Opaque {
        description: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillSummaryDto {
    pub name: String,
    pub description: String,
    pub source_scope: String,
    pub enabled: bool,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default)]
    pub invocation: SkillInvocationPolicyDto,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub when_to_use: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub resource_base: Option<SkillResourceBaseDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillDetailDto {
    pub summary: SkillSummaryDto,
    pub content: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub revision: u64,
    pub editable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillCatalogEntryDto {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillCatalogMetaDto {
    pub entries: Vec<SkillCatalogEntryDto>,
    #[serde(default)]
    pub update: bool,
    #[serde(default)]
    pub incomplete: bool,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SkillInvocationMetaDto {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ToggleSkillRequest {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub expected_revision: Option<u64>,
}

impl Default for ToggleSkillRequest {
    fn default() -> Self {
        Self {
            enabled: true,
            expected_revision: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct UpsertSkillRequest {
    pub name: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub expected_revision: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ProjectRuleDto {
    pub name: String,
    pub path: String,
    pub byte_len: usize,
}
