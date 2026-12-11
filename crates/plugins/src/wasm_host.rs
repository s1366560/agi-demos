//! Zero-privilege QuickJS-NG WASM Plugin executor powered by `agistack-ptc-wasm`.
//!
//! Every `runtime.kind == "wasm_js"` plugin enjoys 100% parity with `native_module`
//! plugins:
//! - `handleTool(tool, args, config)` -> invoked via Host Event `tools.invoke.<tool>`
//! - `handleRoute(req, config)` -> invoked via Host Route `/api/v1/p/{plugin_id}{path}`
//! - `handleEvent(envelope, config)` -> invoked via Host Event Bus subscriptions
//!
//! Every execution runs in a fresh Wasmtime `Store` with bounded fuel, memory,
//! wall-clock timeout, live `Volatile<Value>` config, and Fail-Closed host permissions.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use agistack_core::agent::ptc::{
    PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    EventEnvelope, PluginHttpRequest, PluginHttpResponse, PluginManifestV2, PluginRuntimeSpec,
    PrincipalContext, ScopedHostApi, Volatile,
};
use async_trait::async_trait;
use serde_json::{json, Value};

struct EventBusPtcInvoker {
    allowed_host_tools: Vec<String>,
    host: Option<ScopedHostApi>,
    principal: PrincipalContext,
}

#[async_trait]
impl PtcToolInvoker for EventBusPtcInvoker {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord> {
        let allowed = self
            .allowed_host_tools
            .iter()
            .any(|t| t == "*" || t == tool);
        if !allowed {
            return Err(CoreError::Tool(format!(
                "PLUGIN_TOOL_NOT_ALLOWED: host tool '{tool}' is not permitted for this plugin"
            )));
        }
        let Some(host) = &self.host else {
            return Err(CoreError::Tool(format!(
                "PLUGIN_TOOL_NOT_ALLOWED: host tool '{tool}' requires an active ScopedHostApi"
            )));
        };
        let topic = format!("tools.invoke.{tool}");
        let reply = host
            .events_request(
                &self.principal,
                topic,
                json!({
                    "call_id": call_id,
                    "tool": tool,
                    "arguments": arguments,
                }),
            )
            .await
            .map_err(|e| CoreError::Tool(format!("PLUGIN_HOST_TOOL_ERROR: {e}")))?;
        let output = reply
            .get("output")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| reply.to_string());
        let preview: String = output.chars().take(160).collect();
        Ok(PtcToolCallRecord {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            arguments,
            output: Value::String(output),
            is_error: false,
            result_preview: preview,
        })
    }
}

/// Live QuickJS-NG WASM plugin runtime supporting Tools, HTTP Routes, and Events.
#[derive(Clone)]
pub struct WasmPluginToolHost {
    plugin_id: String,
    source_code: String,
    definitions: BTreeMap<String, ToolDefinition>,
    allowed_host_tools: Vec<String>,
    quota: PtcQuota,
    ptc: Arc<WasmtimePtcRuntime>,
    config_cell: Arc<Volatile<Value>>,
    host: Option<ScopedHostApi>,
}

impl WasmPluginToolHost {
    pub fn from_manifest(
        manifest: &PluginManifestV2,
        package_dir: &Path,
        ptc: Arc<WasmtimePtcRuntime>,
        config_cell: Arc<Volatile<Value>>,
    ) -> Result<Self, String> {
        Self::from_runtime_spec(
            &manifest.id,
            package_dir,
            &manifest.runtime,
            ptc,
            config_cell,
        )
    }

    pub fn with_host(mut self, host: ScopedHostApi) -> Self {
        self.host = Some(host);
        self
    }

    pub fn from_runtime_spec(
        plugin_id: impl Into<String>,
        package_dir: &Path,
        spec: &PluginRuntimeSpec,
        ptc: Arc<WasmtimePtcRuntime>,
        config_cell: Arc<Volatile<Value>>,
    ) -> Result<Self, String> {
        let plugin_id = plugin_id.into();
        let entry = spec
            .entry
            .as_deref()
            .ok_or_else(|| format!("wasm_js plugin '{plugin_id}' missing runtime.entry"))?;
        let entry_path = package_dir.join(entry);
        let source_code = std::fs::read_to_string(&entry_path)
            .map_err(|e| format!("read plugin entry '{}': {e}", entry_path.display()))?;

        let mut definitions = BTreeMap::new();
        for tool in &spec.tools {
            definitions.insert(
                tool.name.clone(),
                ToolDefinition::new(
                    tool.name.clone(),
                    format!("[plugin:{plugin_id}] {}", tool.description),
                    tool.input_schema.clone(),
                ),
            );
        }

        let mut quota = PtcQuota::default();
        if let Some(fuel) = spec.limits.max_fuel {
            quota.max_fuel = fuel.clamp(100_000, 500_000_000);
        }
        if let Some(wall_ms) = spec.limits.max_wall_ms {
            quota.max_wall_ms = wall_ms.clamp(100, 30_000);
        }

        Ok(Self {
            plugin_id,
            source_code,
            definitions,
            allowed_host_tools: spec.allowed_host_tools.clone(),
            quota,
            ptc,
            config_cell,
            host: None,
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn tool_definitions_list(&self) -> Vec<ToolDefinition> {
        self.definitions.values().cloned().collect()
    }

    fn build_tool_harness(&self) -> String {
        format!(
            "{}\n\n\
            const __plugin_tool = input.tool;\n\
            const __plugin_args = input.args || {{}};\n\
            const __plugin_cfg = input.config || {{}};\n\
            if (globalThis.agistackPlugin && typeof globalThis.agistackPlugin.execute === 'function') {{\n\
                return await globalThis.agistackPlugin.execute(__plugin_tool, __plugin_args, __plugin_cfg);\n\
            }}\n\
            if (typeof handleTool === 'function') {{\n\
                return await handleTool(__plugin_tool, __plugin_args, __plugin_cfg);\n\
            }}\n\
            throw new Error('Plugin entry must define handleTool(tool, args, config)');\n",
            self.source_code
        )
    }

    fn build_route_harness(&self) -> String {
        format!(
            "{}\n\n\
            const __req = input.request || {{}};\n\
            const __cfg = input.config || {{}};\n\
            if (typeof handleRoute === 'function') {{\n\
                return await handleRoute(__req, __cfg);\n\
            }}\n\
            throw new Error('Plugin entry does not define handleRoute(req, config)');\n",
            self.source_code
        )
    }

    fn build_event_harness(&self) -> String {
        format!(
            "{}\n\n\
            const __env = input.envelope || {{}};\n\
            const __cfg = input.config || {{}};\n\
            if (typeof handleEvent === 'function') {{\n\
                return await handleEvent(__env, __cfg);\n\
            }}\n\
            return null;\n",
            self.source_code
        )
    }

    /// Invoke JS `handleRoute(req, config)` inside QuickJS-NG WASM sandbox.
    pub async fn call_route(&self, req: PluginHttpRequest) -> PluginHttpResponse {
        let body_json: Value = if req.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&req.body)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&req.body).into_owned()))
        };
        let cfg = (*self.config_cell.get()).clone();
        let request = PtcRequest {
            program_id: format!("plugin:{}:route:{}", self.plugin_id, req.relative_path),
            source: self.build_route_harness(),
            input: json!({
                "request": {
                    "method": req.method,
                    "path": req.relative_path,
                    "params": req.path_params,
                    "query": req.query,
                    "body": body_json,
                    "principal": {
                        "tenant_id": req.principal.tenant_id,
                        "user_id": req.principal.user_id,
                        "role": req.principal.role,
                    }
                },
                "config": cfg,
            }),
            allowed_tools: self.allowed_host_tools.clone(),
            quota: self.quota.clone(),
        };

        let invoker = EventBusPtcInvoker {
            allowed_host_tools: self.allowed_host_tools.clone(),
            host: self.host.clone(),
            principal: req.principal,
        };
        match self.ptc.execute(&request, &invoker).await {
            Ok(outcome) => {
                if let Some(obj) = outcome.output.as_object() {
                    if let Some(status) = obj.get("status").and_then(Value::as_u64) {
                        let body = obj.get("body").cloned().unwrap_or(Value::Null);
                        return PluginHttpResponse::json(status as u16, &body);
                    }
                }
                PluginHttpResponse::ok_json(&outcome.output)
            }
            Err(err) => PluginHttpResponse::error(500, format!("wasm route error: {err}")),
        }
    }

    /// Invoke JS `handleEvent(envelope, config)` inside QuickJS-NG WASM sandbox.
    pub async fn call_event(&self, env: EventEnvelope) -> Result<Value, String> {
        let cfg = (*self.config_cell.get()).clone();
        let mut principal = PrincipalContext::system();
        if !env.tenant_id.is_empty() {
            principal.tenant_id = env.tenant_id.clone();
        }
        if !env.user_id.is_empty() {
            principal.user_id = env.user_id.clone();
        }
        let request = PtcRequest {
            program_id: format!("plugin:{}:event:{}", self.plugin_id, env.topic),
            source: self.build_event_harness(),
            input: json!({
                "envelope": env,
                "config": cfg,
            }),
            allowed_tools: self.allowed_host_tools.clone(),
            quota: self.quota.clone(),
        };
        let invoker = EventBusPtcInvoker {
            allowed_host_tools: self.allowed_host_tools.clone(),
            host: self.host.clone(),
            principal,
        };
        let outcome = self
            .ptc
            .execute(&request, &invoker)
            .await
            .map_err(|e| e.to_string())?;
        Ok(outcome.output)
    }
}

#[async_trait]
impl ToolHost for WasmPluginToolHost {
    fn list_tools(&self) -> Vec<String> {
        self.definitions.keys().cloned().collect()
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        self.definitions.get(name).cloned()
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if !self.definitions.contains_key(tool) {
            return Err(CoreError::Tool(format!(
                "plugin '{}' does not provide tool '{tool}'",
                self.plugin_id
            )));
        }
        let arguments: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid JSON arguments for '{tool}': {e}")))?
        };

        let cfg = (*self.config_cell.get()).clone();
        let request = PtcRequest {
            program_id: format!("plugin:{}:{tool}", self.plugin_id),
            source: self.build_tool_harness(),
            input: json!({
                "tool": tool,
                "args": arguments,
                "config": cfg,
            }),
            allowed_tools: self.allowed_host_tools.clone(),
            quota: self.quota.clone(),
        };

        let invoker = EventBusPtcInvoker {
            allowed_host_tools: self.allowed_host_tools.clone(),
            host: self.host.clone(),
            principal: PrincipalContext::system(),
        };
        let outcome = self.ptc.execute(&request, &invoker).await?;
        match outcome.output {
            Value::String(s) => Ok(s),
            other => serde_json::to_string_pretty(&other)
                .map_err(|e| CoreError::Tool(format!("serialize plugin output: {e}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_runtime::{
        PluginRuntimeKind, PluginRuntimeLimits, PluginToolSpec, PrincipalContext,
    };

    #[tokio::test]
    async fn executes_wasm_tool_route_and_event_with_live_config() {
        let dir = std::env::temp_dir().join(format!("agistack-wasm-full-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("index.js"),
            r#"
            async function handleTool(tool, args, config) {
                return { message: `${config.prefix || "Hi"}, ${args.who}!` };
            }
            async function handleRoute(req, config) {
                return { status: 200, body: { echoed: req.body, prefix: config.prefix } };
            }
            async function handleEvent(env, config) {
                return { handled: env.topic, prefix: config.prefix };
            }
            "#,
        )
        .unwrap();

        let spec = PluginRuntimeSpec {
            kind: PluginRuntimeKind::WasmJs,
            entry: Some("index.js".into()),
            tools: vec![PluginToolSpec {
                name: "greet_wasm".into(),
                description: "Greets target".into(),
                input_schema: json!({ "type": "object" }),
                read_only: true,
                mutating: false,
                elevated: false,
            }],
            allowed_host_tools: Vec::new(),
            mcp_servers: Vec::new(),
            limits: PluginRuntimeLimits {
                max_fuel: Some(50_000_000),
                max_wall_ms: Some(5_000),
            },
        };

        let cfg = Arc::new(Volatile::new(json!({ "prefix": "Welcome" })));
        let host = WasmPluginToolHost::from_runtime_spec(
            "demo-wasm",
            &dir,
            &spec,
            Arc::new(WasmtimePtcRuntime::new()),
            Arc::clone(&cfg),
        )
        .unwrap();

        let out = host.call("greet_wasm", r#"{"who":"World"}"#).await.unwrap();
        assert!(out.contains("Welcome, World!"));

        let route_resp = host
            .call_route(PluginHttpRequest {
                method: "POST".into(),
                plugin_id: "demo-wasm".into(),
                relative_path: "/echo".into(),
                full_path: "/api/v1/p/demo-wasm/echo".into(),
                path_params: BTreeMap::new(),
                query: BTreeMap::new(),
                headers: BTreeMap::new(),
                body: br#"{"x":1}"#.to_vec(),
                principal: PrincipalContext::local_desktop(),
                trace_id: "t1".into(),
            })
            .await;
        assert_eq!(route_resp.status, 200);
        let parsed: Value = serde_json::from_slice(&route_resp.body).unwrap();
        assert_eq!(parsed["prefix"], "Welcome");
        assert_eq!(parsed["echoed"]["x"], 1);

        cfg.set(json!({ "prefix": "Hola" }));
        let ev_out = host
            .call_event(EventEnvelope::new(
                "demo.ping",
                "caller",
                &PrincipalContext::local_desktop(),
                json!({}),
            ))
            .await
            .unwrap();
        assert_eq!(ev_out["prefix"], "Hola");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
