//! Opt-in Wasm activation policies. Omitting both fields keeps existing runtimes unchanged.
use super::*;

/// Reject explicit null values instead of silently choosing the default execution policy.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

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
pub enum PluginExecution {
    Process,
}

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
pub enum PluginActivation {
    OnRequest,
    OnTool,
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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(test, ts(optional))]
    pub execution: Option<PluginExecution>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[cfg_attr(test, ts(optional))]
    pub activation: Option<PluginActivation>,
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

impl PluginRuntimeSpec {
    pub fn is_process(&self) -> bool {
        self.execution == Some(PluginExecution::Process)
            && self.activation == Some(PluginActivation::OnRequest)
    }

    pub fn is_on_tool(&self) -> bool {
        self.execution.is_none() && self.activation == Some(PluginActivation::OnTool)
    }
}

impl PluginManifestV2 {
    /// Schema versions supporting portable package envelopes and compiled Wasm guests.
    pub fn supports_portable_runtime(&self) -> bool {
        matches!(
            self.schema_version.as_str(),
            PLUGIN_SCHEMA_VERSION_V2_1 | PLUGIN_SCHEMA_VERSION_V2_2
        )
    }

    pub(super) fn validate_execution(&self) -> Result<(), String> {
        let runtime = &self.runtime;
        if runtime.execution.is_none() && runtime.activation.is_none() {
            return Ok(());
        }
        // Portable package installation and recovery verify the publisher for parallel releases.
        if self.schema_version != PLUGIN_SCHEMA_VERSION_V2_2
            || runtime.kind != PluginRuntimeKind::WasmModule
            || !runtime.parallel
        {
            return Err("activation policies require a Schema 2.2 parallel wasm_module".into());
        }
        if runtime.is_on_tool() {
            return self.validate_tool_activation();
        }
        if !runtime.is_process() {
            return Err("Schema 2.2 process execution requires on_request activation and a parallel wasm_module".into());
        }
        if !runtime.tools.is_empty()
            || !runtime.allowed_host_tools.is_empty()
            || !runtime.mcp_servers.is_empty()
            || self.events != PluginEventsSpec::default()
            || !self.projections.is_empty()
            || self.assets.skills_dir.is_some()
            || self.assets.workflows_dir.is_some()
            || self.assets.rules_dir.is_some()
            || self.assets.patch_file.is_some()
            || self.settings != PluginSettingsSpec::default()
            || self.ui.settings_view.is_some()
            || self.ui.commands.iter().any(|cmd| cmd.event_topic.is_some())
            || self.provides.iter().any(|p| !p.starts_with("capability:"))
        {
            return Err("process execution supports HTTP routes and UI contributions only".into());
        }

        let mut paths = BTreeSet::new();
        if self.routes.is_empty()
            || self.routes.iter().any(|route| {
                route.method != "GET"
                    || route.auth != RouteAuthMode::Required
                    || route.response_mode != RouteResponseMode::Unary
                    || !paths.insert(route.path.as_str())
                    || !self
                        .permissions
                        .required
                        .contains(&format!("route:register:{}", route.path))
            })
        {
            return Err("process execution requires distinct authenticated unary GET routes with explicit registration grants".into());
        }
        let grants = &self.permissions.required;
        let mut slots = BTreeSet::new();
        for slot in &self.ui.slots {
            if slot.renderer != PluginUiRenderer::ClientModule
                || slot.entry.is_none()
                || slot.action_event.is_some()
                || !grants.iter().any(|grant| grant == "ui:client_module")
                || !grants.contains(&format!("ui:slot:{}", slot.slot))
            {
                return Err("process slots require a client module and exact UI grants".into());
            }
            slots.insert(slot.slot.as_str());
        }
        if !self.permissions.declares.is_empty()
            || self
                .permissions
                .required
                .iter()
                .any(|grant| !process_permission(grant, &paths, &slots))
            || self
                .permissions
                .optional
                .iter()
                .any(|grant| grant != PERM_UI_NOTIFY && !process_permission(grant, &paths, &slots))
        {
            return Err("unsupported process permission".into());
        }
        Ok(())
    }

    fn validate_tool_activation(&self) -> Result<(), String> {
        let tools = &self.runtime.tools;
        if tools.is_empty()
            || !self.runtime.allowed_host_tools.is_empty()
            || !self.runtime.mcp_servers.is_empty()
            || !self.routes.is_empty()
            || !self.projections.is_empty()
            || self.assets != PluginAssetsSpec::default()
            || self.settings != PluginSettingsSpec::default()
            || self.ui != PluginUiSpec::default()
            || !self.events.publishes.is_empty()
            || !self.events.subscribes.is_empty()
            || !matches!(self.events.intercepts.as_slice(), [i] if i.topic == "tools.catalog" && !i.short_circuit)
        {
            return Err("on_tool requires static tools with a single tools.catalog interceptor and no other contributions".into());
        }

        let mut providers = BTreeSet::new();
        let mut topics = BTreeSet::new();
        let mut grants = BTreeSet::from(["event:intercept:tools.catalog".to_owned()]);
        for tool in tools {
            if tool.name.is_empty()
                || !tool
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                || !tool.input_schema.is_object()
                || !providers.insert(format!("tool:{}", tool.name))
            {
                return Err("on_tool requires distinct tool names and object input schemas".into());
            }
            let topic = format!("tools.invoke.{}", tool.name);
            grants.insert(format!("event:handle:{topic}"));
            topics.insert(topic);
        }
        if self.provides.len() != tools.len()
            || self.provides.iter().any(|p| !providers.remove(p))
            || self.events.handles.len() != tools.len()
            || self.events.handles.iter().any(|h| !topics.remove(&h.topic))
        {
            return Err(
                "on_tool requires a matching tool provider and tools.invoke handler for every tool"
                    .into(),
            );
        }
        let required: BTreeSet<_> = self.permissions.required.iter().collect();
        if !grants.iter().all(|g| required.contains(g))
            || !self.permissions.declares.is_empty()
            || self
                .permissions
                .required
                .iter()
                .chain(&self.permissions.optional)
                .any(|grant| !grants.contains(grant) && !tool_permission(grant))
        {
            return Err("on_tool requires exact catalog and invocation grants and only supports scoped requests and management delegation".into());
        }
        Ok(())
    }
}

fn tool_permission(grant: &str) -> bool {
    use crate::management::{
        TOPIC_HOST_PLUGINS_MANAGE, TOPIC_HOST_PLUGINS_MARKET, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
    };
    grant == "session:delegate:management"
        || grant.strip_prefix("event:request:").is_some_and(|topic| {
            external_topic(topic)
                || matches!(
                    topic,
                    TOPIC_HOST_PLUGINS_MANAGE
                        | TOPIC_HOST_PLUGINS_MARKET
                        | TOPIC_HOST_PLUGINS_RUNTIME_INSPECT
                        | "host.plugins.session_plugin"
                        | "host.plugins.recommend"
                )
        })
}

fn external_topic(topic: &str) -> bool {
    !topic.is_empty()
        && topic != "host"
        && !topic.starts_with("host.")
        && topic
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn process_permission(grant: &str, paths: &BTreeSet<&str>, slots: &BTreeSet<&str>) -> bool {
    if grant.contains('*') {
        return false;
    }
    if let Some(path) = grant.strip_prefix("route:register:") {
        return paths.contains(path);
    }
    if let Some(slot) = grant.strip_prefix("ui:slot:") {
        return slots.contains(slot);
    }
    if let Some(topic) = grant.strip_prefix("event:request:") {
        return external_topic(topic);
    }
    matches!(grant, "ui:view" | "ui:client_module")
}
