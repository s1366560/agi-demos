//! Thin Host capability seam (`host.ptc.eval`) exposing the host's
//! `WasmtimePtcRuntime` to the portable `agistack.ptc-wasm` `wasm_module` plugin.

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use agistack_core::agent::ptc::{
    PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, PrincipalContext, RuntimeError};
use async_trait::async_trait;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_PTC_EVAL: &str = "host.ptc.eval";
const RUN_CODE_TOOL: &str = "run_code";

struct BusPtcInvoker {
    manager: Weak<PluginManager>,
    principal: PrincipalContext,
    callback_topic: Option<String>,
}

#[async_trait]
impl PtcToolInvoker for BusPtcInvoker {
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
        let Some(mgr) = self.manager.upgrade() else {
            return Err(CoreError::Tool("host plugin manager shut down".into()));
        };
        let reply = mgr
            .kernel()
            .events()
            .request(EventEnvelope::new(
                topic,
                "host",
                &self.principal,
                json!({
                    "call_id": call_id,
                    "tool": tool,
                    "arguments": arguments,
                }),
            ))
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        serde_json::from_value::<PtcToolCallRecord>(reply)
            .map_err(|e| CoreError::Tool(format!("malformed PTC callback record: {e}")))
    }
}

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

pub(crate) fn register_host_ptc_seam(manager: &Arc<PluginManager>, ptc: Arc<WasmtimePtcRuntime>) {
    let weak = Arc::downgrade(manager);
    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_PTC_EVAL,
        Arc::new(move |env| {
            let ptc = Arc::clone(&ptc);
            let manager_weak = weak.clone();
            Box::pin(async move {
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
                let input = args.get("input").cloned().unwrap_or(Value::Null);
                let callback_topic = env
                    .payload
                    .get("callback_topic")
                    .and_then(Value::as_str)
                    .filter(|s| s.starts_with("ptc.callback."))
                    .map(str::to_string);
                let allowed_tools = resolve_effective_allowed_tools(
                    callback_topic.as_deref(),
                    env.payload.get("host_allowed_tools"),
                    args.get("allowed_tools"),
                );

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

                let invoker = BusPtcInvoker {
                    manager: manager_weak,
                    principal: env.to_principal(),
                    callback_topic,
                };
                let request = PtcRequest {
                    program_id,
                    source,
                    input,
                    allowed_tools,
                    quota,
                };
                let outcome = ptc
                    .execute(&request, &invoker)
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                Ok(json!({
                    "output": outcome.output,
                    "output_truncated": outcome.output_truncated,
                    "tool_calls_used": outcome.tool_calls_used,
                    "fuel_used": outcome.fuel_used,
                    "tool_records": outcome.tool_records,
                    "ptc_records": outcome.tool_records,
                    "spill_id": outcome.spill_id,
                }))
            })
        }),
        effects,
    );
}
