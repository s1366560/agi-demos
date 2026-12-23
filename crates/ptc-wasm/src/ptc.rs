//! Real QuickJS-NG WASM PTC runtime hosted in Wasmtime (ADR-0014).
//!
//! Executes full ES2023 async JavaScript inside an embedded, zero-ambient-authority
//! `quickjs-ng` WASI reactor module (`assets/quickjs-ng-ptc.wasm`) with hard
//! Wasmtime fuel, wall-clock epoch interruption, linear-memory ceiling,
//! fail-closed tool allowlist, and concurrent `Promise.all` host tool dispatch.

use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures::channel::mpsc as async_mpsc;
use futures::stream::{FuturesUnordered, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use wasmtime::{Config, Engine, Module, Store, StoreLimitsBuilder, Trap};

use agistack_core::agent::{
    cap_ptc_output, PtcOutcome, PtcQuota, PtcRequest, PtcRuntimePort, PtcToolInvoker,
};
use agistack_core::ports::{CoreError, CoreResult};

use crate::host_bridge::{link_imports, HostBridge, HostCommand, PtcStoreState, SettledTool};

mod warm;
mod worker_engine;

pub(crate) use worker_engine::worker_engine;
pub use worker_engine::{init_request_worker, init_worker, restrict_worker_umask};

const QUICKJS_PTC_WASM: &[u8] = include_bytes!("../assets/quickjs-ng-ptc.wasm");
pub(crate) const EPOCH_TICK_MS: u64 = 5;
const MAX_VALIDATED_JS_SOURCE_BYTES: usize = 2 * 1024 * 1024;
const VALIDATE_JS_SYNTAX_SCRIPT: &str = r#"
const AsyncFunction = Object.getPrototypeOf(async function () {}).constructor;
new AsyncFunction("tools", "host", "input", input.source);
return { valid: true };
"#;

struct SharedQuickJsModule {
    engine: Engine,
    module: Module,
}

static SHARED_QUICKJS: OnceLock<Result<SharedQuickJsModule, String>> = OnceLock::new();

struct EpochTickerControl {
    active_stores: std::sync::Mutex<usize>,
    wake: std::sync::Condvar,
}

fn epoch_ticker_control() -> &'static EpochTickerControl {
    static CTRL: OnceLock<EpochTickerControl> = OnceLock::new();
    CTRL.get_or_init(|| EpochTickerControl {
        active_stores: std::sync::Mutex::new(0),
        wake: std::sync::Condvar::new(),
    })
}

pub(crate) struct ActiveEpochGuard;

impl ActiveEpochGuard {
    pub(crate) fn acquire() -> Self {
        let ctrl = epoch_ticker_control();
        if let Ok(mut count) = ctrl.active_stores.lock() {
            *count = count.saturating_add(1);
            if *count == 1 {
                ctrl.wake.notify_all();
            }
        }
        Self
    }
}

impl Drop for ActiveEpochGuard {
    fn drop(&mut self) {
        let ctrl = epoch_ticker_control();
        if let Ok(mut count) = ctrl.active_stores.lock() {
            *count = count.saturating_sub(1);
        }
    }
}

/// Match process-wide trap handler configuration across every Wasmtime engine.
/// On macOS, mixing Mach ports and POSIX signal handlers inside one process
/// panics inside Wasmtime's global trap-handler validation.
pub(crate) fn base_config() -> Config {
    let mut config = Config::new();
    if cfg!(target_os = "macos") {
        config.macos_use_mach_ports(false);
    }
    config
}

/// A compiled guest can reuse the interrupt clock without loading QuickJS.
pub(crate) fn shared_engine() -> Result<&'static Engine, String> {
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    let entry = ENGINE.get_or_init(|| engine_with_ticker(base_config()));
    entry.as_ref().map_err(Clone::clone)
}

// All engines share the same guard and wake signal. Each engine has its own
// epoch counter, so each one needs a ticker, even in mixed-engine tests.
fn engine_with_ticker(mut config: Config) -> Result<Engine, String> {
    if cfg!(target_os = "macos") {
        config.macos_use_mach_ports(false);
    }
    if cfg!(debug_assertions) {
        config.cranelift_opt_level(wasmtime::OptLevel::None);
    }
    config.consume_fuel(true);
    config.epoch_interruption(true);
    let engine = Engine::new(&config).map_err(|e| format!("wasmtime ptc engine: {e:#}"))?;
    let ticker_engine = engine.clone();
    std::thread::Builder::new()
        .name("agistack-ptc-epoch".into())
        .spawn(move || {
            let ctrl = epoch_ticker_control();
            loop {
                {
                    let mut guard = match ctrl.active_stores.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    while *guard == 0 {
                        guard = match ctrl.wake.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                }
                std::thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
                ticker_engine.increment_epoch();
            }
        })
        .map_err(|e| format!("ptc epoch ticker spawn: {e}"))?;
    Ok(engine)
}

fn shared_quickjs() -> CoreResult<&'static SharedQuickJsModule> {
    let entry = SHARED_QUICKJS.get_or_init(|| {
        let engine = shared_engine()?.clone();
        let module = Module::new(&engine, QUICKJS_PTC_WASM)
            .map_err(|e| format!("quickjs-ng-ptc.wasm compile: {e:#}"))?;
        Ok(SharedQuickJsModule { engine, module })
    });
    entry.as_ref().map_err(|e| CoreError::Tool(e.clone()))
}

#[derive(Deserialize)]
struct GuestEvalEnvelope {
    ok: bool,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    value: Value,
    #[serde(default)]
    output: Vec<String>,
}

/// Native QuickJS-NG WASM PTC runtime backed by Wasmtime.
///
/// The compiled Cranelift `Module` is cached process-wide via `OnceLock`, while
/// every `execute()` call instantiates a fresh `Store` with isolated linear
/// memory, fuel budget, and wall-clock epoch deadline.
#[derive(Debug, Default, Clone)]
pub struct WasmtimePtcRuntime;

impl WasmtimePtcRuntime {
    pub fn compile_plugin_bytecode(source: &str, driver: &str) -> Result<Vec<u8>, String> {
        warm::cache::compile_artifact(source, driver).map_err(|e| e.to_string())
    }

    pub fn new() -> Self {
        Self
    }

    pub async fn execute_with_arc_invoker(
        &self,
        request: &PtcRequest,
        invoker: Arc<dyn PtcToolInvoker>,
    ) -> CoreResult<PtcOutcome> {
        self.execute(request, invoker.as_ref()).await
    }

    /// Parse-validate ES2023 async plugin source inside the QuickJS-NG WASM
    /// sandbox with zero top-level execution and hard fuel/time/memory caps.
    pub fn validate_js_syntax(&self, source: &str) -> CoreResult<()> {
        if source.len() > MAX_VALIDATED_JS_SOURCE_BYTES {
            return Err(CoreError::Tool(format!(
                "JavaScript syntax validation rejected source exceeding {} bytes",
                MAX_VALIDATED_JS_SOURCE_BYTES
            )));
        }
        let req = PtcRequest {
            program_id: "syntax-check".into(),
            source: VALIDATE_JS_SYNTAX_SCRIPT.into(),
            input: json!({ "source": source }),
            allowed_tools: Vec::new(),
            quota: PtcQuota {
                max_fuel: 20_000_000,
                max_wall_ms: 2_000,
                max_memory_bytes: 16 * 1024 * 1024,
                max_tool_calls: 0,
                max_output_bytes: 4_096,
            },
        };
        let (cmd_tx, _cmd_rx) = async_mpsc::unbounded::<HostCommand>();
        Self::run_guest_blocking(req, cmd_tx)
            .map(|_| ())
            .map_err(|err| CoreError::Tool(format!("JavaScript syntax validation failed: {err}")))
    }

    fn run_guest_blocking(
        request: PtcRequest,
        cmd_tx: async_mpsc::UnboundedSender<HostCommand>,
    ) -> CoreResult<PtcOutcome> {
        let shared = shared_quickjs()?;
        let linker = link_imports(&shared.engine)?;

        let wall_ms = request.quota.max_wall_ms.max(1);
        let bridge = Arc::new(Mutex::new(HostBridge {
            program_id: request.program_id.clone(),
            allowed: request.allowed_tools.iter().cloned().collect(),
            max_tool_calls: request.quota.max_tool_calls,
            next_handle: 1,
            started_calls: 0,
            deadline: Instant::now() + Duration::from_millis(wall_ms),
            cmd_tx,
            records: Vec::new(),
            timed_out: false,
        }));

        let mut store = Store::new(
            &shared.engine,
            PtcStoreState {
                limits: StoreLimitsBuilder::new()
                    .memory_size(request.quota.max_memory_bytes)
                    .instances(1)
                    .tables(2)
                    .memories(1)
                    .trap_on_grow_failure(true)
                    .build(),
                bridge: Arc::clone(&bridge),
                stderr_buf: Vec::new(),
            },
        );
        store.limiter(|s| &mut s.limits);
        store
            .set_fuel(request.quota.max_fuel)
            .map_err(|e| CoreError::Tool(format!("set_fuel: {e:#}")))?;
        let epoch_ticks = wall_ms.div_ceil(EPOCH_TICK_MS).max(1);
        store.set_epoch_deadline(epoch_ticks);

        let instance = linker
            .instantiate(&mut store, &shared.module)
            .map_err(|e| Self::map_ptc_error(e, &bridge))?;
        if let Ok(init_fn) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            init_fn
                .call(&mut store, ())
                .map_err(|e| Self::map_ptc_error(e, &bridge))?;
        }

        let ptc_alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "ptc_alloc")
            .map_err(|e| CoreError::Tool(format!("missing ptc_alloc: {e:#}")))?;
        let ptc_free = instance
            .get_typed_func::<i32, ()>(&mut store, "ptc_free")
            .map_err(|e| CoreError::Tool(format!("missing ptc_free: {e:#}")))?;
        let ptc_eval = instance
            .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, "ptc_eval")
            .map_err(|e| CoreError::Tool(format!("missing ptc_eval: {e:#}")))?;
        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| CoreError::Tool("missing guest memory export".into()))?;

        // Reserve 1 MiB headroom for WASI stack/static data when setting JS heap cap.
        let js_mem_limit = request
            .quota
            .max_memory_bytes
            .saturating_sub(1024 * 1024)
            .max(256 * 1024);
        let req_payload = serde_json::to_vec(&json!({
            "source": request.source,
            "input": request.input,
            "allowed_tools": request.allowed_tools,
            "max_memory_bytes": js_mem_limit,
        }))
        .map_err(|e| CoreError::Tool(format!("serialize PTC request: {e}")))?;

        let req_ptr = ptc_alloc
            .call(&mut store, (req_payload.len() + 1) as i32)
            .map_err(|e| Self::map_ptc_error(e, &bridge))?;
        let out_slots_ptr = ptc_alloc
            .call(&mut store, 8)
            .map_err(|e| Self::map_ptc_error(e, &bridge))?;
        if req_ptr == 0 || out_slots_ptr == 0 {
            return Err(CoreError::Tool(
                "PTC_MEMORY_LIMIT: guest failed to allocate request buffer".into(),
            ));
        }
        memory
            .write(&mut store, req_ptr as usize, &req_payload)
            .map_err(|e| CoreError::Tool(format!("write PTC request: {e}")))?;
        memory
            .write(&mut store, (req_ptr as usize) + req_payload.len(), &[0u8])
            .map_err(|e| CoreError::Tool(format!("nul-terminate PTC request: {e}")))?;
        memory
            .write(&mut store, out_slots_ptr as usize, &[0u8; 8])
            .map_err(|e| CoreError::Tool(format!("zero out slots: {e}")))?;

        let eval_res = ptc_eval.call(
            &mut store,
            (
                req_ptr,
                req_payload.len() as i32,
                out_slots_ptr,
                out_slots_ptr + 4,
            ),
        );
        let fuel_left = store.get_fuel().unwrap_or(0);
        let fuel_used = request.quota.max_fuel.saturating_sub(fuel_left);

        let _eval_rc = eval_res.map_err(|e| Self::map_ptc_error(e, &bridge))?;

        let mut slots = [0u8; 8];
        memory
            .read(&store, out_slots_ptr as usize, &mut slots)
            .map_err(|e| CoreError::Tool(format!("read out slots: {e}")))?;
        let out_ptr = i32::from_le_bytes(slots[0..4].try_into().unwrap());
        let out_len = i32::from_le_bytes(slots[4..8].try_into().unwrap());

        let mut out_bytes = vec![0u8; out_len.max(0) as usize];
        if out_ptr > 0 && out_len > 0 {
            memory
                .read(&store, out_ptr as usize, &mut out_bytes)
                .map_err(|e| CoreError::Tool(format!("read PTC output: {e}")))?;
        }
        let _ = ptc_free.call(&mut store, req_ptr);
        let _ = ptc_free.call(&mut store, out_slots_ptr);
        if out_ptr > 0 {
            let _ = ptc_free.call(&mut store, out_ptr);
        }

        let envelope: GuestEvalEnvelope = serde_json::from_slice(&out_bytes).map_err(|e| {
            CoreError::Tool(format!(
                "PTC_PROTOCOL: malformed guest result ({e}): {}",
                String::from_utf8_lossy(&out_bytes)
            ))
        })?;

        let records = bridge
            .lock()
            .map_err(|_| CoreError::Tool("ptc bridge lock poisoned".into()))?
            .records
            .clone();

        if !envelope.ok {
            let kind = envelope.kind.as_deref().unwrap_or("exception");
            let msg = envelope
                .message
                .unwrap_or_else(|| "PTC execution failed".into());
            return Err(CoreError::Tool(format!(
                "PTC_{}: {msg}",
                kind.to_uppercase()
            )));
        }

        let raw_output = if envelope.value.is_null() && !envelope.output.is_empty() {
            json!({ "console": envelope.output.concat() })
        } else {
            envelope.value
        };
        let (output, output_truncated) = cap_ptc_output(raw_output, request.quota.max_output_bytes);

        Ok(PtcOutcome {
            output,
            output_truncated,
            tool_calls_used: records.len(),
            fuel_used,
            tool_records: records,
            spill_id: None,
        })
    }

    fn map_ptc_error(err: wasmtime::Error, bridge: &Arc<Mutex<HostBridge>>) -> CoreError {
        if bridge.lock().map(|g| g.timed_out).unwrap_or(false) {
            return CoreError::Tool("PTC_TIMEOUT: wall-clock limit exceeded".into());
        }
        if let Some(trap) = err.downcast_ref::<Trap>() {
            return match trap {
                Trap::Interrupt => {
                    CoreError::Tool("PTC_TIMEOUT: wasm trap: epoch interrupt".into())
                }
                Trap::OutOfFuel => {
                    CoreError::Tool("PTC_FUEL_EXHAUSTED: wasm trap: out of fuel".into())
                }
                other => CoreError::Tool(format!("wasm trap: {other}")),
            };
        }
        CoreError::Tool(format!("wasm error: {err:#}"))
    }
}

fn ptc_concurrency_limiter() -> &'static tokio::sync::Semaphore {
    static LIMITER: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    LIMITER.get_or_init(|| tokio::sync::Semaphore::new(16))
}

#[async_trait]
impl PtcRuntimePort for WasmtimePtcRuntime {
    fn runtime_name(&self) -> &'static str {
        "wasmtime-quickjs-ng"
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

        let _permit = ptc_concurrency_limiter()
            .acquire()
            .await
            .map_err(|_| CoreError::Tool("wasmtime PTC concurrency limiter closed".into()))?;
        let req_owned = request.clone();
        let (cmd_tx, cmd_rx) = async_mpsc::unbounded::<HostCommand>();
        let (res_tx, res_rx) = futures::channel::oneshot::channel();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn_blocking(move || {
                let _epoch_guard = ActiveEpochGuard::acquire();
                let outcome = Self::run_guest_blocking(req_owned, cmd_tx);
                let _ = res_tx.send(outcome);
            });
        } else {
            std::thread::Builder::new()
                .name("agistack-ptc-worker".into())
                .spawn(move || {
                    let _epoch_guard = ActiveEpochGuard::acquire();
                    let outcome = Self::run_guest_blocking(req_owned, cmd_tx);
                    let _ = res_tx.send(outcome);
                })
                .map_err(|e| CoreError::Tool(format!("spawn wasmtime PTC worker: {e}")))?;
        }

        // If the caller cancels/drops this future while CPU-bound JS is running,
        // nudge Wasmtime's epoch clock immediately so the blocking worker exits promptly.
        struct EarlyInterruptGuard {
            armed: bool,
        }
        impl Drop for EarlyInterruptGuard {
            fn drop(&mut self) {
                if self.armed {
                    if let Ok(engine) = shared_engine() {
                        engine.increment_epoch();
                    }
                }
            }
        }
        let mut interrupt_guard = EarlyInterruptGuard { armed: true };

        serve_host_calls(cmd_rx, invoker).await;
        let outcome = res_rx
            .await
            .map_err(|_| CoreError::Tool("wasmtime PTC worker task panicked".into()))?;
        interrupt_guard.armed = false;
        outcome
    }
}

// Both paths service commands on the caller's executor. The blocking Wasmtime
// worker never owns an invoker or a principal beyond the current request.
async fn serve_host_calls(
    mut cmd_rx: async_mpsc::UnboundedReceiver<HostCommand>,
    invoker: &dyn PtcToolInvoker,
) {
    let mut in_flight = FuturesUnordered::new();
    let mut ready: Vec<SettledTool> = Vec::new();
    let mut waiting_poll: Option<std_mpsc::Sender<Vec<SettledTool>>> = None;

    let launch = |handle: i32, call_id: String, tool: String, arguments: Value| async move {
        let outcome = invoker
            .invoke_tool(&call_id, &tool, arguments.clone())
            .await;
        SettledTool {
            handle,
            call_id,
            tool,
            arguments,
            outcome,
        }
    };

    loop {
        if let Some(reply) = waiting_poll.take() {
            if !ready.is_empty() {
                let _ = reply.send(std::mem::take(&mut ready));
            } else if in_flight.is_empty() {
                let _ = reply.send(Vec::new());
            } else {
                waiting_poll = Some(reply);
            }
        }

        if in_flight.is_empty() {
            let Some(cmd) = cmd_rx.next().await else {
                break;
            };
            match cmd {
                HostCommand::Start {
                    handle,
                    call_id,
                    tool,
                    arguments,
                } => in_flight.push(launch(handle, call_id, tool, arguments)),
                HostCommand::Poll { reply } => {
                    while let Ok(extra) = cmd_rx.try_recv() {
                        if let HostCommand::Start {
                            handle,
                            call_id,
                            tool,
                            arguments,
                        } = extra
                        {
                            in_flight.push(launch(handle, call_id, tool, arguments));
                        }
                    }
                    if !ready.is_empty() || in_flight.is_empty() {
                        let _ = reply.send(std::mem::take(&mut ready));
                    } else {
                        waiting_poll = Some(reply);
                    }
                }
            }
        } else {
            futures::select_biased! {
                maybe_cmd = cmd_rx.next() => {
                    let Some(cmd) = maybe_cmd else {
                        break;
                    };
                    match cmd {
                        HostCommand::Start { handle, call_id, tool, arguments } => {
                            in_flight.push(launch(handle, call_id, tool, arguments));
                        }
                        HostCommand::Poll { reply } => {
                            while let Ok(extra) = cmd_rx.try_recv() {
                                if let HostCommand::Start { handle, call_id, tool, arguments } = extra {
                                    in_flight.push(launch(handle, call_id, tool, arguments));
                                }
                            }
                            if !ready.is_empty() {
                                let _ = reply.send(std::mem::take(&mut ready));
                            } else {
                                waiting_poll = Some(reply);
                            }
                        }
                    }
                }
                settled = in_flight.select_next_some() => {
                    ready.push(settled);
                    while let Some(Some(more)) = futures::FutureExt::now_or_never(in_flight.next()) {
                        ready.push(more);
                    }
                    if let Some(reply) = waiting_poll.take() {
                        let _ = reply.send(std::mem::take(&mut ready));
                    }
                }
            }
        }
    }
    drop(in_flight);
}

struct RuntimeToolInvokerAdapter<'a>(&'a dyn agistack_runtime::JsToolInvoker);

#[async_trait]
impl PtcToolInvoker for RuntimeToolInvokerAdapter<'_> {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<agistack_core::agent::PtcToolCallRecord> {
        let outcome = self
            .0
            .invoke_tool(call_id, tool, arguments)
            .await
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        Ok(agistack_core::agent::PtcToolCallRecord {
            call_id: outcome.call_id,
            tool: outcome.tool,
            arguments: outcome.arguments,
            output: outcome.output,
            is_error: outcome.is_error,
            result_preview: outcome.result_preview,
        })
    }
}

#[async_trait]
impl agistack_runtime::WasmJsExecutorPort for WasmtimePtcRuntime {
    fn compile_session_module(
        &self,
        selected: agistack_runtime::SessionModule,
        previous: Option<agistack_runtime::SessionModule>,
    ) -> agistack_runtime::RuntimeResult<Arc<dyn agistack_runtime::ZeroPrivilegePlugin>> {
        let module = crate::WasmModuleHost::session_pair(selected, previous).map_err(|e| {
            agistack_runtime::RuntimeError::Other(format!("invalid session module: {e}"))
        })?;
        Ok(Arc::new(module))
    }
    fn compile_wasm_module(
        &self,
        bytes: &[u8],
        expected: agistack_runtime::PluginManifestV2,
    ) -> agistack_runtime::RuntimeResult<Arc<dyn agistack_runtime::ZeroPrivilegePlugin>> {
        if expected.runtime.is_process() {
            return Err(agistack_runtime::RuntimeError::Other(
                "process plugin requires the dedicated plugin host".into(),
            ));
        }
        let module = crate::WasmModuleHost::compile(bytes, expected).map_err(|e| {
            agistack_runtime::RuntimeError::Other(format!("invalid wasm module: {e}"))
        })?;
        Ok(Arc::new(module))
    }

    async fn execute(
        &self,
        request: &agistack_runtime::JsExecRequest,
        invoker: &dyn agistack_runtime::JsToolInvoker,
    ) -> agistack_runtime::RuntimeResult<agistack_runtime::JsExecOutcome> {
        let ptc_req = PtcRequest {
            program_id: request.program_id.clone(),
            source: request.source.clone(),
            input: request.input.clone(),
            allowed_tools: request.allowed_tools.clone(),
            quota: PtcQuota {
                max_fuel: request.quota.max_fuel,
                max_tool_calls: request.quota.max_tool_calls,
                max_memory_bytes: request.quota.max_memory_bytes,
                max_output_bytes: request.quota.max_output_bytes,
                max_wall_ms: request.quota.max_wall_ms,
            },
        };
        let adapter = RuntimeToolInvokerAdapter(invoker);
        let outcome = PtcRuntimePort::execute(self, &ptc_req, &adapter)
            .await
            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
        Ok(agistack_runtime::JsExecOutcome {
            output: outcome.output,
            output_truncated: outcome.output_truncated,
            tool_calls_used: outcome.tool_calls_used,
            fuel_used: outcome.fuel_used,
        })
    }

    fn prepare_js_plugin(
        &self,
        source: &str,
        wrapped_source: &str,
        quota: &agistack_runtime::JsExecQuota,
        cache_dir: Option<&std::path::Path>,
    ) -> agistack_runtime::RuntimeResult<
        Option<Arc<dyn agistack_runtime::host_ports::PreparedJsPlugin>>,
    > {
        warm::prepare(source, wrapped_source, quota, cache_dir, None).map(Some)
    }

    fn prepare_signed_js_plugin(
        &self,
        source: &str,
        wrapped_source: &str,
        quota: &agistack_runtime::JsExecQuota,
        verified: &[u8],
    ) -> agistack_runtime::RuntimeResult<
        Option<Arc<dyn agistack_runtime::host_ports::PreparedJsPlugin>>,
    > {
        warm::prepare(source, wrapped_source, quota, None, Some(verified)).map(Some)
    }

    fn validate_js_syntax(&self, source: &str) -> agistack_runtime::RuntimeResult<()> {
        WasmtimePtcRuntime::validate_js_syntax(self, source)
            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))
    }
}

#[cfg(test)]
mod tests;
