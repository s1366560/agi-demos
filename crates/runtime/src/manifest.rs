//! Complete self-describing Plugin Schema v2 data model (`wasm32-clean`).
//!
//! Mirrors `schemas/agistack-plugin.schema.json`. Every plugin in AGI Stack --
//! whether packaged as `native_module`, `wasm_js`, `mcp`, or `declarative` --
//! is described exclusively by [`PluginManifestV2`] with zero privileged tiers.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const PLUGIN_SCHEMA_VERSION_V2: &str = "2.0";

/// Packaging / execution format of a plugin.
///
/// All runtime kinds share the exact same zero-privilege security model and
/// interact with the Host exclusively through `ScopedHostApi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginRuntimeKind {
    NativeModule,
    WasmJs,
    Mcp,
    Declarative,
}

impl PluginRuntimeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NativeModule => "native_module",
            Self::WasmJs => "wasm_js",
            Self::Mcp => "mcp",
            Self::Declarative => "declarative",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
pub struct PluginRuntimeLimits {
    #[serde(default)]
    pub max_fuel: Option<u64>,
    #[serde(default)]
    pub max_wall_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_tool_schema")]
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
pub struct PluginRuntimeSpec {
    pub kind: PluginRuntimeKind,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub tools: Vec<PluginToolSpec>,
    #[serde(default)]
    pub allowed_host_tools: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    #[serde(default)]
    pub limits: PluginRuntimeLimits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDependencySpec {
    pub target: String,
    #[serde(default)]
    pub version_range: Option<String>,
    #[serde(default)]
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
pub struct PluginPermissionsSpec {
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub optional: Vec<String>,
    #[serde(default)]
    pub declares: Vec<DeclaredPermission>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventPublishSpec {
    pub topic: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub payload_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventSubscribeSpec {
    pub topic: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventHandleSpec {
    pub topic: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub input_schema: Option<Value>,
    #[serde(default)]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventInterceptSpec {
    pub topic: String,
    #[serde(default)]
    pub priority: i32,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginEventsSpec {
    /// Redact payloads and errors on these incoming and outgoing topics.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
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
pub enum RouteAuthMode {
    #[default]
    Required,
    Optional,
    Public,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRouteSpec {
    /// Uppercase HTTP method (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`) or `WS`.
    pub method: String,
    /// Relative path mounted strictly under `/api/v1/p/{plugin_id}{path}`.
    pub path: String,
    #[serde(default)]
    pub auth: RouteAuthMode,
    #[serde(default)]
    pub permission: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub request_schema: Option<Value>,
    #[serde(default)]
    pub response_schema: Option<Value>,
}

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SettingsScope {
    Global,
    #[default]
    Tenant,
    User,
    Workspace,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginSettingsSpec {
    #[serde(default)]
    pub scope: SettingsScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default)]
    pub schema: Option<Value>,
    #[serde(default = "default_empty_obj")]
    pub defaults: Value,
    #[serde(default)]
    pub secret_fields: Vec<String>,
    #[serde(default = "default_empty_obj")]
    pub ui_schema: Value,
}

impl Default for PluginSettingsSpec {
    fn default() -> Self {
        Self {
            scope: SettingsScope::Tenant,
            category: None,
            schema: None,
            defaults: default_empty_obj(),
            secret_fields: Vec::new(),
            ui_schema: default_empty_obj(),
        }
    }
}

impl PluginSettingsSpec {
    /// Collect every secret field name/dot-path from explicit `secret_fields`,
    /// JSON Schema markers (`"format": "password"`, `"secret": true`, `"writeOnly": true`),
    /// and `ui_schema` password widgets (`"widget": "password"`, `"ui:widget": "password"`).
    pub fn effective_secret_fields(&self) -> Vec<String> {
        collect_secret_fields_from_settings(self)
            .into_iter()
            .collect()
    }
}

/// Collect the unified sorted set of secret field paths for a plugin manifest.
pub fn collect_secret_field_names(manifest: &PluginManifestV2) -> BTreeSet<String> {
    collect_secret_fields_from_settings(&manifest.settings)
}

fn collect_secret_fields_from_settings(settings: &PluginSettingsSpec) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for field in &settings.secret_fields {
        let trimmed = field.trim();
        if !trimmed.is_empty() {
            out.insert(trimmed.to_string());
        }
    }
    if let Some(schema) = &settings.schema {
        collect_secret_fields_from_schema(schema, "", &mut out);
    }
    collect_secret_fields_from_ui_schema(&settings.ui_schema, "", &mut out);
    out
}

fn collect_secret_fields_from_schema(schema: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (name, prop_schema) in props {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            if let Some(prop_obj) = prop_schema.as_object() {
                let is_password_fmt = prop_obj
                    .get("format")
                    .and_then(Value::as_str)
                    .is_some_and(|f| f.eq_ignore_ascii_case("password"));
                let is_secret_flag = prop_obj
                    .get("secret")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_write_only = prop_obj
                    .get("writeOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if is_password_fmt || is_secret_flag || is_write_only {
                    out.insert(path.clone());
                }
            }
            collect_secret_fields_from_schema(prop_schema, &path, out);
        }
    }
    for combiner in ["allOf", "anyOf", "oneOf"] {
        if let Some(branches) = obj.get(combiner).and_then(Value::as_array) {
            for branch in branches {
                collect_secret_fields_from_schema(branch, prefix, out);
            }
        }
    }
}

fn collect_secret_fields_from_ui_schema(
    ui_schema: &Value,
    prefix: &str,
    out: &mut BTreeSet<String>,
) {
    let Some(obj) = ui_schema.as_object() else {
        return;
    };
    for (key, value) in obj {
        if key.starts_with("ui:") || key == "widget" {
            continue;
        }
        let Some(child) = value.as_object() else {
            continue;
        };
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        let is_password_widget = child
            .get("widget")
            .and_then(Value::as_str)
            .is_some_and(|w| w.eq_ignore_ascii_case("password"))
            || child
                .get("ui:widget")
                .and_then(Value::as_str)
                .is_some_and(|w| w.eq_ignore_ascii_case("password"));
        if is_password_widget {
            out.insert(path.clone());
        }
        collect_secret_fields_from_ui_schema(value, &path, out);
    }
}

fn default_empty_obj() -> Value {
    json!({})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginUiRenderer {
    ClientModule,
    SandboxIframe,
    #[default]
    Declarative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginUiViewChrome {
    #[default]
    Standard,
    Fullscreen,
}

impl PluginUiViewChrome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Fullscreen => "fullscreen",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginUiViewSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_icon")]
    pub icon: String,
    #[serde(default = "default_nav_group")]
    pub nav_group: String,
    #[serde(default = "default_order")]
    pub order: i32,
    #[serde(default)]
    pub chrome: PluginUiViewChrome,
    #[serde(default)]
    pub renderer: PluginUiRenderer,
    #[serde(default)]
    pub entry: Option<String>,
    #[serde(default)]
    pub declarative_spec: Option<Value>,
}

fn default_icon() -> String {
    "box".to_string()
}

fn default_nav_group() -> String {
    "workspace".to_string()
}

fn default_order() -> i32 {
    100
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUiSlotSpec {
    pub slot: String,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_order")]
    pub order: i32,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub renderer: PluginUiRenderer,
    #[serde(default)]
    pub action_view: Option<String>,
    #[serde(default)]
    pub action_event: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginUiCommandSpec {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub view_id: Option<String>,
    #[serde(default)]
    pub event_topic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PluginUiSpec {
    #[serde(default)]
    pub views: Vec<PluginUiViewSpec>,
    #[serde(default)]
    pub slots: Vec<PluginUiSlotSpec>,
    #[serde(default)]
    pub settings_view: Option<PluginUiViewSpec>,
    #[serde(default)]
    pub commands: Vec<PluginUiCommandSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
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
pub struct PluginManifestV2 {
    #[serde(default = "default_schema_version")]
    pub schema_version: String,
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
            settings: PluginSettingsSpec::default(),
            ui: PluginUiSpec::default(),
            assets: PluginAssetsSpec::default(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PLUGIN_SCHEMA_VERSION_V2 {
            return Err(format!(
                "unsupported schema_version '{}'; expected '{}'",
                self.schema_version, PLUGIN_SCHEMA_VERSION_V2
            ));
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
        for route in &self.routes {
            let method = route.method.to_ascii_uppercase();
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
    if bytes.is_empty() || bytes.len() > 128 || id.contains("..") {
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
mod tests {
    use super::*;

    fn spec_with(read_only: bool, mutating: bool, elevated: bool) -> PluginToolSpec {
        PluginToolSpec {
            name: "t".into(),
            description: String::new(),
            input_schema: default_tool_schema(),
            read_only,
            mutating,
            elevated,
        }
    }

    #[test]
    fn plugin_tool_spec_effective_risk_flags_truth_table_and_json_defaults() {
        // Explicit read_only only -> read_only.
        assert_eq!(
            spec_with(true, false, false).effective_risk_flags(),
            (true, false, false)
        );
        // Explicit mutating only -> workspace_write.
        assert_eq!(
            spec_with(false, true, false).effective_risk_flags(),
            (false, true, false)
        );
        // All other 6 combinations fail closed to elevated.
        assert_eq!(
            spec_with(false, false, false).effective_risk_flags(),
            (false, true, true)
        );
        assert_eq!(
            spec_with(false, false, true).effective_risk_flags(),
            (false, true, true)
        );
        assert_eq!(
            spec_with(false, true, true).effective_risk_flags(),
            (false, true, true)
        );
        assert_eq!(
            spec_with(true, true, false).effective_risk_flags(),
            (false, true, true)
        );
        assert_eq!(
            spec_with(true, false, true).effective_risk_flags(),
            (false, true, true)
        );
        assert_eq!(
            spec_with(true, true, true).effective_risk_flags(),
            (false, true, true)
        );

        let unannotated: PluginToolSpec =
            serde_json::from_value(json!({ "name": "unannotated" })).unwrap();
        assert_eq!(unannotated.effective_risk_flags(), (false, true, true));

        let ro: PluginToolSpec =
            serde_json::from_value(json!({ "name": "ro", "read_only": true })).unwrap();
        assert_eq!(ro.effective_risk_flags(), (true, false, false));

        let ws: PluginToolSpec =
            serde_json::from_value(json!({ "name": "ws", "mutating": true })).unwrap();
        assert_eq!(ws.effective_risk_flags(), (false, true, false));
    }

    #[test]
    fn settings_scope_ordering_and_secret_field_detection() {
        assert!(SettingsScope::Global < SettingsScope::Tenant);
        assert!(SettingsScope::Tenant < SettingsScope::User);
        assert!(SettingsScope::User < SettingsScope::Workspace);

        let mut manifest = PluginManifestV2::new(
            "demo.secrets",
            "Secrets",
            "1.0.0",
            PluginRuntimeKind::WasmJs,
        );
        manifest.settings.secret_fields = vec!["explicit_secret".into(), "  ".into()];
        manifest.settings.schema = Some(json!({
            "type": "object",
            "properties": {
                "api_token": { "type": "string", "format": "password" },
                "webhook_key": { "type": "string", "secret": true },
                "signing_key": { "type": "string", "writeOnly": true },
                "prefix": { "type": "string" },
                "auth": {
                    "type": "object",
                    "properties": {
                        "client_secret": { "type": "string", "format": "password" },
                        "client_id": { "type": "string" }
                    }
                }
            }
        }));
        manifest.settings.ui_schema = json!({
            "ui:order": ["prefix", "ui_pw"],
            "ui_pw": { "widget": "password" },
            "nested": {
                "pin": { "ui:widget": "password" }
            }
        });

        let detected = collect_secret_field_names(&manifest);
        assert!(detected.contains("explicit_secret"));
        assert!(detected.contains("api_token"));
        assert!(detected.contains("webhook_key"));
        assert!(detected.contains("signing_key"));
        assert!(detected.contains("auth.client_secret"));
        assert!(detected.contains("ui_pw"));
        assert!(detected.contains("nested.pin"));
        assert!(!detected.contains("prefix"));
        assert!(!detected.contains("auth.client_id"));
        assert_eq!(
            manifest.settings.effective_secret_fields().len(),
            detected.len()
        );
    }
}
