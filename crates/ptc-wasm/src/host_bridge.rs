//! Wasmtime WASI and host tool bridge linker bindings for QuickJS-NG PTC.

use std::collections::BTreeSet;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use futures::channel::mpsc as async_mpsc;
use serde_json::{json, Value};
use wasmtime::{Caller, Engine, Linker, StoreLimits};

use agistack_core::agent::PtcToolCallRecord;
use agistack_core::ports::{CoreError, CoreResult};

const MAX_HOST_STDIO_BYTES: usize = 32 * 1024;
const WASI_ESUCCESS: i32 = 0;
const WASI_EBADF: i32 = 8;
const WASI_EINVAL: i32 = 28;
const WASI_ENOSYS: i32 = 52;

pub(crate) enum HostCommand {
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

pub(crate) struct SettledTool {
    pub(crate) handle: i32,
    pub(crate) call_id: String,
    pub(crate) tool: String,
    pub(crate) arguments: Value,
    pub(crate) outcome: CoreResult<PtcToolCallRecord>,
}

pub(crate) struct PtcStoreState {
    pub(crate) limits: StoreLimits,
    pub(crate) bridge: Arc<Mutex<HostBridge>>,
    pub(crate) stderr_buf: Vec<u8>,
}

pub(crate) struct HostBridge {
    pub(crate) program_id: String,
    pub(crate) allowed: BTreeSet<String>,
    pub(crate) max_tool_calls: usize,
    pub(crate) next_handle: i32,
    pub(crate) started_calls: usize,
    pub(crate) deadline: Instant,
    pub(crate) cmd_tx: async_mpsc::UnboundedSender<HostCommand>,
    pub(crate) records: Vec<PtcToolCallRecord>,
    pub(crate) timed_out: bool,
}

pub(crate) fn link_imports(engine: &Engine) -> CoreResult<Linker<PtcStoreState>> {
    let mut linker: Linker<PtcStoreState> = Linker::new(engine);
    link_wasi_stubs(&mut linker)?;
    link_host_tool_bridge(&mut linker)?;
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
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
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
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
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
                let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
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
                        let is_secret_op = is_host_secret_bridge_op(&item.tool, &item.arguments);
                        match item.outcome {
                            Ok(mut rec) => {
                                let val = rec.output.clone();
                                let is_error = rec.is_error;
                                let preview = rec.result_preview.clone();
                                if is_secret_op
                                    || is_host_secret_bridge_op(&rec.tool, &rec.arguments)
                                {
                                    redact_secret_bridge_arguments(&mut rec.arguments);
                                    rec.output = json!("[REDACTED]");
                                    rec.result_preview = "[REDACTED]".to_string();
                                }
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
                                let mut record_args = item.arguments;
                                let (record_output, record_preview) = if is_secret_op {
                                    redact_secret_bridge_arguments(&mut record_args);
                                    (json!("[REDACTED]"), "[REDACTED]".to_string())
                                } else {
                                    (json!({ "error": msg }), msg.chars().take(160).collect())
                                };
                                guard.records.push(PtcToolCallRecord {
                                    call_id: item.call_id,
                                    tool: item.tool.clone(),
                                    arguments: record_args,
                                    output: record_output,
                                    is_error: true,
                                    result_preview: record_preview,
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

fn is_host_secret_bridge_op(tool: &str, arguments: &Value) -> bool {
    tool == "__agistack_host_api"
        && arguments
            .get("op")
            .and_then(Value::as_str)
            .is_some_and(|op| op.starts_with("secret."))
}

fn redact_secret_bridge_arguments(arguments: &mut Value) {
    if let Some(obj) = arguments.as_object_mut() {
        if obj.contains_key("value") {
            obj.insert("value".into(), json!("[REDACTED]"));
        }
    }
}
