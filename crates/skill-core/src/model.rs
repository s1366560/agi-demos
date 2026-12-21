use agistack_plugin_abi::ScopePath;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

pub const RUNTIME_PROVIDER_NAME: &str = "runtime";

/// Standard within-layer precedence ranks (lower numeric rank wins).
pub mod ranks {
    pub const PROJECT_AGISTACK: i32 = 100;
    pub const PROJECT_DSH: i32 = 150;
    pub const PROJECT_AGENTS: i32 = 200;
    pub const RUNTIME: i32 = 250;
    pub const CUSTOM: i32 = 300;
    pub const PLUGIN: i32 = 350;
    pub const USER_AGISTACK: i32 = 400;
    pub const USER_AGENTS: i32 = 500;
    pub const BUNDLED: i32 = 600;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SkillErrorCode {
    SkillNotFound,
    SkillNotModelInvocable,
    SkillNotUserInvocable,
    SkillInvalidDefinition,
    SkillReadFailed,
    DuplicateProvider,
    ReservedProviderName,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{message}")]
pub struct SkillError {
    pub code: SkillErrorCode,
    pub message: String,
}

impl SkillError {
    pub fn new(code: SkillErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Strictly validates kebab-case grammar `^[a-z0-9]+(?:-[a-z0-9]+)*$`.
pub fn is_valid_skill_name(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let bytes = name.as_bytes();
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    let mut prev_dash = false;
    for &b in bytes {
        if b == b'-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_dash = false;
        } else {
            return false;
        }
    }
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SkillInvocationPolicy {
    #[serde(default = "default_true")]
    pub model_invocable: bool,
    #[serde(default = "default_true")]
    pub user_invocable: bool,
}

fn default_true() -> bool {
    true
}

impl Default for SkillInvocationPolicy {
    fn default() -> Self {
        Self {
            model_invocable: true,
            user_invocable: true,
        }
    }
}

impl SkillInvocationPolicy {
    pub fn is_model_invocable(self) -> bool {
        self.model_invocable
    }

    pub fn is_user_invocable(self) -> bool {
        self.user_invocable
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SkillResourceBase {
    Directory {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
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
pub struct SkillSummary {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    #[serde(default)]
    pub invocation: SkillInvocationPolicy,
    pub source: String,
    pub provider: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_base: Option<SkillResourceBase>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillCandidate {
    pub summary: SkillSummary,
    pub rank: i32,
    pub locator: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillDefinition {
    pub summary: SkillSummary,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillRegistration {
    pub name: String,
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when_to_use: Option<String>,
    #[serde(default)]
    pub invocation: Option<SkillInvocationPolicy>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_base: Option<SkillResourceBase>,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub resources: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillProviderObservation {
    pub candidates: Vec<SkillCandidate>,
    pub complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCatalogSnapshot {
    pub skills: Vec<SkillSummary>,
    pub complete: bool,
    pub revision: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillLookupOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default)]
    pub host_is_only_machine: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillViewOptions {
    #[serde(flatten)]
    pub lookup: SkillLookupOptions,
    #[serde(default)]
    pub scope: ScopePath,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SkillCatalogEntry {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillCatalogSourceMeta {
    pub entries: Vec<SkillCatalogEntry>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub update: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub incomplete: bool,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInvocationSourceMeta {
    pub name: String,
}

fn is_false(v: &bool) -> bool {
    !*v
}

pub fn validate_candidate(
    candidate: &SkillCandidate,
    provider_name: &str,
) -> Result<(), SkillError> {
    let summary = &candidate.summary;
    if !is_valid_skill_name(&summary.name) {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!(
                "skill provider \"{provider_name}\" returned invalid skill name \"{}\"",
                summary.name
            ),
        ));
    }
    if summary.description.trim().is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!(
                "skill provider \"{provider_name}\" returned skill \"{}\" without a description",
                summary.name
            ),
        ));
    }
    if summary.source.trim().is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!(
                "skill provider \"{provider_name}\" returned skill \"{}\" without a source",
                summary.name
            ),
        ));
    }
    if summary.provider != provider_name {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!(
                "skill provider \"{provider_name}\" returned skill \"{}\" for provider \"{}\"",
                summary.name, summary.provider
            ),
        ));
    }
    Ok(())
}

pub fn validate_definition(def: &SkillDefinition) -> Result<(), SkillError> {
    let summary = &def.summary;
    if !is_valid_skill_name(&summary.name) {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!("loaded skill has invalid name \"{}\"", summary.name),
        ));
    }
    if summary.description.trim().is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!("loaded skill \"{}\" requires a description", summary.name),
        ));
    }
    if summary.source.trim().is_empty() || summary.provider.trim().is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!(
                "loaded skill \"{}\" requires non-empty source and provider",
                summary.name
            ),
        ));
    }
    Ok(())
}

pub fn validate_runtime_skill(reg: &SkillRegistration) -> Result<(), SkillError> {
    if !is_valid_skill_name(&reg.name) {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!("invalid skill name \"{}\"", reg.name),
        ));
    }
    if reg.description.trim().is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!("skill \"{}\" requires a description", reg.name),
        ));
    }
    if reg.source.trim().is_empty() {
        return Err(SkillError::new(
            SkillErrorCode::SkillInvalidDefinition,
            format!("skill \"{}\" requires a source", reg.name),
        ));
    }
    Ok(())
}

/// Checks whether a skill with `resource_base` can be used when `lookup.host_is_only_machine` is set.
pub fn is_usable_on_host(
    lookup: &SkillLookupOptions,
    resource_base: Option<&SkillResourceBase>,
) -> bool {
    let Some(host) = lookup.host.as_deref() else {
        return true;
    };
    if !lookup.host_is_only_machine {
        return true;
    }
    match resource_base {
        None | Some(SkillResourceBase::Url { .. }) => true,
        Some(SkillResourceBase::Directory { host: dir_host, .. }) => {
            dir_host.as_deref() == Some(host)
        }
        Some(SkillResourceBase::Opaque { .. }) => false,
    }
}
