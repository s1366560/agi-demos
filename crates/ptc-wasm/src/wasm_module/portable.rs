//! Short-lived execution tier for the bounded HTTP ABI while native code
//! compiles. No WASI, filesystem, ambient identity or direct host access.
use super::*;
use crate::process::{Callbacks, HostCall, MAX_GUEST_FRAME_BYTES as FRAME, MAX_HOST_CALLS};
use instance::{check_manifest, encode, process_call, slice, HOST_REQUEST};
use std::sync::OnceLock;
use wasmi::{
    errors::{LimiterError, MemoryError, TableError},
    Caller, CompilationMode, Config, EnforcedLimits, Engine, Linker, Memory, ResourceLimiter,
    Store, StoreLimits, StoreLimitsBuilder, TypedFunc, TypedResumableCall as Step, Val, WasmParams,
    WasmResults,
};

pub(crate) struct Program {
    module: wasmi::Module,
    linker: Linker<State>,
    manifest: PluginManifestV2,
    pub(super) limits: WasmModuleLimits,
}

struct State {
    limits: StoreLimits,
    pending: Option<(u32, u32, u32, u32)>,
}

// Wasmi reports a fuel pause through the growth failure hooks. Preserve
// OutOfFuel for drive() to resume while trapping real allocation failures.
impl ResourceLimiter for State {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        self.limits.memory_growing(current, desired, maximum)
    }

    fn memory_grow_failed(&mut self, error: &MemoryError) -> std::result::Result<(), LimiterError> {
        match error {
            MemoryError::OutOfFuel { .. } => Ok(()),
            _ => self.limits.memory_grow_failed(error),
        }
    }

    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> std::result::Result<bool, LimiterError> {
        self.limits.table_growing(current, desired, maximum)
    }

    fn table_grow_failed(&mut self, error: &TableError) -> std::result::Result<(), LimiterError> {
        match error {
            TableError::OutOfFuel { .. } => Ok(()),
            _ => self.limits.table_grow_failed(error),
        }
    }

    fn instances(&self) -> usize {
        self.limits.instances()
    }

    fn memories(&self) -> usize {
        self.limits.memories()
    }

    fn tables(&self) -> usize {
        self.limits.tables()
    }
}

// Suspend instead of running a nested executor. Only invoke can service a
// suspension. A trap from activation, disposal or an allocator fails closed.
fn suspend(
    mut caller: Caller<'_, State>,
    op: u32,
    op_len: u32,
    ptr: u32,
    len: u32,
) -> std::result::Result<u64, wasmi::Error> {
    caller.data_mut().pending = Some((op, op_len, ptr, len));
    Err(wasmi::Error::new("host callback"))
}

impl Program {
    pub(crate) fn compile(
        bytes: &[u8],
        manifest: PluginManifestV2,
        native: &wasmtime::Engine,
    ) -> Result<Self> {
        let limits = WasmModuleHost::checked_limits(
            bytes,
            &manifest,
            WasmModuleHost::requested_limits(&manifest),
        )?;
        if !manifest.runtime.is_process()
            || bytes.len() > 2 * MIB
            || !matches!(
                agistack_runtime::scoped_api::service::service_name(&manifest),
                Ok(None)
            )
            || manifest
                .routes
                .iter()
                .any(|r| r.method.eq_ignore_ascii_case("WS"))
        {
            return Err(Error::msg("native execution required"));
        }
        // Keep Wasmtime's feature and validity checks even on a miss. A start
        // function runs inside synchronous instantiation and cannot yield.
        Module::validate(native, bytes)?;
        if wasmparser::Parser::new(0)
            .parse_all(bytes)
            .any(|p| matches!(p, Err(_) | Ok(wasmparser::Payload::StartSection { .. })))
        {
            return Err(Error::msg("native instantiation required"));
        }
        let mut config = Config::default();
        config
            .consume_fuel(true)
            .compilation_mode(CompilationMode::Eager)
            .enforced_limits(EnforcedLimits::strict())
            .wasm_multi_memory(false);
        let engine = Engine::new(&config);
        let module = wasmi::Module::new(&engine, bytes).map_err(failed)?;
        for (index, import) in module.imports().enumerate() {
            if index != 0
                || import.module() != "env"
                || import.name() != IMPORT
                || !matches!(import.ty(), wasmi::ExternType::Func(_))
            {
                return Err(Error::msg("unexpected wasm guest import"));
            }
        }
        if !matches!(module.get_export("memory"), Some(wasmi::ExternType::Memory(m)) if !m.is_64())
        {
            return Err(Error::msg("guest requires private wasm32 memory"));
        }
        let mut linker = Linker::new(&engine);
        linker.func_wrap("env", IMPORT, suspend).map_err(failed)?;
        Ok(Self {
            module,
            linker,
            manifest,
            limits,
        })
    }

    pub(super) async fn start(
        &self,
        settings: Value,
        checked: &OnceLock<Box<[u8]>>,
    ) -> Result<Instance> {
        let state = State {
            limits: StoreLimitsBuilder::new()
                .instances(1)
                .memories(1)
                .tables(1)
                .table_elements(MAX_TABLE_ELEMENTS)
                .memory_size(self.limits.max_memory_bytes)
                .trap_on_grow_failure(true)
                .build(),
            pending: None,
        };
        let mut store = Store::new(self.module.engine(), state);
        store.limiter(|data| data);
        store.set_fuel(self.limits.max_fuel).map_err(failed)?;
        let instance = self
            .linker
            .instantiate_and_start(&mut store, &self.module)
            .map_err(failed)?;
        let remaining = store.get_fuel().map_err(failed)?;
        let mut guest = Instance {
            memory: instance
                .get_memory(&store, "memory")
                .ok_or_else(|| Error::msg("missing memory"))?,
            alloc: instance
                .get_typed_func(&store, "__agistack_alloc")
                .map_err(failed)?,
            free: instance
                .get_typed_func(&store, "__agistack_dealloc")
                .map_err(failed)?,
            invoke: instance
                .get_typed_func(&store, "__agistack_invoke")
                .map_err(failed)?,
            dispose: instance
                .get_typed_func(&store, "__agistack_dispose")
                .map_err(failed)?,
            store,
            max_fuel: self.limits.max_fuel,
            reserve: 0,
        };
        guest.reset(remaining)?;
        let version = instance
            .get_typed_func::<(), u32>(&guest.store, "__agistack_abi_version")
            .map_err(failed)?;
        let manifest = instance
            .get_typed_func::<(), u64>(&guest.store, "__agistack_manifest")
            .map_err(failed)?;
        let activate = instance
            .get_typed_func::<(u32, u32), u64>(&guest.store, "__agistack_activate")
            .map_err(failed)?;
        if guest.call(version, ()).await? != 1 {
            return Err(Error::msg("unsupported wasm guest ABI"));
        }
        let ptr = guest.call(manifest, ()).await?;
        check_manifest(guest.output(ptr)?, &self.manifest, Some(checked))?;
        guest.call(guest.free, unpack(ptr)).await?;
        let input = guest.write(encode(&settings)?).await?;
        let output = guest.call(activate, input).await?;
        guest.read::<()>(output, input).await?;
        Ok(guest)
    }
}

fn failed<T>(_: T) -> Error {
    Error::msg("wasm guest failed")
}

fn unpack(value: u64) -> (u32, u32) {
    ((value >> 32) as u32, value as u32)
}

pub(super) struct Instance {
    store: Store<State>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    free: TypedFunc<(u32, u32), ()>,
    invoke: TypedFunc<(u32, u32, u32), u64>,
    dispose: TypedFunc<(), ()>,
    max_fuel: u64,
    reserve: u64,
}

impl Instance {
    // Meter all functions, including the allocator used for callback replies,
    // against a single budget. Yield so cancellation and wall time are observed.
    const QUANTUM: u64 = 1_000_000;

    fn reset(&mut self, fuel: u64) -> Result<()> {
        let credit = fuel.min(Self::QUANTUM);
        self.reserve = fuel - credit;
        self.store.set_fuel(credit).map_err(failed)
    }

    async fn drive<R: WasmResults>(&mut self, mut step: Step<R>) -> Result<Step<R>> {
        while let Step::OutOfFuel(paused) = step {
            let left = self.store.get_fuel().map_err(failed)?;
            let credit = Self::QUANTUM
                .max(paused.required_fuel().saturating_sub(left))
                .min(self.reserve);
            if credit == 0 || credit + left < paused.required_fuel() {
                return Err(Error::msg("guest fuel exhausted"));
            }
            self.reserve -= credit;
            self.store.set_fuel(credit + left).map_err(failed)?;
            tokio::task::yield_now().await;
            step = paused.resume(&mut self.store).map_err(failed)?;
        }
        Ok(step)
    }

    async fn call<P: WasmParams, R: WasmResults>(
        &mut self,
        func: TypedFunc<P, R>,
        args: P,
    ) -> Result<R> {
        let step = func.call_resumable(&mut self.store, args).map_err(failed)?;
        match self.drive(step).await? {
            Step::Finished(value) => Ok(value),
            _ => Err(Error::msg("unexpected guest import")),
        }
    }

    async fn write(&mut self, bytes: Vec<u8>) -> Result<(u32, u32)> {
        let len = bytes.len() as u32;
        let ptr = self.call(self.alloc, len).await?;
        slice(self.memory.data(&self.store), ptr, len, FRAME)?;
        self.memory
            .write(&mut self.store, ptr as usize, &bytes)
            .map_err(failed)?;
        Ok((ptr, len))
    }

    fn output(&self, packed: u64) -> Result<&[u8]> {
        let (ptr, len) = unpack(packed);
        slice(self.memory.data(&self.store), ptr, len, FRAME)
    }

    async fn read<R: DeserializeOwned>(&mut self, packed: u64, input: (u32, u32)) -> Result<R> {
        let bytes = self.output(packed)?;
        let output = unpack(packed);
        if input.0 < output.0 + output.1 && output.0 < input.0 + input.1 {
            return Err(Error::msg("overlapping guest buffers"));
        }
        let value = serde_json::from_slice::<std::result::Result<R, abi::PluginError>>(bytes)
            .map_err(failed)?;
        self.call(self.free, input).await?;
        self.call(self.free, output).await?;
        value.map_err(failed)
    }

    fn callback(&mut self) -> Result<HostCall> {
        let (op, op_len, ptr, len) = self
            .store
            .data_mut()
            .pending
            .take()
            .ok_or_else(|| failed(()))?;
        let data = self.memory.data(&self.store);
        process_call(
            slice(data, op, op_len, 64)?,
            slice(data, ptr, len, HOST_REQUEST)?,
        )
    }

    pub(super) async fn process_http(
        &mut self,
        mut callbacks: Callbacks,
        request: &Value,
    ) -> Result<Value> {
        self.reset(self.max_fuel)?;
        let input = self.write(encode(request)?).await?;
        let mut step = self
            .invoke
            .call_resumable(&mut self.store, (2, input.0, input.1))
            .map_err(failed)?;
        for count in 0..=MAX_HOST_CALLS {
            match self.drive(step).await? {
                Step::Finished(output) => return self.read(output, input).await,
                Step::HostTrap(paused) if count < MAX_HOST_CALLS => {
                    let reply = callbacks.request(self.callback()?).await?;
                    let (ptr, len) = self.write(encode(&reply)?).await?;
                    let result = (u64::from(ptr) << 32) | u64::from(len);
                    step = paused
                        .resume(&mut self.store, &[Val::I64(result as i64)])
                        .map_err(failed)?;
                }
                _ => return Err(Error::msg("guest host-call budget exhausted")),
            }
        }
        Err(failed(()))
    }

    pub(super) async fn dispose(mut self) {
        if self.reset(self.max_fuel).is_ok() {
            let _ = self.call(self.dispose, ()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_growth_can_span_fuel_slices_but_not_exceed_either_budget() {
        let mut manifest = crate::process::tests::manifest();
        manifest.runtime.limits.max_memory_bytes = Some(96 * MIB);
        let bytes = crate::wasm_module::tests::fixture_with_import(
            &manifest,
            "",
            "local.get 1 memory.grow i64.extend_i32_u",
            "events_request",
            Value::Null,
        );
        let engine = crate::ptc::worker_engine().unwrap();
        let program = Program::compile(&bytes, manifest, engine).unwrap();
        let mut guest = program.start(json!({}), &OnceLock::new()).await.unwrap();
        // Wasmi charges 1,024,000 fuel for 1,000 pages, more than one 1M-fuel slice.
        let invoke = guest.invoke;
        guest.reset(Instance::QUANTUM).unwrap();
        assert!(guest.call(invoke, (2, 1000, 0)).await.is_err());
        assert_eq!(guest.memory.size(&guest.store), 1);
        guest.reset(guest.max_fuel).unwrap();
        assert_eq!(guest.call(invoke, (2, 1000, 0)).await.unwrap(), 1);
        assert_eq!(guest.memory.size(&guest.store), 1001);
        // One page past the manifest's 1,536-page (96 MiB) limit must still trap.
        assert!(guest.call(invoke, (2, 536, 0)).await.is_err());
        assert_eq!(guest.memory.size(&guest.store), 1001);
    }
}
