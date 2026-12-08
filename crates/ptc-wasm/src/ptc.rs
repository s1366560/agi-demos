//! Real QuickJS-NG WASM PTC runtime hosted in Wasmtime (ADR-0014).
//!
//! Executes full ES2023 async JavaScript inside an embedded, zero-ambient-authority
//! `quickjs-ng` WASI reactor module (`assets/quickjs-ng-ptc.wasm`) with hard
//! Wasmtime fuel, wall-clock epoch interruption, linear-memory ceiling,
//! fail-closed tool allowlist, and concurrent `Promise.all` host tool dispatch.

use std::collections::BTreeSet;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures::channel::mpsc as async_mpsc;
use futures::stream::{FuturesUnordered, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use wasmtime::{
    Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap,
};

use agistack_core::agent::{
    cap_ptc_output, PtcOutcome, PtcRequest, PtcRuntimePort, PtcToolCallRecord, PtcToolInvoker,
};
use agistack_core::ports::{CoreError, CoreResult};

const QUICKJS_PTC_WASM: &[u8] = include_bytes!("../assets/quickjs-ng-ptc.wasm");
const EPOCH_TICK_MS: u64 = 5;
const MAX_HOST_STDIO_BYTES: usize = 32 * 1024;
const WASI_ESUCCESS: i32 = 0;
const WASI_EBADF: i32 = 8;
const WASI_EINVAL: i32 = 28;
const WASI_ENOSYS: i32 = 52;

struct SharedQuickJsModule {
    engine: Engine,
    module: Module,
}

static SHARED_QUICKJS: OnceLock<Result<SharedQuickJsModule, String>> = OnceLock::new();

fn shared_quickjs() -> CoreResult<&'static SharedQuickJsModule> {
    let entry = SHARED_QUICKJS.get_or_init(|| {
        let mut config = Config::new();
        #[cfg(target_os = "macos")]
        config.macos_use_mach_ports(false);
        config.consume_fuel(true);
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|e| format!("wasmtime ptc engine: {e:#}"))?;
        let module = Module::new(&engine, QUICKJS_PTC_WASM)
            .map_err(|e| format!("quickjs-ng-ptc.wasm compile: {e:#}"))?;
        let ticker_engine = engine.clone();
        std::thread::Builder::new()
            .name("agistack-ptc-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
                ticker_engine.increment_epoch();
            })
            .map_err(|e| format!("ptc epoch ticker spawn: {e}"))?;
        Ok(SharedQuickJsModule { engine, module })
    });
    entry.as_ref().map_err(|e| CoreError::Tool(e.clone()))
}

enum HostCommand {
    Start {
        handle: i32,
        call_id: String,
        tool: String,
        arguments: Value,
    },
    Poll {
        reply: std_mpsc::Sender<Vec<SettledTool>>,
    },
}

struct SettledTool {
    handle: i32,
    call_id: String,
    tool: String,
    arguments: Value,
    outcome: CoreResult<PtcToolCallRecord>,
}

struct PtcStoreState {
    limits: StoreLimits,
    bridge: Arc<Mutex<HostBridge>>,
    stderr_buf: Vec<u8>,
}

struct HostBridge {
    program_id: String,
    allowed: BTreeSet<String>,
    max_tool_calls: usize,
    next_handle: i32,
    started_calls: usize,
    deadline: Instant,
    cmd_tx: async_mpsc::UnboundedSender<HostCommand>,
    records: Vec<PtcToolCallRecord>,
    timed_out: bool,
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

    fn link_imports(engine: &Engine) -> CoreResult<Linker<PtcStoreState>> {
        let mut linker: Linker<PtcStoreState> = Linker::new(engine);
        Self::link_wasi_stubs(&mut linker)?;
        Self::link_host_tool_bridge(&mut linker)?;
        Ok(linker)
    }

    fn link_wasi_stubs(linker: &mut Linker<PtcStoreState>) -> CoreResult<()> {
        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "clock_time_get",
                |mut caller: Caller<'_, PtcStoreState>,
                 _clock_id: i32,
                 _precision: i64,
                 out_ptr: i32|
                 -> i32 {
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return WASI_EINVAL;
                    };
                    if out_ptr < 0 {
                        return WASI_EINVAL;
                    }
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64;
                    if mem
                        .write(&mut caller, out_ptr as usize, &nanos.to_le_bytes())
                        .is_err()
                    {
                        return WASI_EINVAL;
                    }
                    WASI_ESUCCESS
                },
            )
            .map_err(|e| CoreError::Tool(format!("link clock_time_get: {e:#}")))?;

        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_write",
                |mut caller: Caller<'_, PtcStoreState>,
                 fd: i32,
                 iovs_ptr: i32,
                 iovs_len: i32,
                 nwritten_ptr: i32|
                 -> i32 {
                    if fd != 1 && fd != 2 {
                        return WASI_EBADF;
                    }
                    if iovs_ptr < 0 || iovs_len < 0 || nwritten_ptr < 0 {
                        return WASI_EINVAL;
                    }
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return WASI_EINVAL;
                    };
                    let mut total: u32 = 0;
                    for idx in 0..(iovs_len as usize) {
                        let mut hdr = [0u8; 8];
                        if mem
                            .read(&caller, (iovs_ptr as usize) + idx * 8, &mut hdr)
                            .is_err()
                        {
                            return WASI_EINVAL;
                        }
                        let buf_ptr = u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize;
                        let buf_len = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
                        let remaining =
                            MAX_HOST_STDIO_BYTES.saturating_sub(caller.data().stderr_buf.len());
                        let take = buf_len.min(remaining);
                        if take > 0 {
                            let mut chunk = vec![0u8; take];
                            if mem.read(&caller, buf_ptr, &mut chunk).is_err() {
                                return WASI_EINVAL;
                            }
                            caller.data_mut().stderr_buf.extend_from_slice(&chunk);
                        }
                        total = total.saturating_add(buf_len as u32);
                    }
                    if mem
                        .write(&mut caller, nwritten_ptr as usize, &total.to_le_bytes())
                        .is_err()
                    {
                        return WASI_EINVAL;
                    }
                    WASI_ESUCCESS
                },
            )
            .map_err(|e| CoreError::Tool(format!("link fd_write: {e:#}")))?;

        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_close",
                |_caller: Caller<'_, PtcStoreState>, _fd: i32| -> i32 { WASI_EBADF },
            )
            .map_err(|e| CoreError::Tool(format!("link fd_close: {e:#}")))?;

        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_fdstat_get",
                |_caller: Caller<'_, PtcStoreState>, _fd: i32, _buf: i32| -> i32 { WASI_EBADF },
            )
            .map_err(|e| CoreError::Tool(format!("link fd_fdstat_get: {e:#}")))?;

        linker
            .func_wrap(
                "wasi_snapshot_preview1",
                "fd_seek",
                |_caller: Caller<'_, PtcStoreState>,
                 _fd: i32,
                 _offset: i64,
                 _whence: i32,
                 _out: i32|
                 -> i32 { WASI_ENOSYS },
            )
            .map_err(|e| CoreError::Tool(format!("link fd_seek: {e:#}")))?;

        Ok(())
    }

    fn link_host_tool_bridge(linker: &mut Linker<PtcStoreState>) -> CoreResult<()> {
        linker
            .func_wrap(
                "env",
                "host_start_tool",
                |mut caller: Caller<'_, PtcStoreState>,
                 tool_ptr: i32,
                 tool_len: i32,
                 args_ptr: i32,
                 args_len: i32|
                 -> i32 {
                    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory())
                    else {
                        return -1;
                    };
                    if tool_ptr < 0 || tool_len < 0 || args_ptr < 0 || args_len < 0 {
                        return -2;
                    }
                    let mut tool_bytes = vec![0u8; tool_len as usize];
                    let mut args_bytes = vec![0u8; args_len as usize];
                    if mem
                        .read(&caller, tool_ptr as usize, &mut tool_bytes)
                        .is_err()
                        || mem
                            .read(&caller, args_ptr as usize, &mut args_bytes)
                            .is_err()
                    {
                        return -3;
                    }
                    let Ok(tool) = String::from_utf8(tool_bytes) else {
                        return -4;
                    };
                    let Ok(arguments) = serde_json::from_slice::<Value>(&args_bytes) else {
                        return -4;
                    };

                    let bridge_arc = Arc::clone(&caller.data().bridge);
                    let mut guard = match bridge_arc.lock() {
                        Ok(g) => g,
                        Err(_) => return -5,
                    };
                    // Strict fail-closed: an empty allowlist denies every tool call.
                    if !guard.allowed.contains(&tool) {
                        return -10;
                    }
                    if guard.started_calls >= guard.max_tool_calls {
                        return -11;
                    }
                    let handle = guard.next_handle;
                    guard.next_handle += 1;
                    guard.started_calls += 1;
                    let call_id = format!("{}-{}", guard.program_id, guard.started_calls);
                    if guard
                        .cmd_tx
                        .unbounded_send(HostCommand::Start {
                            handle,
                            call_id,
                            tool,
                            arguments,
                        })
                        .is_err()
                    {
                        return -13;
                    }
                    handle
                },
            )
            .map_err(|e| CoreError::Tool(format!("link host_start_tool: {e:#}")))?;

        linker
            .func_wrap(
                "env",
                "host_poll_tools",
                |mut caller: Caller<'_, PtcStoreState>,
                 out_ptr_ptr: i32,
                 out_len_ptr: i32|
                 -> wasmtime::Result<i32> {
                    if out_ptr_ptr < 0 || out_len_ptr < 0 {
                        return Ok(-2);
                    }
                    let bridge_arc = Arc::clone(&caller.data().bridge);
                    let (cmd_tx, deadline) = {
                        let guard = bridge_arc
                            .lock()
                            .map_err(|_| wasmtime::Error::msg("ptc bridge lock poisoned"))?;
                        (guard.cmd_tx.clone(), guard.deadline)
                    };
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        if let Ok(mut guard) = bridge_arc.lock() {
                            guard.timed_out = true;
                        }
                        return Err(wasmtime::Error::msg(
                            "PTC_TIMEOUT: wall-clock limit exceeded",
                        ));
                    }

                    let (reply_tx, reply_rx) = std_mpsc::channel();
                    if cmd_tx
                        .unbounded_send(HostCommand::Poll { reply: reply_tx })
                        .is_err()
                    {
                        return Ok(-13);
                    }
                    let settled = match reply_rx.recv_timeout(remaining) {
                        Ok(batch) => batch,
                        Err(std_mpsc::RecvTimeoutError::Timeout) => {
                            if let Ok(mut guard) = bridge_arc.lock() {
                                guard.timed_out = true;
                            }
                            return Err(wasmtime::Error::msg(
                                "PTC_TIMEOUT: wall-clock limit exceeded while awaiting tool",
                            ));
                        }
                        Err(std_mpsc::RecvTimeoutError::Disconnected) => return Ok(-14),
                    };
                    if settled.is_empty() {
                        return Ok(0);
                    }

                    let mut wire_items = Vec::with_capacity(settled.len());
                    {
                        let mut guard = bridge_arc
                            .lock()
                            .map_err(|_| wasmtime::Error::msg("ptc bridge lock poisoned"))?;
                        for item in settled {
                            match item.outcome {
                                Ok(rec) => {
                                    let val = rec.output.clone();
                                    let is_error = rec.is_error;
                                    let preview = rec.result_preview.clone();
                                    guard.records.push(rec);
                                    if is_error {
                                        wire_items.push(json!({
                                            "handle": item.handle,
                                            "ok": false,
                                            "tool": item.tool,
                                            "message": preview,
                                        }));
                                    } else {
                                        wire_items.push(json!({
                                            "handle": item.handle,
                                            "ok": true,
                                            "value": val,
                                        }));
                                    }
                                }
                                Err(err) => {
                                    let msg = err.to_string();
                                    guard.records.push(PtcToolCallRecord {
                                        call_id: item.call_id,
                                        tool: item.tool.clone(),
                                        arguments: item.arguments,
                                        output: json!({ "error": msg }),
                                        is_error: true,
                                        result_preview: msg.chars().take(160).collect(),
                                    });
                                    wire_items.push(json!({
                                        "handle": item.handle,
                                        "ok": false,
                                        "tool": item.tool,
                                        "message": msg,
                                    }));
                                }
                            }
                        }
                    }

                    let payload = serde_json::to_vec(&wire_items)
                        .map_err(|e| wasmtime::Error::msg(format!("serialize tool batch: {e}")))?;
                    let alloc = caller
                        .get_export("ptc_alloc")
                        .and_then(|e| e.into_func())
                        .ok_or_else(|| wasmtime::Error::msg("missing ptc_alloc export"))?
                        .typed::<i32, i32>(&caller)?;
                    let guest_ptr = alloc.call(&mut caller, payload.len() as i32)?;
                    if guest_ptr == 0 {
                        return Err(wasmtime::Error::msg("guest OOM allocating tool batch"));
                    }
                    let mem = caller
                        .get_export("memory")
                        .and_then(|e| e.into_memory())
                        .ok_or_else(|| wasmtime::Error::msg("missing memory export"))?;
                    mem.write(&mut caller, guest_ptr as usize, &payload)
                        .map_err(|e| wasmtime::Error::msg(format!("write tool batch: {e}")))?;
                    mem.write(&mut caller, out_ptr_ptr as usize, &guest_ptr.to_le_bytes())
                        .map_err(|e| wasmtime::Error::msg(format!("write out_ptr: {e}")))?;
                    mem.write(
                        &mut caller,
                        out_len_ptr as usize,
                        &(payload.len() as i32).to_le_bytes(),
                    )
                    .map_err(|e| wasmtime::Error::msg(format!("write out_len: {e}")))?;
                    Ok(wire_items.len() as i32)
                },
            )
            .map_err(|e| CoreError::Tool(format!("link host_poll_tools: {e:#}")))?;

        Ok(())
    }

    fn run_guest_blocking(
        request: PtcRequest,
        cmd_tx: async_mpsc::UnboundedSender<HostCommand>,
    ) -> CoreResult<PtcOutcome> {
        let shared = shared_quickjs()?;
        let linker = Self::link_imports(&shared.engine)?;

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

        let req_owned = request.clone();
        let (cmd_tx, mut cmd_rx) = async_mpsc::unbounded::<HostCommand>();
        let worker = std::thread::spawn(move || Self::run_guest_blocking(req_owned, cmd_tx));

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

        worker
            .join()
            .map_err(|_| CoreError::Tool("wasmtime PTC worker thread panicked".into()))?
    }
}

#[cfg(test)]
mod tests;
