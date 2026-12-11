//! Event-Bus bridges allowing `agistack.agent-runtime` to discover tools,
//! assemble prompts/reminders, enforce guard interceptors, and invoke any active
//! plugin's tools strictly through the Host's `HostEventBus` (zero direct coupling).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use agistack_core::agent::tool_pipeline::{PreExecutePolicy, PreToolDecision, ToolExecutionView};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{EventEnvelope, HostEventBus, PrincipalContext};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::event_contracts::{
    tool_invoke_topic, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG, TOPIC_TOOLS_PIPELINE,
};

#[derive(Debug, Clone)]
pub struct DiscoveredEventTool {
    pub plugin_id: String,
    pub definition: ToolDefinition,
    pub read_only: bool,
    pub mutating: bool,
    pub elevated: bool,
}

/// Snapshot of tools dynamically advertised by all active plugins via `tools.catalog`.
pub struct EventBusToolHost {
    session_id: String,
    bus: HostEventBus,
    principal: PrincipalContext,
    tools: BTreeMap<String, DiscoveredEventTool>,
}

impl EventBusToolHost {
    /// Discover every active plugin's tools by running the `tools.catalog` waterfall.
    pub async fn discover(
        session_id: impl Into<String>,
        bus: HostEventBus,
        principal: PrincipalContext,
    ) -> Self {
        let session_id = session_id.into();
        let catalog = bus
            .run_intercept(
                EventEnvelope::new(
                    TOPIC_TOOLS_CATALOG,
                    "agistack.agent-runtime",
                    &principal,
                    json!({ "session_id": session_id, "tools": [] }),
                ),
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
            .unwrap_or_else(|_| json!({ "tools": [] }));

        let mut tools = BTreeMap::new();
        if let Some(arr) = catalog.get("tools").and_then(Value::as_array) {
            for item in arr {
                let Some(name) = item.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if name.trim().is_empty() {
                    continue;
                }
                let plugin_id = item
                    .get("plugin_id")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string();
                let description = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input_schema = item
                    .get("input_schema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} }));
                let read_only = item
                    .get("read_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mutating = item
                    .get("mutating")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let elevated = item
                    .get("elevated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                tools.insert(
                    name.to_string(),
                    DiscoveredEventTool {
                        plugin_id,
                        definition: ToolDefinition::new(name, description, input_schema),
                        read_only,
                        mutating,
                        elevated,
                    },
                );
            }
        }

        Self {
            session_id,
            bus,
            principal,
            tools,
        }
    }

    pub fn concurrency_safe_names(&self) -> Vec<String> {
        self.tools
            .values()
            .filter(|t| t.read_only)
            .map(|t| t.definition.name.clone())
            .collect()
    }

    pub fn discovered_definitions(&self) -> Vec<ToolDefinition> {
        self.tools.values().map(|t| t.definition.clone()).collect()
    }
}

#[async_trait]
impl ToolHost for EventBusToolHost {
    fn list_tools(&self) -> Vec<String> {
        self.tools.keys().cloned().collect()
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.tools.get(name).map(|t| t.definition.clone())
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if !self.tools.contains_key(tool) {
            return Err(CoreError::Tool(format!(
                "tool '{tool}' is not registered by any active plugin"
            )));
        }
        let arguments: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid JSON arguments for '{tool}': {e}")))?
        };
        let topic = tool_invoke_topic(tool);
        let resp = self
            .bus
            .request(EventEnvelope::new(
                topic,
                "agistack.agent-runtime",
                &self.principal,
                json!({
                    "session_id": self.session_id,
                    "tool": tool,
                    "arguments": arguments,
                }),
            ))
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;

        if let Some(output) = resp.get("output").and_then(Value::as_str) {
            return Ok(output.to_string());
        }
        if let Some(s) = resp.as_str() {
            return Ok(s.to_string());
        }
        serde_json::to_string_pretty(&resp)
            .map_err(|e| CoreError::Tool(format!("serialize tool output: {e}")))
    }
}

/// Pre-execute tool policy delegating guard checks onto the `tools.pipeline` waterfall
/// so any plugin (e.g. `agistack.plan-todo` or a 3rd-party guard plugin) can allow or
/// deny tool execution dynamically without hardcoding policies in the Agent Runtime.
pub struct EventBusToolPolicy {
    bus: HostEventBus,
}

impl EventBusToolPolicy {
    pub fn new(bus: HostEventBus) -> Self {
        Self { bus }
    }
}

#[async_trait]
impl PreExecutePolicy for EventBusToolPolicy {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        let args: Value = (*exec.arguments).clone();
        let res = match self
            .bus
            .run_intercept(
                EventEnvelope::new(
                    TOPIC_TOOLS_PIPELINE,
                    "agistack.agent-runtime",
                    &PrincipalContext::system(),
                    json!({
                        "session_id": exec.session_id,
                        "call_id": exec.call_id,
                        "tool": exec.name,
                        "arguments": args,
                        "denied_reason": null,
                    }),
                ),
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
        {
            Ok(v) => v,
            Err(err) => {
                tracing::error!(
                    tool = %exec.name,
                    error = %err,
                    "tools.pipeline policy intercept failed; denying fail-closed"
                );
                return PreToolDecision::Deny {
                    code: "POLICY_BUS_ERROR".into(),
                    reason: format!("tool policy evaluation failed: {err}"),
                };
            }
        };

        if let Some(reason) = res
            .get("denied_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return PreToolDecision::Deny {
                code: "PLUGIN_POLICY_DENIED".into(),
                reason: reason.to_string(),
            };
        }
        PreToolDecision::Allow
    }
}

/// Query static prompt sections from all active plugins intercepting `prompt.assemble`.
pub async fn collect_event_bus_prompt_sections(
    bus: &HostEventBus,
    session_id: &str,
    phase: &str,
    turn: u32,
    step: u32,
) -> Vec<String> {
    let payload = json!({
        "session_id": session_id,
        "phase": phase,
        "turn": turn,
        "step": step,
        "sections": [],
    });
    let res = bus
        .run_intercept(
            EventEnvelope::new(
                TOPIC_PROMPT_ASSEMBLE,
                "agistack.agent-runtime",
                &PrincipalContext::system(),
                payload,
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .unwrap_or_else(|_| json!({ "sections": [] }));

    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    if let Some(arr) = res.get("sections").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                if seen.insert(s.to_string()) {
                    out.push(s.to_string());
                }
            }
        }
    }
    out
}

/// Helper for any plugin exposing a `ToolHost` onto `HostEventBus` via `ScopedHostApi`.
pub fn register_tool_host_on_event_bus(
    host: &agistack_runtime::ScopedHostApi,
    tool_host: Arc<dyn ToolHost>,
    read_only_tools: &[&str],
    mutating_tools: &[&str],
    elevated_tools: &[&str],
) -> agistack_runtime::RuntimeResult<()> {
    let plugin_id = host.plugin_id().to_string();
    let defs = tool_host.tool_definitions().unwrap_or_default();
    if defs.is_empty() {
        return Ok(());
    }

    let catalog_items: Vec<Value> = defs
        .iter()
        .map(|d| {
            let ro = read_only_tools.contains(&d.name.as_str());
            let muta = mutating_tools.contains(&d.name.as_str());
            let elev = elevated_tools.contains(&d.name.as_str());
            json!({
                "plugin_id": plugin_id,
                "name": d.name,
                "description": d.description,
                "input_schema": d.input_schema,
                "read_only": ro,
                "mutating": muta,
                "elevated": elev,
            })
        })
        .collect();

    host.events_intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(move |mut env, next| {
            let extra = catalog_items.clone();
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

    for def in defs {
        let name = def.name.clone();
        let th = Arc::clone(&tool_host);
        host.events_handle(
            tool_invoke_topic(&name),
            Arc::new(move |env| {
                let th_inner = Arc::clone(&th);
                let tname = name.clone();
                Box::pin(async move {
                    let args = env
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| env.payload.clone());
                    let raw = serde_json::to_string(&args)
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let output = th_inner
                        .call(&tname, &raw)
                        .await
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    Ok(json!({ "output": output }))
                })
            }),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::tool_pipeline::{
        PreExecutePolicy, PreToolDecision, ToolExecutionView,
    };
    use agistack_runtime::{EffectStack, RuntimeError};

    #[tokio::test]
    async fn event_bus_tool_policy_fails_closed_on_interceptor_error() {
        let bus = HostEventBus::new();
        let effects = EffectStack::new();
        bus.intercept(
            TOPIC_TOOLS_PIPELINE,
            10,
            Arc::new(|_env, _next| {
                Box::pin(async move { Err(RuntimeError::Other("interceptor crash".into())) })
            }),
            &effects,
        );

        let policy = EventBusToolPolicy::new(bus);
        let view = ToolExecutionView {
            session_id: "s1".into(),
            call_id: "c1".into(),
            root_call_id: "c1".into(),
            name: "bash".into(),
            arguments: Arc::new(json!({ "command": "rm -rf /" })),
            parent_token: None,
            token: agistack_core::ToolExecutionToken(1),
        };
        let decision = policy.evaluate(&view).await;
        match decision {
            PreToolDecision::Deny { code, reason } => {
                assert_eq!(code, "POLICY_BUS_ERROR");
                assert!(reason.contains("interceptor crash"));
            }
            other => panic!("expected fail-closed Deny, got {other:?}"),
        }
    }
}
