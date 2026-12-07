//! Wasmtime-backed native PTC runtime enforcing fuel, epoch, linear memory,
//! and host-tool allowlists + call count ceilings (ADR-0014).

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::channel::{mpsc, oneshot};
use futures::StreamExt;
use serde_json::{json, Value};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

use agistack_core::agent::{
    cap_ptc_output, PtcOutcome, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
};
use agistack_core::ports::{CoreError, CoreResult};

struct HostCallRequest {
    call_id: String,
    tool: String,
    arguments: Value,
    reply: oneshot::Sender<CoreResult<PtcToolCallRecord>>,
}

struct PtcStoreState {
    limits: StoreLimits,
    bridge: Arc<Mutex<HostBridge>>,
}

struct HostBridge {
    program_id: String,
    allowed: BTreeSet<String>,
    max_tool_calls: usize,
    call_tx: mpsc::UnboundedSender<HostCallRequest>,
    records: Vec<PtcToolCallRecord>,
    last_error: Option<String>,
}

/// Executes WASM/WAT guest programs that invoke host tools via `"env"."host_call_tool"`.
#[derive(Debug, Default, Clone)]
pub struct WasmtimePtcRuntime;

impl WasmtimePtcRuntime {
    pub fn new() -> Self {
        Self
    }

    fn ptc_engine() -> CoreResult<Engine> {
        let mut config = Config::new();
        #[cfg(target_os = "macos")]
        config.macos_use_mach_ports(false);
        config.consume_fuel(true);
        config.epoch_interruption(true);
        Engine::new(&config).map_err(|e| CoreError::Tool(format!("wasmtime ptc engine: {e:#}")))
    }

    pub async fn execute_with_arc_invoker(
        &self,
        request: &PtcRequest,
        invoker: Arc<dyn PtcToolInvoker>,
    ) -> CoreResult<PtcOutcome> {
        self.execute(request, invoker.as_ref()).await
    }

    fn run_guest_blocking(
        request: PtcRequest,
        call_tx: mpsc::UnboundedSender<HostCallRequest>,
    ) -> CoreResult<PtcOutcome> {
        let engine = Self::ptc_engine()?;
        let module = Module::new(&engine, request.source.as_bytes())
            .map_err(|e| CoreError::Tool(format!("wasmtime ptc compile: {e:#}")))?;

        let bridge = Arc::new(Mutex::new(HostBridge {
            program_id: request.program_id.clone(),
            allowed: request.allowed_tools.iter().cloned().collect(),
            max_tool_calls: request.quota.max_tool_calls,
            call_tx,
            records: Vec::new(),
            last_error: None,
        }));

        let mut store = Store::new(
            &engine,
            PtcStoreState {
                limits: StoreLimitsBuilder::new()
                    .memory_size(request.quota.max_memory_bytes)
                    .instances(1)
                    .tables(1)
                    .memories(1)
                    .trap_on_grow_failure(true)
                    .build(),
                bridge: Arc::clone(&bridge),
            },
        );
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(request.quota.max_fuel)
            .map_err(|e| CoreError::Tool(format!("set_fuel: {e:#}")))?;
        store.set_epoch_deadline(u64::MAX);

        let mut linker: Linker<PtcStoreState> = Linker::new(&engine);
        linker
            .func_wrap(
                "env",
                "host_call_tool",
                |mut caller: Caller<'_, PtcStoreState>, ptr: i32, len: i32| -> i32 {
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return -1;
                    };
                    if ptr < 0 || len < 0 {
                        return -2;
                    }
                    let mut buf = vec![0u8; len as usize];
                    if mem.read(&caller, ptr as usize, &mut buf).is_err() {
                        return -3;
                    }
                    let Ok(req_json) = serde_json::from_slice::<Value>(&buf) else {
                        return -4;
                    };
                    let tool = req_json
                        .get("tool")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default()
                        .to_string();
                    let arguments = req_json.get("arguments").cloned().unwrap_or(json!({}));

                    let bridge_arc = Arc::clone(&caller.data().bridge);
                    let (call_id, call_tx) = {
                        let mut guard = match bridge_arc.lock() {
                            Ok(g) => g,
                            Err(_) => return -5,
                        };
                        if !guard.allowed.is_empty() && !guard.allowed.contains(&tool) {
                            guard.last_error = Some(format!("PTC_TOOL_NOT_ALLOWED: {tool}"));
                            return -10;
                        }
                        if guard.records.len() >= guard.max_tool_calls {
                            guard.last_error = Some(format!(
                                "PTC_TOOL_CALL_LIMIT: exceeded max_tool_calls={}",
                                guard.max_tool_calls
                            ));
                            return -11;
                        }
                        let call_id = format!("{}-{}", guard.program_id, guard.records.len() + 1);
                        (call_id, guard.call_tx.clone())
                    };

                    let (reply_tx, reply_rx) = oneshot::channel();
                    if call_tx
                        .unbounded_send(HostCallRequest {
                            call_id,
                            tool,
                            arguments,
                            reply: reply_tx,
                        })
                        .is_err()
                    {
                        return -13;
                    }
                    let outcome = match futures::executor::block_on(reply_rx) {
                        Ok(res) => res,
                        Err(_) => Err(CoreError::Tool("host_call_tool channel closed".into())),
                    };

                    let mut guard = match bridge_arc.lock() {
                        Ok(g) => g,
                        Err(_) => return -5,
                    };
                    match outcome {
                        Ok(rec) => {
                            let val = rec
                                .output
                                .get("value")
                                .and_then(|v| v.as_i64())
                                .unwrap_or(1) as i32;
                            guard.records.push(rec);
                            val
                        }
                        Err(e) => {
                            guard.last_error = Some(e.to_string());
                            -12
                        }
                    }
                },
            )
            .map_err(|e| CoreError::Tool(format!("linker host_call_tool: {e:#}")))?;

        let instance = linker
            .instantiate(&mut store, &module)
            .map_err(|e| CoreError::Tool(format!("wasmtime ptc instantiate: {e:#}")))?;
        let run = instance
            .get_typed_func::<i32, i32>(&mut store, "run")
            .map_err(|e| CoreError::Tool(format!("missing export run(i32)->i32: {e:#}")))?;
        let arg = request.input.as_i64().unwrap_or(0) as i32;

        let call_res = run.call(&mut store, arg);
        let fuel_left = store.get_fuel().unwrap_or(0);
        let fuel_used = request.quota.max_fuel.saturating_sub(fuel_left);

        let guard = bridge
            .lock()
            .map_err(|_| CoreError::Tool("ptc bridge lock poisoned".into()))?;
        if let Some(err) = &guard.last_error {
            return Err(CoreError::Tool(err.clone()));
        }
        let result_code = call_res.map_err(crate::map_trap)?;
        let (output, output_truncated) = cap_ptc_output(
            json!({ "code": result_code }),
            request.quota.max_output_bytes,
        );

        Ok(PtcOutcome {
            output,
            output_truncated,
            tool_calls_used: guard.records.len(),
            fuel_used,
            tool_records: guard.records.clone(),
            spill_id: None,
        })
    }
}

#[async_trait]
impl PtcRuntimePort for WasmtimePtcRuntime {
    fn runtime_name(&self) -> &'static str {
        "wasmtime"
    }

    async fn execute(
        &self,
        request: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome> {
        if request.quota.max_fuel == 0 || request.quota.max_memory_bytes < 64 * 1024 {
            return Err(CoreError::Tool(
                "wasmtime PTC quota requires positive fuel and at least 64KiB memory".into(),
            ));
        }

        let req_owned = request.clone();
        let (call_tx, mut call_rx) = mpsc::unbounded::<HostCallRequest>();
        let worker = std::thread::spawn(move || Self::run_guest_blocking(req_owned, call_tx));

        while let Some(call) = call_rx.next().await {
            let outcome = invoker
                .invoke_tool(&call.call_id, &call.tool, call.arguments)
                .await;
            let _ = call.reply.send(outcome);
        }

        worker
            .join()
            .map_err(|_| CoreError::Tool("wasmtime PTC worker thread panicked".into()))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::PtcQuota;
    use futures::executor::block_on;

    struct EchoToolInvoker;
    #[async_trait]
    impl PtcToolInvoker for EchoToolInvoker {
        async fn invoke_tool(
            &self,
            call_id: &str,
            tool: &str,
            arguments: Value,
        ) -> CoreResult<PtcToolCallRecord> {
            Ok(PtcToolCallRecord {
                call_id: call_id.to_string(),
                tool: tool.to_string(),
                arguments,
                output: json!({ "value": 42 }),
                is_error: false,
                result_preview: "42".into(),
            })
        }
    }

    const HOST_CALL_WAT: &str = r#"
        (module
            (import "env" "host_call_tool" (func $host_call (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "{\"tool\":\"read\",\"arguments\":{\"path\":\"a\"}}")
            (func (export "run") (param $x i32) (result i32)
                (i32.add (call $host_call (i32.const 0) (i32.const 40)) (local.get $x))
            )
        )
    "#;

    const LOOP_WAT: &str = r#"
        (module
            (memory (export "memory") 1)
            (func (export "run") (param i32) (result i32)
                (loop $l
                    (br $l)
                )
                (i32.const 0)
            )
        )
    "#;

    const OOM_WAT: &str = r#"
        (module
            (memory (export "memory") 1 64)
            (func (export "run") (param i32) (result i32)
                (if (i32.lt_s (memory.grow (i32.const 32)) (i32.const 0))
                    (then (unreachable))
                )
                (i32.const 1)
            )
        )
    "#;

    #[test]
    fn wasmtime_ptc_invokes_allowed_host_tool_and_enforces_fuel_oom_and_allowlist() {
        let rt = WasmtimePtcRuntime::new();
        let port: &dyn PtcRuntimePort = &rt;
        let invoker = EchoToolInvoker;

        let ok_req = PtcRequest {
            program_id: "wasm-1".into(),
            source: HOST_CALL_WAT.into(),
            input: json!(5),
            allowed_tools: vec!["read".into()],
            quota: PtcQuota::default(),
        };
        let out = block_on(port.execute(&ok_req, &invoker)).unwrap();
        assert_eq!(out.output["code"], 47);
        assert_eq!(out.tool_calls_used, 1);

        let denied_req = PtcRequest {
            allowed_tools: vec!["grep".into()],
            ..ok_req.clone()
        };
        let deny_err = block_on(port.execute(&denied_req, &invoker)).unwrap_err();
        assert!(deny_err.to_string().contains("PTC_TOOL_NOT_ALLOWED"));

        let loop_req = PtcRequest {
            program_id: "wasm-loop".into(),
            source: LOOP_WAT.into(),
            input: Value::Null,
            allowed_tools: vec![],
            quota: PtcQuota {
                max_fuel: 500,
                ..PtcQuota::default()
            },
        };
        let loop_err = block_on(port.execute(&loop_req, &invoker)).unwrap_err();
        assert!(loop_err.to_string().contains("wasm trap"));

        let oom_req = PtcRequest {
            program_id: "wasm-oom".into(),
            source: OOM_WAT.into(),
            input: Value::Null,
            allowed_tools: vec![],
            quota: PtcQuota {
                max_memory_bytes: 64 * 1024,
                ..PtcQuota::default()
            },
        };
        let oom_err = block_on(port.execute(&oom_req, &invoker)).unwrap_err();
        let oom_msg = oom_err.to_string();
        assert!(
            oom_msg.contains("memory")
                || oom_msg.contains("resource")
                || oom_msg.contains("wasm trap"),
            "expected memory quota trap, got: {oom_msg}"
        );
    }
}
