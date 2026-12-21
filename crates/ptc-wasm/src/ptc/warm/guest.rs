//! A single initialized QuickJS reactor. All accesses happen while the Store is
//! checked out to one request. Dropping it is also safe after a trap.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agistack_core::agent::cap_ptc_output;
use agistack_core::ports::{CoreError, CoreResult};
use agistack_runtime::{JsExecOutcome, JsExecQuota, JsExecRequest};
use futures::channel::mpsc;
use serde::Serialize;
use serde_json::Value;
use wasmtime::{Memory, Store, StoreLimitsBuilder, TypedFunc};

use super::super::{shared_quickjs, GuestEvalEnvelope, WasmtimePtcRuntime, EPOCH_TICK_MS};
use crate::host_bridge::{link_imports, HostBridge, HostCommand, PtcStoreState};

type FiveInts = (i32, i32, i32, i32, i32);
type Bridge = Arc<Mutex<HostBridge>>;

pub(super) struct Guest {
    store: Store<PtcStoreState>,
    memory: Memory,
    alloc: TypedFunc<i32, i32>,
    free: TypedFunc<i32, ()>,
    compile: TypedFunc<FiveInts, i32>,
    load: TypedFunc<FiveInts, i32>,
    call: TypedFunc<(i32, i32, i32, i32), i32>,
    config: Option<Value>,
}

fn error(e: impl std::fmt::Display) -> CoreError {
    CoreError::Tool(format!("QuickJS: {e}"))
}

fn bridge(request: &JsExecRequest, tx: mpsc::UnboundedSender<HostCommand>) -> Bridge {
    Arc::new(Mutex::new(HostBridge {
        program_id: request.program_id.clone(),
        allowed: request.allowed_tools.iter().cloned().collect(),
        max_tool_calls: request.quota.max_tool_calls,
        next_handle: 1,
        started_calls: 0,
        deadline: Instant::now() + Duration::from_millis(request.quota.max_wall_ms),
        cmd_tx: tx,
        records: Vec::new(),
        timed_out: false,
    }))
}

fn isolated_request(quota: &JsExecQuota) -> JsExecRequest {
    JsExecRequest {
        program_id: String::new(),
        allowed_tools: vec![],
        source: String::new(),
        input: Value::Null,
        quota: quota.clone(),
    }
}

fn heap_limit(quota: &JsExecQuota) -> i32 {
    quota
        .max_memory_bytes
        .saturating_sub(1024 * 1024)
        .max(256 * 1024) as i32
}

fn reset(store: &mut Store<PtcStoreState>, quota: &JsExecQuota) -> CoreResult<()> {
    store.set_fuel(quota.max_fuel).map_err(error)?;
    store.set_epoch_deadline(quota.max_wall_ms.div_ceil(EPOCH_TICK_MS).max(1));
    store.data_mut().stderr_buf.clear();
    Ok(())
}

impl Guest {
    fn new(quota: &JsExecQuota) -> CoreResult<Self> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        let shared = shared_quickjs()?;
        let linker = link_imports(&shared.engine)?;
        let mut store = Store::new(
            &shared.engine,
            PtcStoreState {
                limits: StoreLimitsBuilder::new()
                    .memory_size(quota.max_memory_bytes)
                    .instances(1)
                    .tables(2)
                    .memories(1)
                    .trap_on_grow_failure(true)
                    .build(),
                bridge: bridge(&isolated_request(quota), mpsc::unbounded().0),
                stderr_buf: Vec::new(),
            },
        );
        store.limiter(|state| &mut state.limits);
        reset(&mut store, quota)?;
        let instance = linker
            .instantiate(&mut store, &shared.module)
            .map_err(error)?;
        instance
            .get_typed_func::<(), ()>(&mut store, "_initialize")
            .map_err(error)?
            .call(&mut store, ())
            .map_err(error)?;
        Ok(Self {
            memory: instance
                .get_memory(&mut store, "memory")
                .ok_or_else(|| error("no guest memory"))?,
            alloc: instance
                .get_typed_func(&mut store, "ptc_alloc")
                .map_err(error)?,
            free: instance
                .get_typed_func(&mut store, "ptc_free")
                .map_err(error)?,
            compile: instance
                .get_typed_func(&mut store, "ptc_plugin_compile")
                .map_err(error)?,
            load: instance
                .get_typed_func(&mut store, "ptc_plugin_load")
                .map_err(error)?,
            call: instance
                .get_typed_func(&mut store, "ptc_plugin_call")
                .map_err(error)?,
            config: None,
            store,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> CoreResult<i32> {
        let size = i32::try_from(bytes.len()).map_err(error)?;
        let ptr = self.alloc.call(&mut self.store, size).map_err(error)?;
        if ptr <= 0 {
            return Err(error("allocation failed"));
        }
        self.memory
            .write(&mut self.store, ptr as usize, bytes)
            .map_err(error)?;
        Ok(ptr)
    }

    fn release(&mut self, ptr: i32) -> CoreResult<()> {
        self.free.call(&mut self.store, ptr).map_err(error)
    }

    fn read_result(&mut self, slots: i32) -> CoreResult<Vec<u8>> {
        let mut data = [0u8; 8];
        self.memory
            .read(&self.store, slots as usize, &mut data)
            .map_err(error)?;
        let ptr = i32::from_le_bytes(data[..4].try_into().unwrap());
        let len = i32::from_le_bytes(data[4..].try_into().unwrap());
        if ptr <= 0 || len <= 0 {
            return Err(error("empty guest result"));
        }
        let bytes = self
            .memory
            .data(&self.store)
            .get(ptr as usize..ptr as usize + len as usize)
            .ok_or_else(|| error("invalid guest buffer"))?
            .to_vec();
        self.release(ptr)?;
        self.release(slots)?;
        Ok(bytes)
    }

    pub(super) fn compile(source: &str) -> CoreResult<Vec<u8>> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        let quota = JsExecQuota::default();
        let mut guest = Self::new(&quota)?;
        let input = guest.write(source.as_bytes())?;
        let slots = guest.write(&[0; 8])?;
        let status = guest
            .compile
            .call(
                &mut guest.store,
                (
                    input,
                    source.len() as i32,
                    slots,
                    slots + 4,
                    heap_limit(&quota),
                ),
            )
            .map_err(error)?;
        let bytes = guest.read_result(slots)?;
        if status != 0 {
            return Err(error(String::from_utf8_lossy(&bytes)));
        }
        Ok(bytes)
    }

    pub(super) fn load(code: &[u8], request: &JsExecRequest) -> CoreResult<Self> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        let mut guest = Self::new(&request.quota)?;
        let allowed = serde_json::to_vec(&request.allowed_tools).map_err(error)?;
        let bytes = guest.write(code)?;
        let tools = guest.write(&allowed)?;
        let status = guest
            .load
            .call(
                &mut guest.store,
                (
                    bytes,
                    code.len() as i32,
                    tools,
                    allowed.len() as i32,
                    heap_limit(&request.quota),
                ),
            )
            .map_err(error)?;
        if status != 0 {
            return Err(error("cannot load local bytecode"));
        }
        guest.release(bytes)?;
        guest.release(tools)?;
        Ok(guest)
    }

    pub(super) fn memory_used(&self) -> usize {
        self.memory.data_size(&self.store)
    }

    pub(super) fn invoke(
        &mut self,
        kind: &str,
        request: &JsExecRequest,
        tx: mpsc::UnboundedSender<HostCommand>,
    ) -> CoreResult<JsExecOutcome> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        #[derive(Serialize)]
        struct Call<'a> {
            kind: &'a str,
            input: &'a Value,
            changed: bool,
        }
        reset(&mut self.store, &request.quota)?;
        let channel = bridge(request, tx);
        self.store.data_mut().bridge = Arc::clone(&channel);
        let next = request.input.get("config");
        let bytes = serde_json::to_vec(&Call {
            kind,
            input: &request.input,
            changed: self.config.is_some() && next.is_some() && self.config.as_ref() != next,
        })
        .map_err(error)?;
        let ptr = self.write(&bytes)?;
        let slots = self.write(&[0; 8])?;
        let status = self
            .call
            .call(&mut self.store, (ptr, bytes.len() as i32, slots, slots + 4))
            .map_err(|e| WasmtimePtcRuntime::map_ptc_error(e, &channel))?;
        if status < 0 {
            return Err(error("invalid request or unfinished guest work"));
        }
        let response = self.read_result(slots)?;
        self.release(ptr)?;
        let envelope: GuestEvalEnvelope = serde_json::from_slice(&response).map_err(error)?;
        if !envelope.ok {
            return Err(error(
                envelope.message.as_deref().unwrap_or("plugin failed"),
            ));
        }
        let mut guard = channel.lock().map_err(|_| error("bridge lock poisoned"))?;
        if guard.started_calls != guard.records.len() || guard.timed_out {
            return Err(error("unfinished host calls"));
        }
        let used = guard.records.len();
        guard.records.clear();
        guard.cmd_tx.close_channel();
        self.config = next.cloned();
        let raw = if envelope.value.is_null() && !envelope.output.is_empty() {
            serde_json::json!({"console":envelope.output.concat()})
        } else {
            envelope.value
        };
        let (output, output_truncated) = cap_ptc_output(raw, request.quota.max_output_bytes);
        Ok(JsExecOutcome {
            output,
            output_truncated,
            tool_calls_used: used,
            fuel_used: request
                .quota
                .max_fuel
                .saturating_sub(self.store.get_fuel().unwrap_or(0)),
        })
    }

    pub(super) fn dispose(mut self, quota: &JsExecQuota) -> bool {
        let mut request = isolated_request(quota);
        request.quota.max_wall_ms = request.quota.max_wall_ms.min(100);
        request.quota.max_tool_calls = 0;
        request.input = serde_json::json!({});
        self.invoke("dispose", &request, mpsc::unbounded().0)
            .is_ok()
    }
}
