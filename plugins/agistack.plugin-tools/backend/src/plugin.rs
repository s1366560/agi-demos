//! Self-referential Agent-First plugin & runtime inspection tools:
//! - `plugin_market`: read-only catalog search, index listing, versions, detail.
//! - `plugin_manager`: approval-gated lifecycle mutations (install, uninstall,
//!   update, enable, disable, inspect, exemptions, task status).
//! - `runtime_inspect`: read-only live microkernel introspection (`services`,
//!   `plugins`, `configs`, `runtime`, `tools`, `diagnostics`).

use std::sync::Arc;

use agistack_plugin_sdk::native::{
    PluginManifestV2, PluginToolSpec, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use agistack_plugin_sdk::native::management::{
    TOPIC_HOST_PLUGINS_MANAGE, TOPIC_HOST_PLUGINS_MARKET, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
};
pub const PLUGIN_MARKET_TOOL: &str = "plugin_market";
pub const PLUGIN_MANAGER_TOOL: &str = "plugin_manager";
pub const RUNTIME_INSPECT_TOOL: &str = "runtime_inspect";
pub const SESSION_PLUGIN_TOOL: &str = "session_plugin";
pub const PLUGIN_RECOMMEND_TOOL: &str = "plugin_recommend";
const TOPIC_HOST_PLUGINS_SESSION_PLUGIN: &str = "host.plugins.session_plugin";
const TOPIC_HOST_PLUGINS_RECOMMEND: &str = "host.plugins.recommend";

/// Canonical tool specifications for `plugin_market`, `plugin_manager`, and `runtime_inspect`.
pub fn plugin_tool_spec(name: &str) -> Option<PluginToolSpec> {
    match name {
        PLUGIN_MARKET_TOOL => Some(PluginToolSpec {
            name: PLUGIN_MARKET_TOOL.to_string(),
            description: "Search configured plugin market indexes, list available versions, and inspect plugin manifests/READMEs (read-only).".to_string(),
            input_schema: json!({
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
            read_only: true,
            mutating: false,
            elevated: false,
        }),
        PLUGIN_MANAGER_TOOL => Some(PluginToolSpec {
            name: PLUGIN_MANAGER_TOOL.to_string(),
            description: "Manage AGI Stack plugins live: list, inspect, enable, disable, install, update, uninstall, check task status, and manage SemVer compatibility exemptions.".to_string(),
            input_schema: json!({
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
            read_only: false,
            mutating: true,
            elevated: true,
        }),
        RUNTIME_INSPECT_TOOL => Some(PluginToolSpec {
            name: RUNTIME_INSPECT_TOOL.to_string(),
            description: "Inspect the live AGI Stack microkernel runtime: active capabilities, event topics, and routes (services), mounted plugin fibers & dependency graph (plugins), redacted settings schemas (configs), runtime summary (runtime), live tools (tools), environment diagnostics (diagnostics), and live browser slot tree & render errors (client_slots).".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["scope"],
                "properties": {
                    "scope": {
                        "type": "string",
                        "enum": ["services", "plugins", "configs", "runtime", "tools", "diagnostics", "client_slots"]
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Optional target session ID when scope is 'client_slots'."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 50,
                        "maximum": 5000,
                        "description": "Optional read-only client query timeout in ms (default and max 5000)."
                    }
                }
            }),
            read_only: true,
            mutating: false,
            elevated: false,
        }),
        SESSION_PLUGIN_TOOL => Some(PluginToolSpec {
            name: SESSION_PLUGIN_TOOL.to_string(),
            description: "Propose, list, or dispose immutable session-scoped dual-plane dynamic plugins (backend runs in a session-scoped WasmPluginToolHost; frontend mounts only after user approval in conversation.composer).".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["action"],
                "properties": {
                    "action": { "type": "string", "enum": ["propose", "list", "dispose"] },
                    "session_id": { "type": "string" },
                    "plugin_id": { "type": "string" },
                    "rev": { "type": "string", "description": "Immutable revision identifier (e.g. v1, v2)." },
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "backend_js": { "type": "string" },
                    "tools": { "type": "array", "items": { "type": "object" } },
                    "ui_slot": { "type": "object" }
                }
            }),
            read_only: false,
            mutating: true,
            elevated: false,
        }),
        PLUGIN_RECOMMEND_TOOL => Some(PluginToolSpec {
            name: PLUGIN_RECOMMEND_TOOL.to_string(),
            description: "Recommend an optional plugin to the user as an audited ActionCard inside the session. Never installs or enables without explicit user confirmation.".to_string(),
            input_schema: json!({
                "type": "object",
                "required": ["plugin_id", "reason"],
                "properties": {
                    "plugin_id": { "type": "string" },
                    "reason": { "type": "string" },
                    "title": { "type": "string" },
                    "action": { "type": "string", "enum": ["enable", "install"] },
                    "version": { "type": "string" },
                    "source": { "type": "string" },
                    "permissions": { "type": "array", "items": { "type": "string" } },
                    "session_id": { "type": "string" }
                }
            }),
            read_only: true,
            mutating: false,
            elevated: false,
        }),
        _ => None,
    }
}

/// Zero-privilege plugin packaging `plugin_market`, `plugin_manager`, `runtime_inspect`,
/// `session_plugin`, and `plugin_recommend` strictly over `HostEventBus` (`host.plugins.*`)
/// with ZERO direct `PluginManager` handle.
#[derive(Debug, Default, Clone, Copy)]
pub struct PluginToolsPlugin;

impl PluginToolsPlugin {
    pub fn new() -> Self {
        Self
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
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
            SESSION_PLUGIN_TOOL,
            PLUGIN_RECOMMEND_TOOL,
        ]
        .into_iter()
        .filter_map(plugin_tool_spec)
        .map(|def| {
            json!({
                "plugin_id": "agistack.plugin-tools",
                "name": def.name,
                "description": def.description,
                "input_schema": def.input_schema,
                "read_only": def.read_only,
                "mutating": def.mutating,
                "elevated": def.elevated,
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
            (SESSION_PLUGIN_TOOL, TOPIC_HOST_PLUGINS_SESSION_PLUGIN),
            (PLUGIN_RECOMMEND_TOOL, TOPIC_HOST_PLUGINS_RECOMMEND),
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
    env: &agistack_plugin_sdk::native::EventEnvelope,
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

impl agistack_plugin_sdk::native::PluginFactory for PluginToolsFactory {
    fn manifest(&self) -> PluginManifestV2 {
        PluginToolsPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(PluginToolsPlugin::new())
    }
}
