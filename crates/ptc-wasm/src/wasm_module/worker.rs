//! Reuse Wasmtime's allocation slots and link state, never a guest that
//! previously saw an HTTP request. A spare is an activated, unbound guest.
use super::*;
use crate::process::Callbacks;
use instance::Prelinked;
use std::{future::Future, sync::OnceLock};
use tokio::task::JoinSet;
use wasmtime::{Config, InstanceAllocationStrategy, PoolingAllocationConfig};

const SLOTS: u32 = MAX_CONCURRENT_GUEST_CALLS as u32 + 1;

/// Only the single-module child engine uses these limits. Dropping a store
/// returns its slots to Wasmtime, which resets memory, tables and globals.
pub(crate) fn configure_process_allocator(config: &mut Config) {
    let mut pool = PoolingAllocationConfig::default();
    pool.total_core_instances(SLOTS)
        .total_component_instances(0)
        .total_memories(SLOTS)
        .total_tables(SLOTS)
        .total_gc_heaps(SLOTS)
        // A suspended host import can reenter Wasm to allocate its reply.
        .total_stacks(2 * SLOTS)
        .max_memory_size(MAX_MEMORY)
        .table_elements(MAX_TABLE_ELEMENTS)
        .async_stack_keep_resident(16 * 1024)
        .table_keep_resident(4096);
    config
        .memory_reservation(MAX_MEMORY as u64)
        .async_stack_zeroing(true)
        .allocation_strategy(InstanceAllocationStrategy::Pooling(pool));
}

enum Backend {
    Native(Box<(WasmModuleHost, Prelinked)>),
    Portable(Box<portable::Program>),
}

enum Guest {
    Native(Box<instance::Guest>),
    Portable(Box<portable::Instance>),
}

impl Guest {
    async fn process_http(&mut self, callbacks: Callbacks, request: &Value) -> Result<Value> {
        match self {
            Self::Native(guest) => guest.process_http(callbacks, request).await,
            Self::Portable(guest) => guest.process_http(callbacks, request).await,
        }
    }

    async fn dispose(self) {
        match self {
            Self::Native(guest) => guest.dispose().await,
            Self::Portable(guest) => guest.dispose().await,
        }
    }
}

struct Image {
    backend: Backend,
    wall: Duration,
    settings: Value,
    // Scoped to this immutable module and its expected signed manifest.
    checked_manifest: OnceLock<Box<[u8]>>,
}

impl Image {
    async fn start(&self, settings: Value) -> Result<Guest> {
        match &self.backend {
            Backend::Native(native) => {
                let (code, linked) = native.as_ref();
                let guest = instance::Guest::start_prelinked(
                    code,
                    settings,
                    linked,
                    Some(&self.checked_manifest),
                )
                .await?;
                Ok(Guest::Native(Box::new(guest)))
            }
            Backend::Portable(program) => {
                let guest = program.start(settings, &self.checked_manifest).await?;
                Ok(Guest::Portable(Box::new(guest)))
            }
        }
    }

    async fn prime(&self) -> Result<Guest> {
        tokio::time::timeout(self.wall, self.start(self.settings.clone()))
            .await
            .map_err(|_| Error::msg("wasm guest preflight timed out"))?
    }
}

/// Only the requesting task waits for an in-progress activation. The
/// completed task stays in the set until its result is taken, so at most one
/// extra instance is being activated or ready at a time.
pub(crate) struct ProcessModule {
    image: Arc<Image>,
    initial: Option<Guest>,
    spare: JoinSet<Result<Guest>>,
}

type Reply = std::result::Result<Value, abi::PluginError>;

impl ProcessModule {
    pub(crate) async fn new(code: WasmModuleHost, settings: Value) -> Result<Self> {
        let linked = Prelinked::new(&code.module)?;
        let wall = code.limits.wall();
        Self::prepare(Backend::Native(Box::new((code, linked))), wall, settings).await
    }

    pub(crate) async fn portable(program: PortableProgram, settings: Value) -> Result<Self> {
        let wall = program.limits.wall();
        Self::prepare(Backend::Portable(Box::new(program)), wall, settings).await
    }

    async fn prepare(backend: Backend, wall: Duration, settings: Value) -> Result<Self> {
        let image = Arc::new(Image {
            backend,
            wall,
            settings,
            checked_manifest: OnceLock::new(),
        });
        let initial = Some(image.prime().await?);
        Ok(Self {
            image,
            initial,
            spare: JoinSet::new(),
        })
    }

    pub(crate) fn is_native(&self) -> bool {
        matches!(self.image.backend, Backend::Native(_))
    }

    pub(crate) fn matches_settings(&self, settings: &Value) -> bool {
        *settings == self.image.settings
    }

    pub(crate) fn prepare_spare(&mut self) {
        if self.initial.is_none() && self.spare.is_empty() {
            let image = self.image.clone();
            self.spare.spawn(async move { image.prime().await });
        }
    }

    fn ready(&mut self) -> Option<Guest> {
        self.initial
            .take()
            .or_else(|| self.spare.try_join_next()?.ok()?.ok())
    }

    fn checkout(
        &mut self,
        settings: Value,
    ) -> impl Future<Output = Result<Guest>> + Send + 'static {
        let image = self.image.clone();
        let matches = self.matches_settings(&settings);
        let ready = if matches { self.ready() } else { None };
        // Move the task *before* spawning the invocation. A pending activation
        // becomes that invocation's slot, and dropping the future (including
        // before its first poll) cancels the task instead of detaching it.
        let pending = (matches && !self.spare.is_empty()).then(|| std::mem::take(&mut self.spare));
        async move {
            if let Some(guest) = ready {
                return Ok(guest);
            }
            if let Some(mut pending) = pending {
                if let Some(Ok(Ok(guest))) = pending.join_next().await {
                    return Ok(guest);
                }
            }
            // A failed speculative start must not prevent normal activation.
            image.start(settings).await
        }
    }

    pub(crate) fn invoke(
        &mut self,
        settings: Value,
        request: Value,
        callbacks: Callbacks,
    ) -> impl Future<Output = Reply> + Send + 'static {
        let wall = self.image.wall;
        let guest = self.checkout(settings);
        async move {
            let invoke = async {
                let mut guest = guest.await?;
                let result = guest.process_http(callbacks, &request).await;
                guest.dispose().await;
                result
            };
            tokio::time::timeout(wall, invoke)
                .await
                .map_err(|_| abi::PluginError::new("timeout", "wasm guest timed out"))?
                .map_err(|_| abi::PluginError::new("unavailable", "wasm guest failed"))
        }
    }

    pub(crate) async fn shutdown(mut self) {
        if let Some(guest) = self.ready() {
            guest.dispose().await;
        }
        self.spare.shutdown().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::{Engine, Instance, Store};

    async fn module() -> ProcessModule {
        let manifest = crate::process::tests::manifest();
        let bytes = crate::wasm_module::tests::fixture_with_import(
            &manifest,
            "",
            "i64.const 0",
            "events_request",
            Value::Null,
        );
        let engine = crate::ptc::worker_engine().unwrap();
        let code = WasmModuleHost::compile_process(&bytes, manifest, engine).unwrap();
        ProcessModule::new(code, json!({})).await.unwrap()
    }

    #[tokio::test]
    async fn preflight_and_prefetch_each_supply_only_one_unbound_guest() {
        let mut module = module().await;
        module.prepare_spare();
        assert!(module.spare.is_empty());
        module.checkout(json!({})).await.unwrap().dispose().await;
        assert!(module.initial.is_none());

        module.prepare_spare();
        module.prepare_spare();
        assert_eq!(module.spare.len(), 1);
        module.checkout(json!({})).await.unwrap().dispose().await;
        assert!(module.spare.is_empty());
        module.prepare_spare();
        module.shutdown().await;
    }

    #[tokio::test]
    async fn only_matching_requests_claim_pending_activation_and_do_not_duplicate_it() {
        let mut module = module().await;
        module.checkout(json!({})).await.unwrap().dispose().await;
        let (resume, paused) = tokio::sync::oneshot::channel();
        let image = module.image.clone();
        module.spare.spawn(async move {
            paused.await.unwrap();
            image.prime().await
        });
        drop(module.checkout(json!({"other": true})));
        assert_eq!(module.spare.len(), 1);
        let mut checkout = Box::pin(module.checkout(json!({})));
        assert!(module.spare.is_empty());
        assert!(futures::poll!(checkout.as_mut()).is_pending());
        resume.send(()).unwrap();
        checkout.await.unwrap().dispose().await;
        module.shutdown().await;
    }

    #[tokio::test]
    async fn cancelled_checkout_aborts_its_spare_and_failed_prefetch_falls_back() {
        let mut module = module().await;
        module.checkout(json!({})).await.unwrap().dispose().await;
        let (mut resume, paused) = tokio::sync::oneshot::channel::<()>();
        module.spare.spawn(async move {
            let _ = paused.await;
            Err(Error::msg("unexpected resume"))
        });
        // Cancellation may occur before the invocation has ever been polled.
        drop(module.checkout(json!({})));
        tokio::time::timeout(Duration::from_secs(2), resume.closed())
            .await
            .expect("checkout left an activation task running");
        module
            .spare
            .spawn(async { Err(Error::msg("failed prefetch")) });
        module.checkout(json!({})).await.unwrap().dispose().await;
        assert!(module.spare.is_empty());
        module.shutdown().await;
    }

    #[test]
    fn exhausted_pool_reclaims_a_clean_slot_after_a_trap() {
        // A separate engine lets us fill all the slots without affecting
        // concurrently running worker tests.
        let mut config = crate::ptc::base_config();
        configure_process_allocator(&mut config);
        let engine = Engine::new(&config).unwrap();
        let bytes = wat::parse_str(
            r#"(module
                (memory 1)
                (table 1 funcref)
                (global $n (mut i32) (i32.const 0))
                (func $f)
                (elem declare func $f)
                (func (export "clean")
                    global.get $n if unreachable end
                    i32.const 0 i32.load if unreachable end
                    i32.const 0 table.get 0 ref.is_null i32.eqz if unreachable end)
                (func (export "fail")
                    i32.const 1 global.set $n
                    i32.const 0 i32.const 1 i32.store
                    i32.const 0 ref.func $f table.set 0
                    unreachable))"#,
        )
        .unwrap();
        let module = Module::from_binary(&engine, &bytes).unwrap();
        let instantiate = || -> Result<_> {
            let mut store = Store::new(&engine, ());
            let instance = Instance::new(&mut store, &module, &[])?;
            Ok((store, instance))
        };
        let mut slots: Vec<_> = (0..SLOTS).map(|_| instantiate().unwrap()).collect();
        assert!(instantiate().is_err());
        let (mut store, instance) = slots.pop().unwrap();
        let fail = instance
            .get_typed_func::<(), ()>(&mut store, "fail")
            .unwrap();
        assert!(fail.call(&mut store, ()).is_err());
        drop(store);
        // Only the dirty slot is free, so no untouched slot can hide a leak.
        let (mut store, instance) = instantiate().unwrap();
        instance
            .get_typed_func::<(), ()>(&mut store, "clean")
            .unwrap()
            .call(&mut store, ())
            .unwrap();
    }
}
