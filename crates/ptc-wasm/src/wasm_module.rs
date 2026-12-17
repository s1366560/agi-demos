//! Compiled wasm32 guest adapter. The host supplies a trusted manifest and
//! caller. Guest bytes can neither select a grant set nor invent a caller.
mod instance;
#[cfg(test)]
mod tests;

use std::{sync::Arc, time::Duration};

use agistack_plugin_abi as abi;
use agistack_runtime::scoped_api::guest::{bind_guest, GuestCallbacks, GuestEventKind};
use agistack_runtime::{
    route_handler, EffectState, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use wasmtime::{Error, ExternType, Module, Result};

use crate::ptc::shared_engine;
use instance::Guest;

const MIB: usize = 1024 * 1024;
const IMPORT: &str = "__agistack_host_call";

/// Administratively set ceilings. A manifest may only lower these budgets.
#[derive(Clone, Copy, Debug)]
pub struct WasmModuleLimits {
    pub max_memory_bytes: usize,
    pub max_fuel: u64,
    pub max_wall_ms: u64,
}

impl Default for WasmModuleLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 16 * MIB,
            max_fuel: 100_000_000,
            max_wall_ms: 5_000,
        }
    }
}

impl WasmModuleLimits {
    fn wall(self) -> Duration {
        Duration::from_millis(self.max_wall_ms)
    }
}

/// Compile once off the request path. Mount through HostKernel::mount_plugin
/// on a Tokio runtime with a timer. Each mount owns a separate warm instance.
#[derive(Clone)]
pub struct WasmModuleHost {
    module: Module,
    manifest: PluginManifestV2,
    limits: WasmModuleLimits,
}

impl WasmModuleHost {
    pub fn compile(bytes: &[u8], expected: PluginManifestV2) -> Result<Self> {
        Self::compile_with_limits(bytes, expected, WasmModuleLimits::default())
    }

    pub fn compile_with_limits(
        bytes: &[u8],
        expected: PluginManifestV2,
        mut limits: WasmModuleLimits,
    ) -> Result<Self> {
        expected.validate().map_err(Error::msg)?;
        if expected.runtime.kind != abi::PluginRuntimeKind::WasmModule {
            return Err(Error::msg("guest requires wasm_module manifest"));
        }
        let spec = &expected.runtime.limits;
        if let Some(fuel) = spec.max_fuel {
            limits.max_fuel = limits.max_fuel.min(fuel);
        }
        if let Some(ms) = spec.max_wall_ms {
            limits.max_wall_ms = limits.max_wall_ms.min(ms);
        }
        if let Some(bytes) = spec.max_memory_bytes {
            limits.max_memory_bytes = limits.max_memory_bytes.min(bytes);
        }
        if !(MIB..=256 * MIB).contains(&limits.max_memory_bytes)
            || !(1..=30_000).contains(&limits.max_wall_ms)
            || limits.max_fuel == 0
            || bytes.len() > 32 * MIB
        {
            return Err(Error::msg("invalid wasm module budget or size"));
        }
        let module = Module::from_binary(shared_engine().map_err(Error::msg)?, bytes)?;
        let service =
            agistack_runtime::scoped_api::service::service_name(&expected).map_err(Error::msg)?;
        if let Some(name) = service {
            if !matches!(
                module.get_export(&format!("__agistack_service_v1_{name}")),
                Some(ExternType::Func(_))
            ) {
                return Err(Error::msg("guest service export missing"));
            }
        } else if expected
            .routes
            .iter()
            .any(|r| r.method.eq_ignore_ascii_case("WS"))
        {
            return Err(Error::msg("WebSocket requires a scoped duplex service"));
        }
        for (i, import) in module.imports().enumerate() {
            if i != 0
                || import.module() != "env"
                || import.name() != IMPORT
                || !matches!(import.ty(), ExternType::Func(_))
            {
                return Err(Error::msg("unexpected wasm guest import"));
            }
        }
        match module.get_export("memory") {
            Some(ExternType::Memory(ty)) if !ty.is_shared() && !ty.is_64() => {}
            _ => return Err(Error::msg("guest requires private wasm32 memory")),
        }
        Ok(Self {
            module,
            manifest: expected,
            limits,
        })
    }

    fn guest_config(&self, host: &ScopedHostApi) -> Value {
        if matches!(
            agistack_runtime::scoped_api::service::service_name(&self.manifest),
            Ok(None)
        ) {
            host.settings_get()
        } else {
            json!({})
        }
    }

    async fn start(&self, config: Value) -> Result<Guest> {
        tokio::time::timeout(self.limits.wall(), Guest::start(self, config))
            .await
            .map_err(|_| Error::msg("wasm guest activation timed out"))?
    }
}

struct Mount {
    code: WasmModuleHost,
    host: ScopedHostApi,
    slot: Mutex<Option<Guest>>,
}

impl Mount {
    async fn invoke<T: Serialize + Sync, R: DeserializeOwned>(
        &self,
        principal: PrincipalContext,
        kind: u32,
        request: &T,
    ) -> Result<R> {
        tokio::time::timeout(self.code.limits.wall(), async {
            let mut slot = self.slot.lock().await;
            if self.host.effects().state() != EffectState::Active {
                return Err(Error::msg("guest is no longer active"));
            }
            let settings = self.code.guest_config(&self.host);
            // Never reuse another principal's linear memory. Take ownership
            // before awaiting so a trap or cancellation evicts the store.
            let mut guest = match slot.take() {
                Some(guest) if guest.reusable(&principal, &settings) => guest,
                previous => {
                    if let Some(guest) = previous {
                        guest.dispose().await;
                    }
                    self.code.start(settings).await?
                }
            };
            let value = guest.invoke(&self.host, principal, kind, request).await?;
            *slot = Some(guest);
            Ok(value)
        })
        .await
        .map_err(|_| Error::msg("wasm guest call timed out"))?
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for WasmModuleHost {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let mut binding = self.manifest.clone();
        binding.id = host.plugin_id().to_owned();
        if host.package_id() != self.manifest.id || host.manifest() != &binding {
            return Err(RuntimeError::Other("unexpected host binding".into()));
        }
        let guest = self
            .start(self.guest_config(host))
            .await
            .map_err(|e| RuntimeError::Other(format!("wasm guest activation failed: {e}")))?;
        let mount = Arc::new(Mount {
            code: self.clone(),
            host: host.clone(),
            slot: Mutex::new(Some(guest)),
        });
        let retired = mount.clone();
        host.on_dispose_async(move || async move {
            if let Some(guest) = retired.slot.lock().await.take() {
                guest.dispose().await;
            }
        });
        if agistack_runtime::scoped_api::service::service_name(&self.manifest)?.is_some() {
            return host.activate_guest_service(mount).await;
        }
        for projection in &self.manifest.projections {
            let code = self.clone();
            let projection_id = projection.id.clone();
            host.register_projection(&projection.id, move |state, event| {
                use futures::FutureExt;
                let input = abi::ProjectionFoldInput {
                    projection_id: projection_id.clone(),
                    state,
                    event: event.clone(),
                };
                // No imports may suspend a deterministic synchronous fold.
                // Wasmtime's fuel, epoch deadline and memory limits still apply.
                Guest::fold(&code, &input)
                    .now_or_never()
                    .and_then(Result::ok)
                    .ok_or_else(|| RuntimeError::Other("wasm projection failed".into()))
            })?;
        }
        for route in &self.manifest.routes {
            if route.method.eq_ignore_ascii_case("WS") {
                return Err(RuntimeError::Other("guest requires an HTTP route".into()));
            }
            let instance = mount.clone();
            host.routes_register(
                &route.method,
                &route.path,
                route_handler(move |req| {
                    let instance = instance.clone();
                    async move {
                        let request = abi::PluginHttpRequest::from(&req);
                        match instance
                            .invoke::<_, abi::PluginHttpResponse>(req.principal, 2, &request)
                            .await
                        {
                            Ok(response) => response.into(),
                            Err(_) => PluginHttpResponse::error(503, "wasm guest unavailable"),
                        }
                    }
                }),
            )?;
        }
        bind_guest(host, mount)
    }
}

#[async_trait]
impl agistack_runtime::scoped_api::service::GuestServiceGate for Mount {
    async fn select(&self, principal: PrincipalContext, op: &str) -> RuntimeResult<String> {
        self.invoke(principal, 5, &op)
            .await
            .map_err(|_| RuntimeError::Other("guest operation unavailable".into()))
    }
}

#[async_trait]
impl GuestCallbacks for Mount {
    async fn tool(
        &self,
        name: &str,
        args: Value,
        principal: PrincipalContext,
    ) -> RuntimeResult<Value> {
        let input = json!({"tool": name, "args": args, "ctx": abi::CallContext::from(&principal)});
        self.invoke(principal, 1, &input)
            .await
            .map_err(|_| RuntimeError::Other("wasm guest tool failed".into()))
    }

    async fn event(
        &self,
        _: GuestEventKind,
        env: agistack_runtime::EventEnvelope,
    ) -> RuntimeResult<Value> {
        let principal = agistack_runtime::scoped_api::guest::guest_principal(&self.host, &env);
        self.invoke(principal, 3, &abi::EventEnvelope::from(env))
            .await
            .map_err(|_| RuntimeError::Other("wasm guest event failed".into()))
    }
}
