//! Zero-privilege `agistack.ptc-wasm` plugin owning `WasmtimePtcRuntime` and
//! `run_code` exclusively over `HostEventBus` (`tools.catalog` + `tools.invoke.run_code`).
//!
//! Disabling `agistack.ptc-wasm` immediately removes `run_code` from the tool catalog
//! and fails closed on invocation; nested tool calls route back through the ephemeral
//! `ptc.callback.<uuid>` topic so `ToolExecutionPipeline` enforces identical guards.

use agistack_plugin_sdk::native::{
    route_handler, PluginFactory, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, AGENT_RUNTIME_PLUGIN_ID, TOPIC_TOOLS_CATALOG,
};
use agistack_core::agent::ptc::{
    PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_ptc_wasm_contracts::RUN_CODE_TOOL;
use async_trait::async_trait;
use serde_json::{json, Value};

pub const PTC_PLUGIN_ID: &str = "agistack.ptc-wasm";

struct EventBusPtcCallbackInvoker {
    host: ScopedHostApi,
    principal: PrincipalContext,
    callback_topic: Option<String>,
}

#[async_trait]
impl PtcToolInvoker for EventBusPtcCallbackInvoker {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord> {
        let Some(topic) = self.callback_topic.as_deref() else {
            return Err(CoreError::Tool(format!(
                "PTC_CALLBACK_REQUIRED: nested tool '{tool}' requires an authorized Host callback topic"
            )));
        };
        let reply = self
            .host
            .events_request_to(
                &self.principal,
                AGENT_RUNTIME_PLUGIN_ID,
                topic,
                json!({
                    "call_id": call_id,
                    "tool": tool,
                    "arguments": arguments,
                }),
            )
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        serde_json::from_value::<PtcToolCallRecord>(reply)
            .map_err(|e| CoreError::Tool(format!("malformed PTC callback record: {e}")))
    }
}

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid PTC policy result".into())
}

async fn ask(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    op: &str,
    data: Value,
) -> RuntimeResult<Value> {
    if host.has_stream_policy() {
        host.stream_policy(caller, op, data).await
    } else {
        crate::policy::dispatch(op, data).ok_or_else(invalid)
    }
}

// A package can drop capabilities. It cannot enlarge a nested call's authority.
fn narrow(maximum: &[String], selected: &Value) -> RuntimeResult<Vec<String>> {
    let mut remaining: BTreeSet<_> = maximum.iter().map(String::as_str).collect();
    selected
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|tool| remaining.remove(*tool))
                .map(str::to_owned)
                .ok_or_else(invalid)
        })
        .collect()
}

pub struct PtcWasmPlugin {
    ptc: Arc<dyn PtcRuntimePort>,
}

impl PtcWasmPlugin {
    pub fn new(ptc: Arc<dyn PtcRuntimePort>) -> Self {
        Self { ptc }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut manifest = crate::manifest();
        manifest.runtime.parallel = false;
        manifest
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for PtcWasmPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.routes_register(
            "GET",
            "/status",
            route_handler(|_| async {
                PluginHttpResponse::ok_json(
                    &json!({ "ready": true, "engine": "wasmtime+quickjs-ng" }),
                )
            }),
        )?;

        let catalog_host = host.clone();
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            25,
            Arc::new(move |mut env, next| {
                let host = catalog_host.clone();
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if !tools
                        .iter()
                        .any(|t| t.get("name").and_then(Value::as_str) == Some(RUN_CODE_TOOL))
                    {
                        let def =
                            ask(&host, &env.to_principal(), "ptc.catalog", Value::Null).await?;
                        let description = def["description"].as_str().ok_or_else(invalid)?;
                        let schema = def["input_schema"].as_object().ok_or_else(invalid)?;
                        tools.push(json!({
                            "plugin_id": PTC_PLUGIN_ID,
                            "name": RUN_CODE_TOOL,
                            "description": description,
                            "input_schema": schema,
                            "read_only":false,"mutating":true,"elevated":true
                        }));
                    }
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        let ptc = Arc::clone(&self.ptc);
        let host_c = host.clone();
        host.events_handle(
            tool_invoke_topic(RUN_CODE_TOOL),
            Arc::new(move |env| {
                let ptc_inner = Arc::clone(&ptc);
                let host_inner = host_c.clone();
                Box::pin(async move {
                    let caller = env.to_principal();
                    let args = env
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| env.payload.clone());
                    let source = args
                        .get("source")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            RuntimeError::Other("run_code requires non-empty 'source'".into())
                        })?
                        .to_string();
                    let program_id = args
                        .get("program_id")
                        .or_else(|| env.payload.get("program_id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("ptc-{}", uuid::Uuid::new_v4()));

                    let callback_topic = env
                        .payload
                        .get("callback_topic")
                        .and_then(Value::as_str)
                        .filter(|s| {
                            env.source_plugin == AGENT_RUNTIME_PLUGIN_ID
                                && s.strip_prefix("ptc.callback.").is_some_and(|id| {
                                    id.len() == 32 && uuid::Uuid::parse_str(id).is_ok()
                                })
                        })
                        .map(str::to_string);

                    let maximum = resolve_effective_allowed_tools(
                        callback_topic.as_deref(),
                        env.payload.get("host_allowed_tools"),
                        args.get("allowed_tools"),
                    );

                    let plan = ask(
                        &host_inner,
                        &caller,
                        "ptc.prepare",
                        json!({"arguments":args,"tools":maximum}),
                    )
                    .await?;
                    if plan["source"] != source {
                        return Err(invalid());
                    }
                    let input = plan["input"].clone();
                    let allowed_tools = narrow(&maximum, &plan["tools"])?;
                    let mut quota = PtcQuota::default();
                    if let Some(max_calls) = env
                        .payload
                        .get("max_tool_calls")
                        .or_else(|| args.get("max_tool_calls"))
                        .and_then(Value::as_u64)
                    {
                        quota.max_tool_calls = (max_calls as usize).clamp(1, 64);
                    }
                    if callback_topic.is_none() || allowed_tools.is_empty() {
                        quota.max_tool_calls = 0;
                    }

                    let req = PtcRequest {
                        program_id,
                        source,
                        input,
                        allowed_tools,
                        quota,
                    };
                    let invoker = EventBusPtcCallbackInvoker {
                        host: host_inner.clone(),
                        principal: caller.clone(),
                        callback_topic,
                    };
                    let outcome = ptc_inner
                        .execute(&req, &invoker)
                        .await
                        .map_err(|e| RuntimeError::Other(e.to_string()))?;

                    Ok(json!({
                        "output": ask(&host_inner,&caller,"ptc.output",outcome.output).await?,
                        "output_truncated": outcome.output_truncated,
                        "tool_calls_used": outcome.tool_calls_used,
                        "fuel_used": outcome.fuel_used,
                        "tool_records": outcome.tool_records,
                        "ptc_records": outcome.tool_records,
                        "spill_id": outcome.spill_id,
                    }))
                })
            }),
        )?;

        Ok(())
    }
}

pub struct PtcWasmFactory {
    ptc: Arc<dyn PtcRuntimePort>,
}

impl PtcWasmFactory {
    pub fn new(ptc: Arc<dyn PtcRuntimePort>) -> Self {
        Self { ptc }
    }
}

impl PluginFactory for PtcWasmFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn manifest(&self) -> PluginManifestV2 {
        PtcWasmPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(PtcWasmPlugin::new(Arc::clone(&self.ptc)))
    }
}

/// Fail-closed effective tool allowlist for `run_code`:
/// - Returns empty whenever `callback_topic` is `None` or `host_allowed_tools` is absent/empty.
/// - When `arguments.allowed_tools` is omitted (`None`) or `null`, inherits `host_allowed_tools`
///   minus `"run_code"`.
/// - When `arguments.allowed_tools` is an array (including `[]`), returns strictly the
///   deduplicated intersection with `host_allowed_tools` minus `"run_code"` (preserving caller order).
/// - When `arguments.allowed_tools` is any malformed non-array JSON value, fails closed to empty.
/// - Always strips `"run_code"` to prevent recursion.
fn resolve_effective_allowed_tools(
    callback_topic: Option<&str>,
    host_allowed: Option<&Value>,
    args_allowed: Option<&Value>,
) -> Vec<String> {
    if callback_topic.is_none() {
        return Vec::new();
    }
    let Some(host_arr) = host_allowed.and_then(Value::as_array) else {
        return Vec::new();
    };
    let host_set: BTreeSet<&str> = host_arr
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| *name != RUN_CODE_TOOL)
        .collect();
    if host_set.is_empty() {
        return Vec::new();
    }
    match args_allowed {
        None | Some(Value::Null) => host_set.into_iter().map(str::to_string).collect(),
        Some(Value::Array(req_arr)) => {
            let mut seen = BTreeSet::new();
            req_arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|name| *name != RUN_CODE_TOOL && host_set.contains(name))
                .filter(|name| seen.insert(*name))
                .map(str::to_string)
                .collect()
        }
        Some(_) => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_callbacks_cannot_expand_the_outer_grant() {
        let maximum = vec!["read".to_owned()];
        assert_eq!(narrow(&maximum, &json!(["read"])).unwrap(), maximum);
        for input in [
            json!(["bash"]),
            json!(["read", "read"]),
            json!(["run_code"]),
            Value::Null,
        ] {
            assert!(narrow(&maximum, &input).is_err());
        }
    }

    #[test]
    fn resolve_effective_allowed_tools_fails_closed_without_callback_or_host_allowlist() {
        let args = json!(["list", "bash"]);
        let host = json!(["list", "read"]);
        assert!(resolve_effective_allowed_tools(None, Some(&host), Some(&args)).is_empty());
        assert!(
            resolve_effective_allowed_tools(Some("ptc.callback.abc"), None, Some(&args),)
                .is_empty()
        );
        assert!(resolve_effective_allowed_tools(
            Some("ptc.callback.abc"),
            Some(&json!([])),
            Some(&args),
        )
        .is_empty());
    }

    #[test]
    fn resolve_effective_allowed_tools_strictly_intersects_and_strips_run_code() {
        let host = json!(["list", "read", "run_code"]);
        let args = json!(["read", "bash", "run_code", "read"]);
        assert_eq!(
            resolve_effective_allowed_tools(Some("ptc.callback.1"), Some(&host), Some(&args)),
            vec!["read".to_string()]
        );

        // Omitted or null arguments.allowed_tools inherits host allowlist minus run_code.
        assert_eq!(
            resolve_effective_allowed_tools(Some("ptc.callback.1"), Some(&host), None),
            vec!["list".to_string(), "read".to_string()]
        );
        assert_eq!(
            resolve_effective_allowed_tools(
                Some("ptc.callback.1"),
                Some(&host),
                Some(&Value::Null),
            ),
            vec!["list".to_string(), "read".to_string()]
        );

        // Explicit empty [] MUST fail closed to empty (never widens to host allowlist).
        assert!(resolve_effective_allowed_tools(
            Some("ptc.callback.1"),
            Some(&host),
            Some(&json!([])),
        )
        .is_empty());

        // Malformed non-array arguments.allowed_tools MUST fail closed to empty.
        for malformed in [json!("all"), json!(true), json!(42), json!({"read": true})] {
            assert!(
                resolve_effective_allowed_tools(
                    Some("ptc.callback.1"),
                    Some(&host),
                    Some(&malformed)
                )
                .is_empty(),
                "malformed allowed_tools {malformed} must fail closed"
            );
        }

        // Disjoint args.allowed_tools yields empty (never escalates to host list).
        assert!(resolve_effective_allowed_tools(
            Some("ptc.callback.1"),
            Some(&host),
            Some(&json!(["bash"])),
        )
        .is_empty());
    }
}
