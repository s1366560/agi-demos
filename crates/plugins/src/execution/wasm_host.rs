//! Zero-privilege QuickJS-NG WASM Plugin executor powered by `agistack-ptc-wasm`.
//!
//! The adapter binds these callbacks for `wasm_js` plugins.
//! - `handleTool(tool, args, config)` -> invoked via Host Event `tools.invoke.<tool>`
//! - `handleRoute(req, config)` -> invoked via Host Route `/api/v1/p/{plugin_id}{path}`
//! - `handleEvent(envelope, config)` -> invoked via Host Event Bus subscriptions
//! - `handleEventRequest(envelope, config)` -> custom `events.handles` request/reply
//! - `interceptEvent(envelope, config)` -> custom `events.intercepts` waterfall middleware
//! - Frozen async `host.{events,storage,secret}` routed strictly through `ScopedHostApi`
//!   with Fail-Closed `PermissionGrantTable` checks and real caller `PrincipalContext`.

use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use agistack_runtime::host_ports::{JsWarmStats, PreparedJsPlugin};
use agistack_runtime::volatile::VolatileReader;
#[cfg(test)]
use agistack_runtime::Volatile;
use agistack_runtime::{
    EventEnvelope, JsExecQuota, JsExecRequest, JsToolCallOutcome, JsToolInvoker, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2, PluginRuntimeSpec, PluginToolSpec, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, WasmJsExecutorPort,
};
use async_trait::async_trait;
use serde_json::{json, Value};

const HOST_PRELUDE: &str = include_str!("wasm_host/plugin_host.js");
const PLUGIN_DRIVER: &str = include_str!("wasm_host/plugin_driver.js");
mod activation;

/// Shared by the development packager and the runtime.
pub fn plugin_driver(source: &str) -> String {
    let entry = PLUGIN_DRIVER.replacen("/*__PLUGIN_SOURCE__*/", source, 1);
    format!("{HOST_PRELUDE}\n{entry}")
}

pub(crate) fn prepare_plugin(
    ptc: &dyn WasmJsExecutorPort,
    source: &str,
    quota: &JsExecQuota,
    cache_dir: Option<&Path>,
) -> RuntimeResult<Option<Arc<dyn PreparedJsPlugin>>> {
    let wrapped = plugin_driver(source);
    ptc.prepare_js_plugin(source, &wrapped, quota, cache_dir)
}

const HOST_BRIDGE_TOOL: &str = "__agistack_host_api";

struct EventBusPtcInvoker {
    allowed_host_tools: Vec<String>,
    host: Option<ScopedHostApi>,
    principal: PrincipalContext,
}

impl EventBusPtcInvoker {
    async fn invoke_host_bridge(
        &self,
        call_id: &str,
        arguments: Value,
    ) -> RuntimeResult<JsToolCallOutcome> {
        let Some(host) = &self.host else {
            return Err(RuntimeError::Other(
                "PLUGIN_HOST_UNAVAILABLE: host.* API requires an active ScopedHostApi".into(),
            ));
        };
        let op = arguments
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| RuntimeError::Other("host bridge missing 'op'".into()))?;
        let tenant = if self.principal.tenant_id.trim().is_empty() {
            "default"
        } else {
            self.principal.tenant_id.as_str()
        };

        let mut audit_args = arguments.clone();
        let mut is_secret_op = false;

        let result_val: Value = match op {
            "events.publish" => {
                let topic = required_arg_str(&arguments, "topic")?;
                let payload = arguments
                    .get("payload")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let delivered = host
                    .events_publish(&self.principal, topic, payload)
                    .await
                    .map_err(map_runtime_err)?;
                json!({ "delivered": delivered })
            }
            "events.request" => {
                let topic = required_arg_str(&arguments, "topic")?;
                let payload = arguments
                    .get("payload")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                host.events_request(&self.principal, topic, payload)
                    .await
                    .map_err(map_runtime_err)?
            }
            "storage.get" => {
                let key = required_arg_str(&arguments, "key")?;
                host.storage_get(tenant, key)
                    .await
                    .map_err(map_runtime_err)?
                    .unwrap_or(Value::Null)
            }
            "storage.set" => {
                let key = required_arg_str(&arguments, "key")?;
                let value = arguments.get("value").cloned().unwrap_or(Value::Null);
                host.storage_set(tenant, key, value)
                    .await
                    .map_err(map_runtime_err)?;
                json!({ "ok": true })
            }
            "storage.delete" => {
                let key = required_arg_str(&arguments, "key")?;
                let deleted = host
                    .storage_delete(tenant, key)
                    .await
                    .map_err(map_runtime_err)?;
                Value::Bool(deleted)
            }
            "storage.list" => {
                let prefix = arguments
                    .get("prefix")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let keys = host
                    .storage_list(tenant, prefix)
                    .await
                    .map_err(map_runtime_err)?;
                json!(keys)
            }
            "secret.get" => {
                is_secret_op = true;
                let key = required_arg_str(&arguments, "key")?;
                host.secret_get(tenant, key)
                    .await
                    .map_err(map_runtime_err)?
                    .map(Value::String)
                    .unwrap_or(Value::Null)
            }
            "secret.set" => {
                is_secret_op = true;
                let key = required_arg_str(&arguments, "key")?;
                let value = required_arg_str(&arguments, "value")?;
                if let Some(obj) = audit_args.as_object_mut() {
                    obj.insert("value".into(), Value::String("[REDACTED]".into()));
                }
                host.secret_set(tenant, key, value)
                    .await
                    .map_err(map_runtime_err)?;
                json!({ "ok": true })
            }
            "secret.delete" => {
                is_secret_op = true;
                let key = required_arg_str(&arguments, "key")?;
                let deleted = host
                    .secret_delete(tenant, key)
                    .await
                    .map_err(map_runtime_err)?;
                Value::Bool(deleted)
            }
            other => {
                return Err(RuntimeError::Other(format!(
                    "unsupported host bridge operation '{other}'"
                )));
            }
        };

        let preview = if is_secret_op {
            "[REDACTED]".to_string()
        } else {
            result_val.to_string().chars().take(160).collect()
        };

        Ok(JsToolCallOutcome {
            call_id: call_id.to_string(),
            tool: HOST_BRIDGE_TOOL.to_string(),
            arguments: audit_args,
            output: result_val,
            is_error: false,
            result_preview: preview,
        })
    }
}

#[async_trait]
impl JsToolInvoker for EventBusPtcInvoker {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> RuntimeResult<JsToolCallOutcome> {
        if tool == HOST_BRIDGE_TOOL {
            return self.invoke_host_bridge(call_id, arguments).await;
        }
        let allowed = self
            .allowed_host_tools
            .iter()
            .any(|t| t == "*" || t == tool);
        if !allowed {
            return Err(RuntimeError::Other(format!(
                "PLUGIN_TOOL_NOT_ALLOWED: host tool '{tool}' is not permitted for this plugin"
            )));
        }
        let Some(host) = &self.host else {
            return Err(RuntimeError::Other(format!(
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
            .map_err(map_runtime_err)?;
        let output = reply
            .get("output")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| reply.to_string());
        let preview: String = output.chars().take(160).collect();
        Ok(JsToolCallOutcome {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            arguments,
            output: Value::String(output),
            is_error: false,
            result_preview: preview,
        })
    }
}

fn required_arg_str<'a>(args: &'a Value, field: &str) -> RuntimeResult<&'a str> {
    args.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            RuntimeError::Other(format!("host bridge missing required string '{field}'"))
        })
}

fn map_runtime_err(err: RuntimeError) -> RuntimeError {
    match err {
        RuntimeError::PermissionDenied { .. } => {
            RuntimeError::Other(format!("PLUGIN_CAPABILITY_DENIED: {err}"))
        }
        other => RuntimeError::Other(format!("PLUGIN_HOST_ERROR: {other}")),
    }
}

fn is_capability_denied_error(msg: &str) -> bool {
    msg.contains("PLUGIN_CAPABILITY_DENIED")
        || msg.contains("lacks granted host capability")
        || msg.contains("PermissionDenied")
}

#[cfg(test)]
fn non_superadmin_tool_principal() -> PrincipalContext {
    PrincipalContext {
        tenant_id: "default".to_string(),
        user_id: "tool-host".to_string(),
        email: String::new(),
        role: "member".to_string(),
        permissions: BTreeSet::new(),
        auth_method: "tool_host".to_string(),
    }
}

fn scrub_route_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .iter()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            !matches!(
                lower.as_str(),
                "authorization"
                    | "proxy-authorization"
                    | "x-agistack-ipc-secret"
                    | "x-api-key"
                    | "cookie"
                    | "set-cookie"
            )
        })
        .map(|(k, v)| (k.to_ascii_lowercase(), v.clone()))
        .collect()
}

/// Live QuickJS-NG WASM plugin runtime supporting Tools, HTTP Routes, and Events.
#[derive(Clone)]
pub struct WasmPluginToolHost {
    plugin_id: String,
    source_code: String,
    prepared: Option<Arc<dyn PreparedJsPlugin>>,
    definitions: BTreeMap<String, PluginToolSpec>,
    allowed_host_tools: Vec<String>,
    quota: JsExecQuota,
    ptc: Arc<dyn WasmJsExecutorPort>,
    config_cell: VolatileReader<Value>,
    host: Option<ScopedHostApi>,
}

impl WasmPluginToolHost {
    pub fn from_manifest(
        manifest: &PluginManifestV2,
        package_dir: &Path,
        ptc: Arc<dyn WasmJsExecutorPort>,
        config_cell: impl Into<VolatileReader<Value>>,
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
        ptc: Arc<dyn WasmJsExecutorPort>,
        config_cell: impl Into<VolatileReader<Value>>,
    ) -> Result<Self, String> {
        let mut plugin =
            Self::from_runtime_spec_source(plugin_id, package_dir, spec, ptc, config_cell)?;
        plugin.prepared = plugin
            .prepare(&plugin.quota, None)
            .map_err(|e| e.to_string())?;
        Ok(plugin)
    }

    pub(super) fn prepare(
        &self,
        quota: &JsExecQuota,
        signed: Option<&[u8]>,
    ) -> RuntimeResult<Option<Arc<dyn PreparedJsPlugin>>> {
        if let Some(bytes) = signed {
            return self.ptc.prepare_signed_js_plugin(
                &self.source_code,
                &plugin_driver(&self.source_code),
                quota,
                bytes,
            );
        }
        prepare_plugin(self.ptc.as_ref(), &self.source_code, quota, None)
    }

    pub(super) fn with_verified_code(mut self, code: Option<&[u8]>) -> RuntimeResult<Self> {
        self.prepared = self.prepare(&self.quota, code)?;
        Ok(self)
    }

    /// Original one-shot execution, retained for compatibility and benchmarking.
    pub fn from_runtime_spec_source(
        plugin_id: impl Into<String>,
        package_dir: &Path,
        spec: &PluginRuntimeSpec,
        ptc: Arc<dyn WasmJsExecutorPort>,
        config_cell: impl Into<VolatileReader<Value>>,
    ) -> Result<Self, String> {
        let plugin_id = plugin_id.into();
        let entry = spec
            .entry
            .as_deref()
            .ok_or_else(|| format!("wasm_js plugin '{plugin_id}' missing runtime.entry"))?;
        let entry_path = package_dir.join(entry);
        let source_code = std::fs::read_to_string(&entry_path)
            .map_err(|e| format!("read plugin entry '{}': {e}", entry_path.display()))?;
        Self::from_source(plugin_id, source_code, spec, ptc, config_cell)
    }

    pub(crate) fn from_source(
        plugin_id: String,
        source_code: String,
        spec: &PluginRuntimeSpec,
        ptc: Arc<dyn WasmJsExecutorPort>,
        config_cell: impl Into<VolatileReader<Value>>,
    ) -> Result<Self, String> {
        let mut definitions = BTreeMap::new();
        for tool in &spec.tools {
            let mut spec_copy = tool.clone();
            spec_copy.description = format!("[plugin:{plugin_id}] {}", tool.description);
            definitions.insert(tool.name.clone(), spec_copy);
        }

        let mut quota = JsExecQuota::default();
        if let Some(fuel) = spec.limits.max_fuel {
            quota.max_fuel = fuel.clamp(100_000, 500_000_000);
        }
        if let Some(wall_ms) = spec.limits.max_wall_ms {
            quota.max_wall_ms = wall_ms.clamp(100, 30_000);
        }
        if let Some(memory) = spec.limits.max_memory_bytes {
            if !(1_048_576..=268_435_456).contains(&memory) {
                return Err("invalid wasm_js memory limit".into());
            }
            quota.max_memory_bytes = memory;
        }

        Ok(Self {
            plugin_id,
            source_code,
            prepared: None,
            definitions,
            allowed_host_tools: spec.allowed_host_tools.clone(),
            quota,
            ptc,
            config_cell: config_cell.into(),
            host: None,
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn tool_definitions_list(&self) -> Vec<PluginToolSpec> {
        self.definitions.values().cloned().collect()
    }

    fn effective_ptc_allowed_tools(&self) -> Vec<String> {
        let mut allowed = self.allowed_host_tools.clone();
        if !allowed.iter().any(|t| t == HOST_BRIDGE_TOOL) {
            allowed.push(HOST_BRIDGE_TOOL.to_string());
        }
        allowed
    }

    fn wrap_with_host_prelude(&self, footer: &str) -> String {
        let combined_body = format!("{}\n\n{footer}", self.source_code);
        let body_literal = serde_json::to_string(&combined_body)
            .unwrap_or_else(|_| "\"\"".to_string())
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        format!(
            r#"{HOST_PRELUDE}
const AsyncFunction = Object.getPrototypeOf(async function () {{}}).constructor;
const fn = new AsyncFunction("tools", "host", "input", {body_literal});
return await fn(globalThis.tools, globalThis.host, input);"#
        )
    }

    pub fn warm_stats(&self) -> Option<JsWarmStats> {
        self.prepared.as_ref().map(|p| p.stats())
    }

    pub async fn dispose(&self) {
        if let Some(plugin) = &self.prepared {
            plugin.dispose().await;
        }
    }

    fn source(&self, fallback: fn(&Self) -> String) -> String {
        if self.prepared.is_some() {
            String::new()
        } else {
            fallback(self)
        }
    }

    async fn execute(
        &self,
        kind: &'static str,
        request: &JsExecRequest,
        invoker: &EventBusPtcInvoker,
    ) -> RuntimeResult<agistack_runtime::JsExecOutcome> {
        match &self.prepared {
            Some(plugin) => {
                plugin
                    .invoke(kind, request, &invoker.principal, invoker)
                    .await
            }
            None => self.ptc.execute(request, invoker).await,
        }
    }

    fn build_tool_harness(&self) -> String {
        self.wrap_with_host_prelude(
            r#"const __plugin_tool = input.tool;
const __plugin_args = input.args || {};
const __plugin_cfg = input.config || {};
if (globalThis.agistackPlugin && typeof globalThis.agistackPlugin.execute === 'function') {
    return await globalThis.agistackPlugin.execute(__plugin_tool, __plugin_args, __plugin_cfg);
}
if (typeof handleTool === 'function') {
    return await handleTool(__plugin_tool, __plugin_args, __plugin_cfg);
}
throw new Error('Plugin entry must define handleTool(tool, args, config)');"#,
        )
    }

    fn build_route_harness(&self) -> String {
        self.wrap_with_host_prelude(
            r#"const __req = input.request || {};
const __cfg = input.config || {};
if (typeof handleRoute === 'function') {
    return await handleRoute(__req, __cfg);
}
throw new Error('Plugin entry does not define handleRoute(req, config)');"#,
        )
    }

    fn build_event_harness(&self) -> String {
        self.wrap_with_host_prelude(
            r#"const __env = input.envelope || {};
const __cfg = input.config || {};
if (typeof handleEvent === 'function') {
    return await handleEvent(__env, __cfg);
}
return null;"#,
        )
    }

    fn build_event_request_harness(&self) -> String {
        self.wrap_with_host_prelude(
            r#"const __env = input.envelope || {};
const __cfg = input.config || {};
if (typeof handleEventRequest === 'function') {
    return await handleEventRequest(__env, __cfg);
}
if (typeof handleRequest === 'function') {
    return await handleRequest(__env, __cfg);
}
if (typeof handleEvent === 'function') {
    return await handleEvent(__env, __cfg);
}
throw new Error('Plugin entry does not define handleEventRequest/handleRequest/handleEvent');"#,
        )
    }

    fn build_event_intercept_harness(&self) -> String {
        self.wrap_with_host_prelude(
            r#"const __env = input.envelope || {};
const __cfg = input.config || {};
if (typeof interceptEvent === 'function') {
    return await interceptEvent(__env, __cfg);
}
if (typeof handleIntercept === 'function') {
    return await handleIntercept(__env, __cfg);
}
if (typeof handleEvent === 'function') {
    return await handleEvent(__env, __cfg);
}
return null;"#,
        )
    }

    /// Invoke JS `handleTool(tool, args, config)` with an explicit caller `PrincipalContext`.
    pub async fn call_tool_with_principal(
        &self,
        tool: &str,
        input_json: &str,
        principal: PrincipalContext,
    ) -> RuntimeResult<String> {
        if !self.definitions.contains_key(tool) {
            return Err(RuntimeError::Other(format!(
                "plugin '{}' does not provide tool '{tool}'",
                self.plugin_id
            )));
        }
        let arguments: Value = if input_json.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(input_json).map_err(|e| {
                RuntimeError::Other(format!("invalid JSON arguments for '{tool}': {e}"))
            })?
        };

        let cfg = (*self.config_cell.get()).clone();
        let request = JsExecRequest {
            program_id: format!("plugin:{}:{tool}", self.plugin_id),
            source: self.source(Self::build_tool_harness),
            input: json!({
                "tool": tool,
                "args": arguments,
                "config": cfg,
                "principal": {
                    "tenant_id": principal.tenant_id,
                    "user_id": principal.user_id,
                    "role": principal.role,
                },
            }),
            allowed_tools: self.effective_ptc_allowed_tools(),
            quota: self.quota.clone(),
        };

        let invoker = EventBusPtcInvoker {
            allowed_host_tools: self.allowed_host_tools.clone(),
            host: self.host.clone(),
            principal,
        };
        let outcome = self.execute("tool", &request, &invoker).await?;
        match outcome.output {
            Value::String(s) => Ok(s),
            other => serde_json::to_string_pretty(&other)
                .map_err(|e| RuntimeError::Other(format!("serialize plugin output: {e}"))),
        }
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
        let safe_headers = scrub_route_headers(&req.headers);
        let request = JsExecRequest {
            program_id: format!("plugin:{}:route:{}", self.plugin_id, req.relative_path),
            source: self.source(Self::build_route_harness),
            input: json!({
                "request": {
                    "method": req.method,
                    "path": req.relative_path,
                    "params": req.path_params,
                    "query": req.query,
                    "headers": safe_headers,
                    "body": body_json,
                    "principal": {
                        "tenant_id": req.principal.tenant_id,
                        "user_id": req.principal.user_id,
                        "role": req.principal.role,
                    }
                },
                "config": cfg,
            }),
            allowed_tools: self.effective_ptc_allowed_tools(),
            quota: self.quota.clone(),
        };

        let invoker = EventBusPtcInvoker {
            allowed_host_tools: self.allowed_host_tools.clone(),
            host: self.host.clone(),
            principal: req.principal,
        };
        match self.execute("route", &request, &invoker).await {
            Ok(outcome) => {
                if let Some(obj) = outcome.output.as_object() {
                    if let Some(status) = obj.get("status").and_then(Value::as_u64) {
                        let body = obj.get("body").cloned().unwrap_or(Value::Null);
                        let mut resp = PluginHttpResponse::json(status as u16, &body);
                        if let Some(headers) = obj.get("headers").and_then(Value::as_object) {
                            for (name, val) in headers {
                                let lower = name.trim().to_ascii_lowercase();
                                if lower.is_empty()
                                    || matches!(
                                        lower.as_str(),
                                        "content-length"
                                            | "transfer-encoding"
                                            | "connection"
                                            | "host"
                                            | "set-cookie"
                                    )
                                {
                                    continue;
                                }
                                if let Some(v) = val.as_str() {
                                    if !v.bytes().any(|b| b == b'\r' || b == b'\n') {
                                        resp.headers.insert(lower, v.to_string());
                                    }
                                }
                            }
                        }
                        return resp;
                    }
                }
                PluginHttpResponse::ok_json(&outcome.output)
            }
            Err(err) => {
                let msg = err.to_string();
                let status = if is_capability_denied_error(&msg) {
                    403
                } else {
                    500
                };
                PluginHttpResponse::error(status, format!("wasm route error: {msg}"))
            }
        }
    }

    /// Invoke JS `handleEvent(envelope, config)` using real caller principal (`env.to_principal()`).
    pub async fn call_event(&self, env: EventEnvelope) -> Result<Value, String> {
        self.execute_event_harness("event", self.source(Self::build_event_harness), env)
            .await
    }

    /// Invoke JS `handleEventRequest`/`handleRequest`/`handleEvent` for custom `events.handles`.
    pub async fn call_event_request(&self, env: EventEnvelope) -> Result<Value, String> {
        self.execute_event_harness(
            "event-req",
            self.source(Self::build_event_request_harness),
            env,
        )
        .await
    }

    /// Invoke JS `interceptEvent`/`handleIntercept`/`handleEvent` for custom `events.intercepts`.
    pub async fn call_event_intercept(&self, env: EventEnvelope) -> Result<Value, String> {
        self.execute_event_harness(
            "event-ic",
            self.source(Self::build_event_intercept_harness),
            env,
        )
        .await
    }

    async fn execute_event_harness(
        &self,
        kind: &'static str,
        source: String,
        env: EventEnvelope,
    ) -> Result<Value, String> {
        let cfg = (*self.config_cell.get()).clone();
        let principal = env.to_principal();
        let request = JsExecRequest {
            program_id: format!("plugin:{}:{kind}:{}", self.plugin_id, env.topic),
            source,
            input: json!({
                "envelope": env,
                "config": cfg,
            }),
            allowed_tools: self.effective_ptc_allowed_tools(),
            quota: self.quota.clone(),
        };
        let invoker = EventBusPtcInvoker {
            allowed_host_tools: self.allowed_host_tools.clone(),
            host: self.host.clone(),
            principal,
        };
        let outcome = self
            .execute(kind, &request, &invoker)
            .await
            .map_err(|e| e.to_string())?;
        Ok(outcome.output)
    }
}

#[cfg(test)]
#[async_trait]
impl agistack_core::ports::ToolHost for WasmPluginToolHost {
    fn list_tools(&self) -> Vec<String> {
        self.definitions.keys().cloned().collect()
    }

    fn tool_definition(
        &self,
        name: &str,
    ) -> Option<agistack_core::tool_definition::ToolDefinition> {
        self.definitions.get(name).map(|spec| {
            agistack_core::tool_definition::ToolDefinition::new(
                spec.name.clone(),
                spec.description.clone(),
                spec.input_schema.clone(),
            )
        })
    }

    async fn call(&self, tool: &str, input_json: &str) -> agistack_core::ports::CoreResult<String> {
        self.call_tool_with_principal(tool, input_json, non_superadmin_tool_principal())
            .await
            .map_err(|e| agistack_core::ports::CoreError::Tool(e.to_string()))
    }
}

#[cfg(test)]
#[path = "wasm_host_tests.rs"]
mod tests;

#[cfg(test)]
mod warm_tests;

#[cfg(test)]
mod activation_tests;
