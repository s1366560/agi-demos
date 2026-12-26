//! Self-referential Agent-First plugin & runtime inspection tools:
//! - `plugin_market`: read-only catalog search, index listing, versions, detail.
//! - `plugin_manager`: approval-gated lifecycle mutations.
//! - `runtime_inspect`: read-only live microkernel introspection.
//! - `session_plugin`: session-scoped dual-plane dynamic plugins.
//! - `plugin_recommend`: audited plugin recommendation ActionCards.

use agistack_plugin_abi::management::{
    TOPIC_HOST_PLUGINS_MANAGE, TOPIC_HOST_PLUGINS_MARKET, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
};
use agistack_plugin_abi::PluginToolSpec;
use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::{json, Value};

pub const PLUGIN_MARKET_TOOL: &str = "plugin_market";
pub const PLUGIN_MANAGER_TOOL: &str = "plugin_manager";
pub const RUNTIME_INSPECT_TOOL: &str = "runtime_inspect";
pub const SESSION_PLUGIN_TOOL: &str = "session_plugin";
pub const PLUGIN_RECOMMEND_TOOL: &str = "plugin_recommend";
const TOPIC_HOST_PLUGINS_SESSION_PLUGIN: &str = "host.plugins.session_plugin";
const TOPIC_HOST_PLUGINS_RECOMMEND: &str = "host.plugins.recommend";

/// Canonical tool specifications for `plugin_market`, `plugin_manager`, and `runtime_inspect`.
pub fn plugin_tool_spec(name: &str) -> Option<PluginToolSpec> {
    PluginToolsPlugin::build_manifest()
        .runtime
        .tools
        .into_iter()
        .find(|tool| tool.name == name)
}

fn authorize_plugin_tool_caller(
    profile_name: &str,
    env: &EventEnvelope,
    topic: &str,
) -> Result<(), PluginError> {
    if env.caller_superadmin {
        return Ok(());
    }
    if !profile_name.eq_ignore_ascii_case("cloud")
        && env.tenant_id == "default"
        && env.user_id.strip_prefix("session:").is_some_and(|id| {
            !id.is_empty() && env.payload.get("session_id").is_none_or(|s| s == id)
        })
        && env.caller_auth_method == "session_tool"
    {
        return Ok(());
    }
    Err(PluginError::new(
        "permission_denied",
        format!(
            "tool topic '{topic}' requires platform superadmin or authorized local agent-runtime session turn"
        ),
    ))
}

#[agistack_plugin(PluginToolsFactory)]
#[derive(Debug, Default, Clone, Copy)]
pub struct PluginToolsPlugin;

#[cfg(feature = "in-host")]
impl PluginToolsFactory {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(feature = "in-host")]
impl Default for PluginToolsFactory {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginToolsPlugin {
    pub fn new() -> Self {
        Self
    }
}

#[cfg_attr(feature = "in-host", async_trait)]
#[cfg_attr(not(feature = "in-host"), async_trait(?Send))]
impl AgiStackPlugin for PluginToolsPlugin {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_event(
        &self,
        env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        let target_topic = match env.topic.as_str() {
            "tools.invoke.plugin_market" => TOPIC_HOST_PLUGINS_MARKET,
            "tools.invoke.plugin_manager" => TOPIC_HOST_PLUGINS_MANAGE,
            "tools.invoke.runtime_inspect" => TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
            "tools.invoke.session_plugin" => TOPIC_HOST_PLUGINS_SESSION_PLUGIN,
            "tools.invoke.plugin_recommend" => TOPIC_HOST_PLUGINS_RECOMMEND,
            other => {
                return Err(PluginError::new(
                    "unknown_topic",
                    format!("unsupported topic '{other}'"),
                ));
            }
        };

        let profile = host.runtime_profile().await?;
        authorize_plugin_tool_caller(&profile, &env, &env.topic)?;
        let args = env
            .payload
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| env.payload.clone());
        let out = host.events_request(target_topic, args).await?;
        let output = serde_json::to_string_pretty(&out)
            .map_err(|e| PluginError::new("encoding", format!("serialize tool output: {e}")))?;
        Ok(json!({ "output": output }))
    }
}
