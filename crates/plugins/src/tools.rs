//! Self-referential Agent-First plugin & runtime inspection tools:
//! - `plugin_market`: read-only catalog search, index listing, versions, detail.
//! - `plugin_manager`: approval-gated lifecycle mutations (install, uninstall,
//!   update, enable, disable, inspect, exemptions, task status).
//! - `runtime_inspect`: read-only live microkernel introspection (`services`,
//!   `plugins`, `configs`, `runtime`, `tools`, `diagnostics`).

use std::sync::Arc;

use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{
    EventHandleSpec, EventInterceptSpec, PluginManifestV2, PluginRuntimeKind, RuntimeError,
    RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::host_plugin_events::{
    handle_inspect_action, handle_manager_action, handle_market_action, TOPIC_HOST_PLUGINS_MANAGE,
    TOPIC_HOST_PLUGINS_MARKET, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
};
use crate::manager::PluginManager;

pub const PLUGIN_MARKET_TOOL: &str = "plugin_market";
pub const PLUGIN_MANAGER_TOOL: &str = "plugin_manager";
pub const RUNTIME_INSPECT_TOOL: &str = "runtime_inspect";

/// Canonical tool definitions for `plugin_market`, `plugin_manager`, and `runtime_inspect`.
pub fn plugin_tool_definition(name: &str) -> Option<ToolDefinition> {
    match name {
        PLUGIN_MARKET_TOOL => Some(ToolDefinition::new(
            PLUGIN_MARKET_TOOL,
            "Search configured plugin market indexes, list available versions, and inspect plugin manifests/READMEs (read-only).",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list_indexes", "search", "versions", "detail"]
                    },
                    "query": { "type": "string" },
                    "category": { "type": "string" },
                    "kind": { "type": "string" },
                    "sort": { "type": "string", "enum": ["relevance", "stars", "forks", "updated", "name"] },
                    "plugin_id": { "type": "string" },
                    "spec": { "type": "string" },
                    "page": { "type": "integer", "minimum": 1 },
                    "page_size": { "type": "integer", "minimum": 1, "maximum": 50 }
                }
            }),
        )),
        PLUGIN_MANAGER_TOOL => Some(ToolDefinition::new(
            PLUGIN_MANAGER_TOOL,
            "Manage AGI Stack plugins live: list, inspect, enable, disable, install, update, uninstall, check task status, and manage SemVer compatibility exemptions.",
            json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": [
                            "list",
                            "inspect",
                            "enable",
                            "disable",
                            "install",
                            "update",
                            "uninstall",
                            "task_status",
                            "list_exemptions",
                            "allow_version",
                            "revoke_version"
                        ]
                    },
                    "plugin_id": { "type": "string" },
                    "spec": { "type": "string" },
                    "version": { "type": "string" },
                    "task_id": { "type": "string" },
                    "cascade": { "type": "boolean" },
                    "allow_incompatible": { "type": "boolean" },
                    "accept_risk": { "type": "boolean" },
                    "reason": { "type": "string" },
                    "wait": { "type": "boolean", "description": "Wait briefly for install/update/uninstall task completion" }
                }
            }),
        )),
        RUNTIME_INSPECT_TOOL => Some(ToolDefinition::new(
            RUNTIME_INSPECT_TOOL,
            "Inspect the live AGI Stack microkernel runtime: active capabilities, event topics, and routes (services), mounted plugin fibers & dependency graph (plugins), redacted settings schemas (configs), runtime summary (runtime), live tools (tools), and environment diagnostics (diagnostics).",
            json!({
                "type": "object",
                "required": ["scope"],
                "properties": {
                    "scope": {
                        "type": "string",
                        "enum": ["services", "plugins", "configs", "runtime", "tools", "diagnostics"]
                    }
                }
            }),
        )),
        _ => None,
    }
}

/// Standalone `ToolHost` adapter used strictly in direct host-side unit tests.
pub struct PluginToolsHost {
    manager: Arc<PluginManager>,
}

impl PluginToolsHost {
    pub fn new(manager: Arc<PluginManager>) -> Self {
        Self { manager }
    }
}

#[async_trait]
impl ToolHost for PluginToolsHost {
    fn list_tools(&self) -> Vec<String> {
        vec![
            PLUGIN_MARKET_TOOL.to_string(),
            PLUGIN_MANAGER_TOOL.to_string(),
            RUNTIME_INSPECT_TOOL.to_string(),
        ]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        plugin_tool_definition(name)
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        match name {
            PLUGIN_MARKET_TOOL | RUNTIME_INSPECT_TOOL => ToolRiskMetadata::read_only(),
            PLUGIN_MANAGER_TOOL => ToolRiskMetadata::elevated(),
            _ => ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let args: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid JSON for '{tool}': {e}")))?
        };
        let out = match tool {
            PLUGIN_MARKET_TOOL => handle_market_action(&self.manager, &args).await,
            PLUGIN_MANAGER_TOOL => handle_manager_action(&self.manager, &args).await,
            RUNTIME_INSPECT_TOOL => handle_inspect_action(&self.manager, &args).await,
            other => Err(format!("unknown plugin tool '{other}'")),
        }
        .map_err(CoreError::Tool)?;

        serde_json::to_string_pretty(&out)
            .map_err(|e| CoreError::Tool(format!("serialize tool output: {e}")))
    }
}

/// Zero-privilege plugin packaging `plugin_market`, `plugin_manager`, and `runtime_inspect`
/// strictly over `HostEventBus` (`host.plugins.*`) with ZERO direct `PluginManager` handle.
#[derive(Debug, Default, Clone, Copy)]
pub struct PluginToolsPlugin;

impl PluginToolsPlugin {
    pub fn new() -> Self {
        Self
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "agistack.plugin-tools",
            "Agent Plugin & Runtime Tools",
            env!("CARGO_PKG_VERSION"),
            PluginRuntimeKind::NativeModule,
        );
        m.description =
            "Exposes plugin_market, plugin_manager, and runtime_inspect tools to agents via Host Event Bus."
                .into();
        m.category = "platform".into();
        m.provides = vec![
            format!("tool:{PLUGIN_MARKET_TOOL}"),
            format!("tool:{PLUGIN_MANAGER_TOOL}"),
            format!("tool:{RUNTIME_INSPECT_TOOL}"),
        ];
        m.permissions.required = vec![
            "event:intercept:tools.catalog".into(),
            format!("event:handle:tools.invoke.{PLUGIN_MARKET_TOOL}"),
            format!("event:handle:tools.invoke.{PLUGIN_MANAGER_TOOL}"),
            format!("event:handle:tools.invoke.{RUNTIME_INSPECT_TOOL}"),
            "event:request:host.plugins.*".into(),
        ];
        m.events.intercepts.push(EventInterceptSpec {
            topic: "tools.catalog".into(),
            priority: 40,
            description: "Advertise plugin management and inspection tools".into(),
        });
        for name in [
            PLUGIN_MARKET_TOOL,
            PLUGIN_MANAGER_TOOL,
            RUNTIME_INSPECT_TOOL,
        ] {
            m.events.handles.push(EventHandleSpec {
                topic: format!("tools.invoke.{name}"),
                description: format!("Invoke {name}"),
                input_schema: None,
                output_schema: None,
            });
        }
        m
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for PluginToolsPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let defs: Vec<Value> = [
            PLUGIN_MARKET_TOOL,
            PLUGIN_MANAGER_TOOL,
            RUNTIME_INSPECT_TOOL,
        ]
        .into_iter()
        .filter_map(plugin_tool_definition)
        .map(|def| {
            json!({
                "plugin_id": "agistack.plugin-tools",
                "name": def.name,
                "description": def.description,
                "input_schema": def.input_schema,
                "read_only": def.name != PLUGIN_MANAGER_TOOL,
                "mutating": def.name == PLUGIN_MANAGER_TOOL,
                "elevated": def.name == PLUGIN_MANAGER_TOOL,
            })
        })
        .collect();

        host.events_intercept(
            "tools.catalog",
            40,
            Arc::new(move |mut env, next| {
                let extra = defs.clone();
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    tools.extend(extra);
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        for (name, target_topic) in [
            (PLUGIN_MARKET_TOOL, TOPIC_HOST_PLUGINS_MARKET),
            (PLUGIN_MANAGER_TOOL, TOPIC_HOST_PLUGINS_MANAGE),
            (RUNTIME_INSPECT_TOOL, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT),
        ] {
            let host_c = host.clone();
            let tool_topic = format!("tools.invoke.{name}");
            let tool_topic_for_cb = tool_topic.clone();
            host.events_handle(
                tool_topic,
                Arc::new(move |env| {
                    let host_inner = host_c.clone();
                    let topic_ref = tool_topic_for_cb.clone();
                    Box::pin(async move {
                        authorize_plugin_tool_caller(
                            host_inner.runtime_profile(),
                            &env,
                            &topic_ref,
                        )?;
                        let mut caller = env.to_principal();
                        if !env.caller_superadmin {
                            // Propagate verified single-hop local Desktop/Headless agent-runtime
                            // session_tool provenance strictly to the Host plugin event handler.
                            caller.auth_method = "session_tool".to_string();
                        }
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let out = host_inner
                            .events_request(&caller, target_topic, args)
                            .await?;
                        let output = serde_json::to_string_pretty(&out).map_err(|e| {
                            RuntimeError::Other(format!("serialize tool output: {e}"))
                        })?;
                        Ok(json!({ "output": output }))
                    })
                }),
            )?;
        }
        Ok(())
    }
}

/// Fail-closed authorization guard for `tools.invoke.{plugin_manager,plugin_market,runtime_inspect}`:
/// permits ONLY platform superadmin callers, OR a direct single-hop non-cloud agent turn
/// originating from `agistack.agent-runtime` with `tenant_id == "default"`, `session:*` user ID,
/// and unforgeable `caller_auth_method == "session_tool"`.
fn authorize_plugin_tool_caller(
    profile_name: &str,
    env: &agistack_runtime::EventEnvelope,
    topic: &str,
) -> Result<(), RuntimeError> {
    if env.caller_superadmin {
        return Ok(());
    }
    if !profile_name.eq_ignore_ascii_case("cloud")
        && env.source_plugin == "agistack.agent-runtime"
        && env.tenant_id == "default"
        && env.user_id.starts_with("session:")
        && env.caller_auth_method == "session_tool"
    {
        return Ok(());
    }
    Err(RuntimeError::PermissionDenied {
        plugin: env.source_plugin.clone(),
        capability: topic.to_string(),
        reason: format!(
            "tool topic '{topic}' requires platform superadmin or authorized local agent-runtime session turn"
        ),
    })
}

/// Zero-reference factory for `agistack.plugin-tools`.
#[derive(Debug, Default, Clone, Copy)]
pub struct PluginToolsFactory;

impl PluginToolsFactory {
    pub fn new() -> Self {
        Self
    }
}

impl crate::fiber_bridge::PluginFactory for PluginToolsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        PluginToolsPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(PluginToolsPlugin::new())
    }
}
