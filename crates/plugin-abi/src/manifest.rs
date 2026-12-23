//! Complete self-describing Plugin Schema v2 data model (`wasm32-clean`).
//!
//! Mirrors `schemas/agistack-plugin.schema.json`. Every plugin in AGI Stack --
//! whether packaged as `native_module`, `wasm_js`, `mcp`, or `declarative` --
//! is described exclusively by [`PluginManifestV2`] with zero privileged tiers.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::DispatchMode;

mod extensions;
mod notifications;
pub use extensions::*;
pub use notifications::*;
mod settings;
mod ui;

pub use settings::collect_secret_field_names;
pub use ui::*;

pub const PLUGIN_SCHEMA_VERSION_V2: &str = "2.0";
pub const PLUGIN_SCHEMA_VERSION_V2_1: &str = "2.1";

/// Packaging / execution format of a plugin.
///
/// All runtime kinds share the exact same zero-privilege security model and
/// interact with the Host exclusively through `ScopedHostApi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum PluginRuntimeKind {
    NativeModule,
    WasmJs,
    WasmModule,
    Mcp,
    Declarative,
}

impl PluginRuntimeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeModule => "native_module",
            Self::WasmJs => "wasm_js",
            Self::WasmModule => "wasm_module",
            Self::Mcp => "mcp",
            Self::Declarative => "declarative",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginCompatibilitySpec {
    #[serde(default)]
    pub host_api: Option<String>,
    #[serde(default = "default_platforms")]
    pub platforms: Vec<String>,
}

impl Default for PluginCompatibilitySpec {
    fn default() -> Self {
        Self {
            host_api: None,
            platforms: default_platforms(),
        }
    }
}

fn default_platforms() -> Vec<String> {
    vec!["*".to_string()]
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginRuntimeLimits {
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub max_fuel: Option<u64>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "number | null"))]
    pub max_wall_ms: Option<u64>,
    // Schema 2.1 linear-memory ceiling in bytes. Omitted values use the host default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub max_memory_bytes: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_tool_schema")]
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub input_schema: Value,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub mutating: bool,
    #[serde(default)]
    pub elevated: bool,
}

impl PluginToolSpec {
    /// Derive fail-closed `(read_only, mutating, elevated)` risk flags for
    /// external plugin tools.
    ///
    /// External plugins are never host-internal `safe_control` tools:
    /// - Explicit `read_only: true` with neither `mutating` nor `elevated` -> `(true, false, false)`.
    /// - Explicit `mutating: true` with `read_only: false` and `elevated: false` -> `(false, true, false)`.
    /// - Unannotated (all-false), spoofed `safe_control` (all-false), contradictory
    ///   (`read_only: true` combined with `mutating` or `elevated`), or `elevated: true`
    ///   -> fail closed `(false, true, true)`.
    pub fn effective_risk_flags(&self) -> (bool, bool, bool) {
        if self.read_only && !self.mutating && !self.elevated {
            (true, false, false)
        } else if !self.read_only && self.mutating && !self.elevated {
            (false, true, false)
        } else {
            (false, true, true)
        }
    }
}

fn default_tool_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginRuntimeSpec {
    pub kind: PluginRuntimeKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub parallel: bool,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub bytecode_entry: Option<String>,
    #[serde(default)]
    pub tools: Vec<PluginToolSpec>,
    #[serde(default)]
    pub allowed_host_tools: Vec<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "Array<import('../json').Json>"))]
    pub mcp_servers: Vec<Value>,
    #[serde(default)]
    pub limits: PluginRuntimeLimits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginDependencySpec {
    pub target: String,
    #[serde(default)]
    pub version_range: Option<String>,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct DeclaredPermission {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_perm_roles")]
    pub default_roles: Vec<String>,
}

fn default_perm_roles() -> Vec<String> {
    vec!["owner".to_string(), "admin".to_string()]
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginPermissionsSpec {
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
    #[serde(default)]
    pub declares: Vec<DeclaredPermission>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct EventPublishSpec {
    #[serde(default)]
    pub client_visible: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub mode: Option<DispatchMode>,
    pub topic: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub payload_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct EventSubscribeSpec {
    pub topic: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct EventHandleSpec {
    pub topic: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub input_schema: Option<Value>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct EventInterceptSpec {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub short_circuit: bool,
    pub topic: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginEventsSpec {
    // Redact payloads and errors on these incoming and outgoing topics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(test, ts(as = "Option<Vec<String>>", optional))]
    pub metadata_only_topics: Vec<String>,
    #[serde(default)]
    pub publishes: Vec<EventPublishSpec>,
    #[serde(default)]
    pub subscribes: Vec<EventSubscribeSpec>,
    #[serde(default)]
    pub handles: Vec<EventHandleSpec>,
    #[serde(default)]
    pub intercepts: Vec<EventInterceptSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum RouteAuthMode {
    #[default]
    Required,
    Optional,
    Public,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginRouteSpec {
    #[serde(default)]
    pub response_mode: RouteResponseMode,
    // Uppercase HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`) or `WS`.
    pub method: String,
    // Relative path mounted strictly under `/api/v1/p/{plugin_id}{path}`.
    pub path: String,
    #[serde(default)]
    pub auth: RouteAuthMode,
    #[serde(default)]
    pub permission: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub request_schema: Option<Value>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub response_schema: Option<Value>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub enum SettingsScope {
    Global,
    #[default]
    Tenant,
    User,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginSettingsSpec {
    #[serde(default)]
    pub scope: SettingsScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "'settings' | 'plugin'"))]
    pub placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub patch_fields: Option<Vec<String>>,
    #[serde(default)]
    #[cfg_attr(test, ts(type = "import('../json').Json | null"))]
    pub schema: Option<Value>,
    #[serde(default = "default_empty_obj")]
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub defaults: Value,
    #[serde(default)]
    pub secret_fields: Vec<String>,
    #[serde(default = "default_empty_obj")]
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub ui_schema: Value,
}

impl Default for PluginSettingsSpec {
    fn default() -> Self {
        Self {
            scope: SettingsScope::Tenant,
            category: None,
            placement: None,
            patch_fields: None,
            schema: None,
            defaults: default_empty_obj(),
            secret_fields: Vec::new(),
            ui_schema: default_empty_obj(),
        }
    }
}

fn default_empty_obj() -> Value {
    json!({})
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginAssetsSpec {
    #[serde(default)]
    pub ui_dir: Option<String>,
    #[serde(default)]
    pub skills_dir: Option<String>,
    #[serde(default)]
    pub workflows_dir: Option<String>,
    #[serde(default)]
    pub rules_dir: Option<String>,
    #[serde(default)]
    pub patch_file: Option<String>,
}

/// Complete self-describing AGI Stack Plugin Manifest v2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginManifestV2 {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[cfg_attr(test, ts(as = "Option<bool>", optional))]
    pub multi_instance: bool,
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default = "default_true")]
    pub listed_by_default: bool,
    #[serde(default)]
    pub compatibility: PluginCompatibilitySpec,
    pub runtime: PluginRuntimeSpec,
    #[serde(default)]
    pub dependencies: Vec<PluginDependencySpec>,
    #[serde(default)]
    pub provides: Vec<String>,
    #[serde(default)]
    pub permissions: PluginPermissionsSpec,
    #[serde(default)]
    pub events: PluginEventsSpec,
    #[serde(default)]
    pub routes: Vec<PluginRouteSpec>,
    #[serde(default)]
    pub projections: Vec<PluginProjectionSpec>,
    #[serde(default)]
    pub settings: PluginSettingsSpec,
    #[serde(default)]
    pub ui: PluginUiSpec,
    #[serde(default)]
    pub assets: PluginAssetsSpec,
}

fn default_schema_version() -> String {
    PLUGIN_SCHEMA_VERSION_V2.to_string()
}

fn default_category() -> String {
    "extensions".to_string()
}

fn default_true() -> bool {
    true
}

impl PluginManifestV2 {
    /// Construct a minimal valid Schema v2 manifest for any plugin.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        version: impl Into<String>,
        kind: PluginRuntimeKind,
    ) -> Self {
        Self {
            schema_version: PLUGIN_SCHEMA_VERSION_V2.to_string(),
            multi_instance: false,
            id: id.into(),
            name: name.into(),
            version: version.into(),
            description: String::new(),
            author: None,
            homepage: None,
            repository: None,
            license: None,
            category: default_category(),
            keywords: Vec::new(),
            listed_by_default: true,
            compatibility: PluginCompatibilitySpec::default(),
            runtime: PluginRuntimeSpec {
                parallel: false,
                bytecode_entry: None,
                kind,
                entry: None,
                tools: Vec::new(),
                allowed_host_tools: Vec::new(),
                mcp_servers: Vec::new(),
                limits: PluginRuntimeLimits::default(),
            },
            dependencies: Vec::new(),
            provides: Vec::new(),
            permissions: PluginPermissionsSpec::default(),
            events: PluginEventsSpec::default(),
            routes: Vec::new(),
            projections: Vec::new(),
            settings: PluginSettingsSpec::default(),
            ui: PluginUiSpec::default(),
            assets: PluginAssetsSpec::default(),
        }
    }

    /// A missing declaration keeps legacy delivery. Only a 2.1 declaration defaults to Emit.
    pub fn publish_mode(&self, topic: &str) -> Option<DispatchMode> {
        if self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1 {
            return None;
        }
        self.events
            .publishes
            .iter()
            .find(|spec| spec.topic == topic)
            .map(|spec| spec.mode.unwrap_or(DispatchMode::Emit))
    }

    /// Select the standalone SDK target without changing identity, declarations or grants.
    pub fn into_wasm_module(mut self) -> Self {
        if self.runtime.kind == PluginRuntimeKind::NativeModule {
            self.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
            self.runtime.kind = PluginRuntimeKind::WasmModule;
            self.runtime.entry = Some("backend/plugin.wasm".into());
        }
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.schema_version.as_str(),
            PLUGIN_SCHEMA_VERSION_V2 | PLUGIN_SCHEMA_VERSION_V2_1
        ) {
            return Err(format!(
                "unsupported schema_version '{}', expected 2.0 or 2.1",
                self.schema_version
            ));
        }
        if let Some(path) = &self.runtime.bytecode_entry {
            if self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1
                || self.runtime.kind != PluginRuntimeKind::WasmJs
                || self
                    .runtime
                    .entry
                    .as_deref()
                    .is_none_or(|entry| entry.is_empty() || entry == path)
                || !canonical_ui_path(path)
                || !path.ends_with(".qjsc")
            {
                return Err(
                    "bytecode_entry requires Schema 2.1 wasm_js source and a relative .qjsc file"
                        .into(),
                );
            }
        }
        if self.runtime.kind == PluginRuntimeKind::WasmModule {
            let path = self.runtime.entry.as_deref().unwrap_or_default();
            if self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1
                || !path.ends_with(".wasm")
                || path.contains(['\\', ':', '\0'])
                || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            {
                return Err("wasm_module requires Schema 2.1 and a relative .wasm entry".into());
            }
        }
        if self.runtime.parallel && self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1 {
            return Err("runtime.parallel requires Schema 2.1".into());
        }
        if self.multi_instance && self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1 {
            return Err("multi_instance requires Schema 2.1".into());
        }
        if !is_valid_plugin_id(&self.id) {
            return Err(format!("invalid plugin id '{}'", self.id));
        }
        if self.name.trim().is_empty() {
            return Err("plugin name must not be empty".into());
        }
        if self.version.trim().is_empty() {
            return Err("plugin version must not be empty".into());
        }
        // The runtime defaults omitted flags. A mistyped flag must never
        // weaken readiness checks or discard the workspace binding.
        for (index, server) in self.runtime.mcp_servers.iter().enumerate() {
            let Some(fields) = server.as_object() else {
                return Err(format!("runtime.mcp_servers[{index}] must be an object"));
            };
            for flag in ["required", "enabled", "workspace_snapshot"] {
                if fields.get(flag).is_some_and(|value| !value.is_boolean()) {
                    return Err(format!(
                        "runtime.mcp_servers[{index}].{flag} must be a boolean"
                    ));
                }
            }
        }
        if let Some(bytes) = self.runtime.limits.max_memory_bytes {
            if self.schema_version != PLUGIN_SCHEMA_VERSION_V2_1
                || !(1_048_576..=268_435_456).contains(&bytes)
            {
                return Err(
                    "max_memory_bytes requires schema 2.1 and a value from 1 to 256 MiB".into(),
                );
            }
        }
        if self.schema_version == PLUGIN_SCHEMA_VERSION_V2_1 {
            let mut topics = BTreeSet::new();
            for spec in &self.events.publishes {
                if spec.topic.trim().is_empty() || !topics.insert(&spec.topic) {
                    return Err(format!("empty or duplicate publish topic '{}'", spec.topic));
                }
            }
        }
        extensions::validate_projections(&self.projections)?;
        self.settings.validate_ui()?;
        self.validate_notifications()?;
        for route in &self.routes {
            let method = route.method.to_ascii_uppercase();
            if (method == "WS" && route.response_mode == RouteResponseMode::SseStream)
                || (method != "WS" && route.response_mode == RouteResponseMode::DuplexWs)
                || route.path == "/events/stream"
            {
                return Err(format!(
                    "invalid response mode or reserved route '{}'",
                    route.path
                ));
            }
            if !matches!(
                method.as_str(),
                "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "WS"
            ) {
                return Err(format!(
                    "plugin '{}' declares invalid HTTP method '{}'",
                    self.id, route.method
                ));
            }
            if !route.path.starts_with('/') || route.path.contains("..") {
                return Err(format!(
                    "plugin '{}' declares invalid relative route path '{}'",
                    self.id, route.path
                ));
            }
        }
        self.ui
            .validate_slots(&self.id, self.schema_version == PLUGIN_SCHEMA_VERSION_V2_1)?;
        let mut seen_views = BTreeMap::new();
        for view in &self.ui.views {
            if view.id.trim().is_empty() {
                return Err(format!("plugin '{}' has UI view with empty id", self.id));
            }
            if seen_views.insert(view.id.clone(), ()).is_some() {
                return Err(format!(
                    "plugin '{}' declares duplicate UI view '{}'",
                    self.id, view.id
                ));
            }
        }
        Ok(())
    }

    /// Required dependency targets (excluding optional dependencies).
    pub fn required_dependency_targets(&self) -> Vec<String> {
        self.dependencies
            .iter()
            .filter(|d| !d.optional)
            .map(|d| d.target.clone())
            .collect()
    }
}

pub fn is_valid_plugin_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if id == "host" || bytes.is_empty() || bytes.len() > 128 || id.contains("..") {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(*b, b'.' | b'_' | b'-'))
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
