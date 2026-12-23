//! ABI v1. Nothing from the QuickJS WASI linker is available to these guests.
use super::*;
use crate::process::{Callbacks, HostCall, MAX_GUEST_FRAME_BYTES as FRAME, MAX_HOST_CALLS};
use crate::ptc::EPOCH_TICK_MS;
use serde::Deserialize;
use std::sync::OnceLock;
use wasmtime::{Caller, Linker, Memory, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

pub(super) const HOST_REQUEST: usize = MIB / 4;

enum ImportTarget {
    Local(Box<(ScopedHostApi, PrincipalContext)>),
    Process(Callbacks),
}

struct State {
    limits: StoreLimits,
    caller: Option<ImportTarget>,
    calls_left: u32,
}

fn reset(store: &mut Store<State>, limits: WasmModuleLimits) -> Result<()> {
    store.set_fuel(limits.max_fuel)?;
    store.set_epoch_deadline(limits.max_wall_ms.div_ceil(EPOCH_TICK_MS));
    store.data_mut().calls_left = MAX_HOST_CALLS;
    Ok(())
}

struct Buffer(Vec<u8>);
impl std::io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > FRAME - self.0.len() {
            return Err(std::io::Error::other("guest frame too large"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = Buffer(Vec::new());
    serde_json::to_writer(&mut bytes, value)
        .map_err(|_| Error::msg("cannot encode guest frame"))?;
    Ok(bytes.0)
}

pub(super) fn slice(memory: &[u8], ptr: u32, len: u32, limit: usize) -> Result<&[u8]> {
    if ptr == 0 || len == 0 || len as usize > limit {
        return Err(Error::msg("invalid guest buffer"));
    }
    let end = ptr
        .checked_add(len)
        .ok_or_else(|| Error::msg("guest pointer overflow"))?;
    memory
        .get(ptr as usize..end as usize)
        .ok_or_else(|| Error::msg("guest buffer out of bounds"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventReq {
    topic: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventTargetReq {
    target_plugin_id: String,
    topic: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EventCapabilityReq {
    capability: String,
    topic: String,
    payload: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyReq {
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SetReq {
    key: String,
    value: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrefixReq {
    prefix: String,
}

fn validate_topic(topic: &str) -> Result<()> {
    if topic.is_empty() || topic.len() > 512 {
        return Err(Error::msg("invalid guest topic"));
    }
    Ok(())
}

fn event_request(raw: &[u8]) -> Result<EventReq> {
    let req: EventReq =
        serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
    validate_topic(&req.topic)?;
    Ok(req)
}

fn target_request(raw: &[u8]) -> Result<EventTargetReq> {
    let req: EventTargetReq =
        serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
    validate_topic(&req.topic)?;
    if req.target_plugin_id.is_empty() || req.target_plugin_id.len() > 128 {
        return Err(Error::msg("invalid guest target plugin"));
    }
    Ok(req)
}

fn capability_request(raw: &[u8]) -> Result<EventCapabilityReq> {
    let req: EventCapabilityReq =
        serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
    validate_topic(&req.topic)?;
    if req.capability.is_empty() || req.capability.len() > 512 {
        return Err(Error::msg("invalid guest capability"));
    }
    Ok(req)
}

pub(super) fn process_call(op: &[u8], raw: &[u8]) -> Result<HostCall> {
    Ok(match op {
        b"events_request" => {
            let EventReq { topic, payload } = event_request(raw)?;
            HostCall::EventsRequest { topic, payload }
        }
        b"events_request_bound" => {
            let req = target_request(raw)?;
            HostCall::EventsRequestBound {
                target_plugin_id: req.target_plugin_id,
                topic: req.topic,
                payload: req.payload,
            }
        }
        b"events_request_capability_bound" => {
            let req = capability_request(raw)?;
            HostCall::EventsRequestCapabilityBound {
                capability: req.capability,
                topic: req.topic,
                payload: req.payload,
            }
        }
        _ => return Err(Error::msg("unsupported process import")),
    })
}

fn validate_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 512 {
        return Err(Error::msg("invalid guest storage key"));
    }
    Ok(())
}

fn map_host_err(code: &str, err: impl std::fmt::Display) -> abi::PluginError {
    let mut msg = err.to_string();
    if msg.len() > 512 {
        msg.truncate(512);
    }
    abi::PluginError::new(code, msg)
}

async fn dispatch_host_op(
    op: &[u8],
    raw: &[u8],
    host: &ScopedHostApi,
    principal: &PrincipalContext,
) -> Result<std::result::Result<Value, abi::PluginError>> {
    match op {
        b"events_request" => {
            let req = event_request(raw)?;
            Ok(host
                .events_request(principal, req.topic, req.payload)
                .await
                .map_err(|e| map_host_err("event_request", e)))
        }
        b"events_request_capability_bound" => {
            let req = capability_request(raw)?;
            Ok(host
                .events_request_capability_bound(
                    principal,
                    &req.capability,
                    &req.topic,
                    req.payload,
                )
                .await
                .map(|v| json!(v))
                .map_err(|e| map_host_err("event_request_capability_bound", e)))
        }
        b"events_request_to" | b"events_request_bound" => {
            let req = target_request(raw)?;
            if op == b"events_request_bound" {
                return Ok(host
                    .events_request_bound(principal, &req.target_plugin_id, &req.topic, req.payload)
                    .await
                    .map(|v| json!(v))
                    .map_err(|e| map_host_err("event_request_bound", e)));
            }
            Ok(host
                .events_request_to(principal, &req.target_plugin_id, req.topic, req.payload)
                .await
                .map_err(|e| map_host_err("event_request_to", e)))
        }
        b"events_publish" => {
            let req = event_request(raw)?;
            Ok(host
                .events_publish(principal, req.topic, req.payload)
                .await
                .map(|_| Value::Null)
                .map_err(|e| map_host_err("event_publish", e)))
        }
        b"storage_get" => {
            let req: KeyReq =
                serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
            validate_key(&req.key)?;
            Ok(host
                .storage_get(&principal.tenant_id, &req.key)
                .await
                .map(|opt| json!({"found": opt.is_some(), "value": opt}))
                .map_err(|e| map_host_err("storage_get", e)))
        }
        b"storage_append_once" => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct Append {
                prefix: String,
                item: String,
                value: Value,
            }
            let req: Append =
                serde_json::from_slice(raw).map_err(|_| Error::msg("invalid append request"))?;
            Ok(host
                .storage_append_once(&principal.tenant_id, &req.prefix, &req.item, req.value)
                .await
                .map_err(|e| map_host_err("storage_append_once", e)))
        }
        b"storage_set" => {
            let req: SetReq =
                serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
            validate_key(&req.key)?;
            Ok(host
                .storage_set(&principal.tenant_id, &req.key, req.value)
                .await
                .map(|()| Value::Null)
                .map_err(|e| map_host_err("storage_set", e)))
        }
        b"storage_delete" => {
            let req: KeyReq =
                serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
            validate_key(&req.key)?;
            Ok(host
                .storage_delete(&principal.tenant_id, &req.key)
                .await
                .map(Value::Bool)
                .map_err(|e| map_host_err("storage_delete", e)))
        }
        b"storage_delete_many" => {
            let keys: Vec<String> =
                serde_json::from_slice(raw).map_err(|_| Error::msg("invalid storage keys"))?;
            if keys.len() > 32 {
                return Err(Error::msg("too many guest storage keys"));
            }
            for key in &keys {
                validate_key(key)?;
            }
            for key in keys {
                if let Err(err) = host.storage_delete(&principal.tenant_id, &key).await {
                    return Ok(Err(map_host_err("storage_delete", err)));
                }
            }
            Ok(Ok(Value::Null))
        }
        b"storage_list" => {
            let req: PrefixReq =
                serde_json::from_slice(raw).map_err(|_| Error::msg("invalid guest request"))?;
            if req.prefix.len() > 512 {
                return Err(Error::msg("invalid guest storage prefix"));
            }
            Ok(host
                .storage_list(&principal.tenant_id, &req.prefix)
                .await
                .map(|keys| json!(keys))
                .map_err(|e| map_host_err("storage_list", e)))
        }
        b"runtime_profile" => Ok(Ok(Value::String(host.runtime_profile().to_owned()))),
        b"clock_now_ms" => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64;
            Ok(Ok(json!(now)))
        }
        _ => Err(Error::msg("unsupported guest operation")),
    }
}

async fn host_call(
    mut caller: Caller<'_, State>,
    (op, op_len, ptr, len): (u32, u32, u32, u32),
) -> Result<u64> {
    // Detach authority before calling any guest allocator. Neither recursive
    // imports nor startup/disposal may act on behalf of a prior caller.
    let mut target = caller
        .data_mut()
        .caller
        .take()
        .ok_or_else(|| Error::msg("missing wasm guest caller"))?;
    caller.data_mut().calls_left = caller
        .data()
        .calls_left
        .checked_sub(1)
        .ok_or_else(|| Error::msg("guest host-call budget exhausted"))?;
    let memory = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or_else(|| Error::msg("missing guest memory"))?;
    let (op_bytes, raw_bytes) = {
        let data = memory.data(&caller);
        (
            slice(data, op, op_len, 64)?.to_vec(),
            slice(data, ptr, len, HOST_REQUEST)?.to_vec(),
        )
    };
    let reply = match &mut target {
        ImportTarget::Local(binding) => {
            dispatch_host_op(&op_bytes, &raw_bytes, &binding.0, &binding.1).await?
        }
        ImportTarget::Process(callbacks) => {
            callbacks
                .request(process_call(&op_bytes, &raw_bytes)?)
                .await?
        }
    };
    let bytes = encode(&reply)?;
    let size = bytes.len() as u32;
    let alloc = caller
        .get_export("__agistack_alloc")
        .and_then(|e| e.into_func())
        .ok_or_else(|| Error::msg("missing guest allocator"))?
        .typed::<u32, u32>(&caller)?;
    let out = alloc.call_async(&mut caller, size).await?;
    slice(memory.data(&caller), out, size, FRAME)?;
    memory.write(&mut caller, out as usize, &bytes)?;
    caller.data_mut().caller = Some(target);
    Ok((u64::from(out) << 32) | u64::from(size))
}

/// The only allowed import is an unbound trampoline. Its authorization
/// context is installed into the private store only for one invocation.
pub(super) struct Prelinked(wasmtime::InstancePre<State>);

impl Prelinked {
    pub(super) fn new(module: &Module) -> Result<Self> {
        let mut linker = Linker::<State>::new(module.engine());
        linker.func_wrap_async("env", IMPORT, |caller, params| {
            Box::new(host_call(caller, params))
        })?;
        Ok(Self(linker.instantiate_pre(module)?))
    }
}

pub(super) fn check_manifest(
    bytes: &[u8],
    expected: &PluginManifestV2,
    checked: Option<&OnceLock<Box<[u8]>>>,
) -> Result<()> {
    if checked
        .and_then(OnceLock::get)
        .is_some_and(|old| old.as_ref() == bytes)
    {
        return Ok(());
    }
    let actual: PluginManifestV2 =
        serde_json::from_slice(bytes).map_err(|_| Error::msg("invalid guest response"))?;
    if actual != *expected {
        return Err(Error::msg("wasm guest manifest mismatch"));
    }
    if let Some(checked) = checked {
        checked.get_or_init(|| bytes.into());
    }
    Ok(())
}

pub(super) struct Guest {
    store: Store<State>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    free: TypedFunc<(u32, u32), ()>,
    invoke: TypedFunc<(u32, u32, u32), u64>,
    dispose: TypedFunc<(), ()>,
    limits: WasmModuleLimits,
    config: Value,
    previous: Option<PrincipalContext>,
    execution: Option<agistack_runtime::event_bus::ExecutionIdentity>,
}

impl Guest {
    pub(super) async fn start(code: &WasmModuleHost, config: Value) -> Result<Self> {
        Self::start_prelinked(code, config, &Prelinked::new(&code.module)?, None).await
    }

    pub(super) async fn start_prelinked(
        code: &WasmModuleHost,
        config: Value,
        linked: &Prelinked,
        checked_manifest: Option<&OnceLock<Box<[u8]>>>,
    ) -> Result<Self> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        let mut store = Store::new(
            linked.0.module().engine(),
            State {
                limits: StoreLimitsBuilder::new()
                    .instances(1)
                    .memories(1)
                    .tables(1)
                    .table_elements(MAX_TABLE_ELEMENTS)
                    .memory_size(code.limits.max_memory_bytes)
                    .trap_on_grow_failure(true)
                    .build(),
                caller: None,
                calls_left: 0,
            },
        );
        store.limiter(|state| &mut state.limits);
        if code.manifest.runtime.is_process() {
            // Yield CPU-bound guest code to observe cancellation as well as the
            // existing hard epoch deadline, fuel and memory limits.
            store.fuel_async_yield_interval(Some(1_000_000))?;
        }
        reset(&mut store, code.limits)?;
        let instance = linked.0.instantiate_async(&mut store).await?;
        let version = instance.get_typed_func::<(), u32>(&mut store, "__agistack_abi_version")?;
        if version.call_async(&mut store, ()).await? != 1 {
            return Err(Error::msg("unsupported wasm guest ABI"));
        }
        let manifest = instance.get_typed_func::<(), u64>(&mut store, "__agistack_manifest")?;
        let activate =
            instance.get_typed_func::<(u32, u32), u64>(&mut store, "__agistack_activate")?;
        let mut guest = Self {
            memory: instance
                .get_memory(&mut store, "memory")
                .ok_or_else(|| Error::msg("missing memory"))?,
            alloc: instance.get_typed_func(&mut store, "__agistack_alloc")?,
            free: instance.get_typed_func(&mut store, "__agistack_dealloc")?,
            invoke: instance.get_typed_func(&mut store, "__agistack_invoke")?,
            dispose: instance.get_typed_func(&mut store, "__agistack_dispose")?,
            store,
            limits: code.limits,
            config,
            previous: None,
            execution: None,
        };
        // Always run the export and check its buffer. Only byte-for-byte
        // matches with a validated output can skip parsing on this worker.
        let packed = manifest.call_async(&mut guest.store, ()).await?;
        guest
            .read_with(packed, None, |bytes| {
                check_manifest(bytes, &code.manifest, checked_manifest)
            })
            .await?;
        let input = guest.write(encode(&guest.config)?).await?;
        let packed = activate.call_async(&mut guest.store, input).await?;
        guest
            .read::<std::result::Result<(), abi::PluginError>>(packed, Some(input))
            .await?
            .map_err(|_| Error::msg("guest rejected activation"))?;
        Ok(guest)
    }

    pub(super) fn reusable(
        &self,
        host: &ScopedHostApi,
        principal: &PrincipalContext,
        config: &Value,
    ) -> bool {
        // Multiple users share the model adapter's system principal. Never let
        // its linear memory carry dialog content between distinct admissions.
        self.previous.as_ref().is_none_or(|last| {
            last == principal
                && (!host.has_stream_policy()
                    || self
                        .execution
                        .as_ref()
                        .is_some_and(|owner| host.same_execution(owner)))
        }) && self.config == *config
    }

    async fn write(&mut self, bytes: Vec<u8>) -> Result<(u32, u32)> {
        let len = bytes.len() as u32;
        let ptr = self.alloc.call_async(&mut self.store, len).await?;
        slice(self.memory.data(&self.store), ptr, len, FRAME)?;
        self.memory.write(&mut self.store, ptr as usize, &bytes)?;
        Ok((ptr, len))
    }

    async fn read<T: DeserializeOwned>(
        &mut self,
        packed: u64,
        input: Option<(u32, u32)>,
    ) -> Result<T> {
        self.read_with(packed, input, |bytes| {
            serde_json::from_slice(bytes).map_err(|_| Error::msg("invalid guest response"))
        })
        .await
    }

    async fn read_with<T>(
        &mut self,
        packed: u64,
        input: Option<(u32, u32)>,
        decode: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<T> {
        let output = ((packed >> 32) as u32, packed as u32);
        let bytes = slice(self.memory.data(&self.store), output.0, output.1, FRAME)?;
        let decoded = decode(bytes);
        if let Some((ptr, len)) = input {
            if ptr < output.0 + output.1 && output.0 < ptr + len {
                return Err(Error::msg("overlapping guest buffers"));
            }
            self.free.call_async(&mut self.store, (ptr, len)).await?;
        }
        self.free.call_async(&mut self.store, output).await?;
        decoded
    }

    /// Folds are pure. A fresh store has no previous principal, settings,
    /// mutable guest state or caller capable of making host imports.
    pub(super) async fn fold(
        code: &WasmModuleHost,
        input: &abi::ProjectionFoldInput,
    ) -> Result<Value> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        let mut guest = Self::start(code, json!({})).await?;
        let out = async {
            let (ptr, len) = guest.write(encode(input)?).await?;
            let result = guest
                .invoke
                .call_async(&mut guest.store, (4, ptr, len))
                .await?;
            guest
                .read::<std::result::Result<Value, abi::PluginError>>(result, Some((ptr, len)))
                .await?
                .map_err(|_| Error::msg("guest fold failed"))
        }
        .await;
        guest.dispose().await;
        out
    }

    pub(super) async fn invoke<T: Serialize + Sync, R: DeserializeOwned>(
        &mut self,
        host: &ScopedHostApi,
        principal: PrincipalContext,
        kind: u32,
        request: &T,
    ) -> Result<R> {
        self.previous = Some(principal.clone());
        if host.has_stream_policy() {
            self.execution = host.execution_identity();
        }
        // Policy calls operate only on adapter-supplied data. No service
        // guest receives a host import, even if it exports a normal event ABI.
        let caller = (kind != 5
            && !agistack_runtime::scoped_api::service::stream_service(host.manifest()))
        .then(|| ImportTarget::Local(Box::new((host.clone(), principal))));
        self.invoke_with(caller, kind, request).await
    }

    pub(super) async fn process_http(
        &mut self,
        callbacks: Callbacks,
        request: &Value,
    ) -> Result<Value> {
        self.invoke_with(Some(ImportTarget::Process(callbacks)), 2, request)
            .await
    }

    async fn invoke_with<T: Serialize + Sync, R: DeserializeOwned>(
        &mut self,
        caller: Option<ImportTarget>,
        kind: u32,
        request: &T,
    ) -> Result<R> {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        reset(&mut self.store, self.limits)?;
        let (ptr, len) = self.write(encode(request)?).await?;
        self.store.data_mut().caller = caller;
        let result = self
            .invoke
            .call_async(&mut self.store, (kind, ptr, len))
            .await;
        self.store.data_mut().caller = None;
        self.read::<std::result::Result<R, abi::PluginError>>(result?, Some((ptr, len)))
            .await?
            .map_err(|err| {
                if err.code == "conflict" {
                    Error::new(super::GuestConflict)
                } else {
                    Error::msg("guest invocation failed")
                }
            })
    }

    pub(super) async fn dispose(mut self) {
        let _epoch_guard = crate::ptc::ActiveEpochGuard::acquire();
        if reset(&mut self.store, self.limits).is_ok() {
            let _ = self.dispose.call_async(&mut self.store, ()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_cache_keeps_only_a_validated_output_and_checks_any_changed_bytes() {
        let manifest = crate::process::tests::manifest();
        let mut wrong = manifest.clone();
        wrong.id = "test.different".into();
        let wrong = serde_json::to_vec(&wrong).unwrap();
        let compact = serde_json::to_vec(&manifest).unwrap();
        let pretty = serde_json::to_vec_pretty(&manifest).unwrap();
        let checked = OnceLock::new();
        let verify = |bytes: &[u8]| check_manifest(bytes, &manifest, Some(&checked));
        assert!(verify(&wrong).is_err());
        assert!(checked.get().is_none());
        verify(&compact).unwrap();
        verify(&compact).unwrap();
        verify(&pretty).unwrap();
        assert!(verify(&wrong).is_err());
        assert!(verify(b"not JSON").is_err());
        assert_eq!(checked.get().unwrap().as_ref(), compact.as_slice());
    }
}
