//! Compiled wasm32 guest adapter. The host supplies a trusted manifest and
//! caller. Guest bytes can neither select a grant set nor invent a caller.
mod instance;
mod portable;
mod session;
#[cfg(test)]
pub(crate) mod tests;
mod worker;
pub(crate) use portable::Program as PortableProgram;
pub(crate) use worker::{configure_process_allocator, ProcessModule};

use std::{sync::Arc, time::Duration};

use agistack_plugin_abi as abi;
use agistack_plugin_host_protocol::{MAX_IN_FLIGHT as MAX_CONCURRENT_GUEST_CALLS, MAX_WASM_BYTES};
use agistack_runtime::scoped_api::guest::{bind_guest, GuestCallbacks, GuestEventKind};
use agistack_runtime::{
    route_handler, EffectState, PluginHttpResponse, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use wasmtime::{Error, ExternType, Module, Result};

use crate::ptc::shared_engine;
use instance::Guest;

// Propagate a fixed protocol error without exposing arbitrary guest messages.
#[derive(Debug)]
struct GuestConflict;
impl std::fmt::Display for GuestConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("guest operation conflict")
    }
}
impl std::error::Error for GuestConflict {}

const MIB: usize = 1024 * 1024;
const MAX_MEMORY: usize = 256 * MIB;
const MAX_TABLE_ELEMENTS: usize = 65_536;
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

const MAX_POOLED_GUESTS: usize = 8;

/// Compile once off the request path. Mount through HostKernel::mount_plugin
/// on a Tokio runtime with a timer. Each mount owns a bounded concurrent pool of warm instances.
#[derive(Clone)]
pub struct WasmModuleHost {
    artifact: Option<String>,
    module_digest: String,
    previous: Option<Arc<Self>>,
    module: Module,
    manifest: PluginManifestV2,
    limits: WasmModuleLimits,
}

impl WasmModuleHost {
    pub fn compile(bytes: &[u8], expected: PluginManifestV2) -> Result<Self> {
        let limits = Self::requested_limits(&expected);
        Self::compile_with_limits(bytes, expected, limits)
    }

    pub(crate) fn compile_process(
        bytes: &[u8],
        expected: PluginManifestV2,
        engine: &wasmtime::Engine,
    ) -> Result<Self> {
        if !expected.runtime.is_process() {
            return Err(Error::msg("process module required"));
        }
        let limits = Self::requested_limits(&expected);
        Self::compile_on(bytes, expected, limits, engine)
    }

    fn requested_limits(expected: &PluginManifestV2) -> WasmModuleLimits {
        // Default per-call budgets are 16 MiB / 100M fuel / 5s, while manifests may
        // explicitly request up to the host ceiling (256 MiB / 500M fuel / 30s).
        let spec = &expected.runtime.limits;
        let defaults = WasmModuleLimits::default();
        WasmModuleLimits {
            max_memory_bytes: spec.max_memory_bytes.unwrap_or(defaults.max_memory_bytes),
            max_fuel: spec.max_fuel.unwrap_or(defaults.max_fuel),
            max_wall_ms: spec.max_wall_ms.unwrap_or(defaults.max_wall_ms),
        }
    }

    pub fn compile_with_limits(
        bytes: &[u8],
        expected: PluginManifestV2,
        limits: WasmModuleLimits,
    ) -> Result<Self> {
        Self::compile_on(
            bytes,
            expected,
            limits,
            shared_engine().map_err(Error::msg)?,
        )
    }

    fn checked_limits(
        bytes: &[u8],
        expected: &PluginManifestV2,
        mut limits: WasmModuleLimits,
    ) -> Result<WasmModuleLimits> {
        expected.validate().map_err(Error::msg)?;
        if expected.runtime.kind != abi::PluginRuntimeKind::WasmModule {
            return Err(Error::msg("guest requires wasm_module manifest"));
        }
        let spec = &expected.runtime.limits;
        if let Some(fuel) = spec.max_fuel {
            limits.max_fuel = limits.max_fuel.min(fuel);
        }
        if expected.runtime.is_process() {
            limits.max_fuel = limits.max_fuel.min(500_000_000);
        }
        if let Some(ms) = spec.max_wall_ms {
            limits.max_wall_ms = limits.max_wall_ms.min(ms);
        }
        if let Some(bytes) = spec.max_memory_bytes {
            limits.max_memory_bytes = limits.max_memory_bytes.min(bytes);
        }
        if !(MIB..=MAX_MEMORY).contains(&limits.max_memory_bytes)
            || !(1..=30_000).contains(&limits.max_wall_ms)
            || limits.max_fuel == 0
            || bytes.len() > MAX_WASM_BYTES
        {
            return Err(Error::msg("invalid wasm module budget or size"));
        }
        Ok(limits)
    }

    fn compile_on(
        bytes: &[u8],
        expected: PluginManifestV2,
        limits: WasmModuleLimits,
        engine: &wasmtime::Engine,
    ) -> Result<Self> {
        let limits = Self::checked_limits(bytes, &expected, limits)?;
        let module = Module::from_binary(engine, bytes)?;
        let service =
            agistack_runtime::scoped_api::service::service_name(&expected).map_err(Error::msg)?;
        if let Some(name) = service {
            if expected.runtime.parallel
                && !matches!(
                    module.get_export(&format!("__agistack_stream_v1_{name}")),
                    Some(ExternType::Func(_))
                )
            {
                return Err(Error::msg("stream policy export missing"));
            }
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
            artifact: None,
            module_digest: format!("{:x}", Sha256::digest(bytes)),
            previous: None,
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
    pool: Mutex<Vec<Guest>>,
    invoke_slots: tokio::sync::Semaphore,
    session_slots: tokio::sync::Semaphore,
}

impl Mount {
    async fn invoke<T: Serialize + Sync, R: DeserializeOwned>(
        &self,
        principal: PrincipalContext,
        kind: u32,
        request: &T,
    ) -> Result<R> {
        self.invoke_with_slot(principal, kind, request, false).await
    }

    async fn invoke_with_slot<T: Serialize + Sync, R: DeserializeOwned>(
        &self,
        principal: PrincipalContext,
        kind: u32,
        request: &T,
        allow_isolation: bool,
    ) -> Result<R> {
        tokio::time::timeout(self.code.limits.wall(), async {
            let permit = if allow_isolation {
                self.invoke_slots.try_acquire().ok()
            } else {
                Some(
                    self.invoke_slots
                        .acquire()
                        .await
                        .map_err(|_| Error::msg("guest concurrency pool closed"))?,
                )
            };
            if self.host.effects().state() != EffectState::Active {
                return Err(Error::msg("guest is no longer active"));
            }
            let settings = self.code.guest_config(&self.host);
            // A waiting tool may occupy the invoke pool while its child discovers
            // and invokes tools on the same mount. Never queue the child behind it.
            let Some(_permit) = permit else {
                let _session_permit = self
                    .session_slots
                    .try_acquire()
                    .map_err(|_| Error::msg("session guest busy"))?;
                let mut guest = self.code.start(settings).await?;
                let result = guest.invoke(&self.host, principal, kind, request).await;
                guest.dispose().await;
                return result;
            };
            // Never reuse another principal's linear memory, and never hold the pool
            // mutex across `guest.invoke(...).await` so concurrent requests run in parallel.
            let mut evicted = Vec::new();
            let reused = {
                let mut pool = self.pool.lock().await;
                let idx = pool
                    .iter()
                    .position(|g| g.reusable(&self.host, &principal, &settings));
                let picked = idx.map(|i| pool.swap_remove(i));
                if picked.is_none() && pool.len() >= MAX_POOLED_GUESTS {
                    if let Some(oldest) = pool.pop() {
                        evicted.push(oldest);
                    }
                }
                picked
            };
            for old in evicted {
                old.dispose().await;
            }
            let mut guest = match reused {
                Some(guest) => guest,
                None => self.code.start(settings).await?,
            };
            let value = guest.invoke(&self.host, principal, kind, request).await?;
            let overflow = if self.host.effects().state() == EffectState::Active {
                let mut pool = self.pool.lock().await;
                if pool.len() < MAX_POOLED_GUESTS {
                    pool.push(guest);
                    None
                } else {
                    Some(guest)
                }
            } else {
                Some(guest)
            };
            if let Some(extra) = overflow {
                extra.dispose().await;
            }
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
        if let Some(old) = &self.previous {
            old.start(old.guest_config(host))
                .await
                .map_err(|_| RuntimeError::Other("previous guest unavailable".into()))?
                .dispose()
                .await;
        }
        // Always preflight the ABI, embedded manifest and activation without host
        // calls. Tool-only mounts keep no guest until an authorized invocation.
        let pool = if self.manifest.runtime.is_on_tool() {
            guest.dispose().await;
            Vec::new()
        } else {
            vec![guest]
        };
        let mount = Arc::new(Mount {
            code: self.clone(),
            host: host.clone(),
            pool: Mutex::new(pool),
            invoke_slots: tokio::sync::Semaphore::new(MAX_CONCURRENT_GUEST_CALLS),
            session_slots: tokio::sync::Semaphore::new(MAX_CONCURRENT_GUEST_CALLS),
        });
        let retired = mount.clone();
        host.on_dispose_async(move || async move {
            let drained: Vec<Guest> = {
                let mut pool = retired.pool.lock().await;
                std::mem::take(&mut *pool)
            };
            for guest in drained {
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
                        if instance.code.artifact.is_some() {
                            return instance.session_route(req.principal, &request).await;
                        }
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
    fn artifact(&self) -> Option<&str> {
        Some(
            self.code
                .artifact
                .as_deref()
                .unwrap_or(&self.code.module_digest),
        )
    }

    async fn pinned_policy(
        &self,
        principal: PrincipalContext,
        artifact: &str,
        op: &str,
        input: Value,
    ) -> RuntimeResult<Value> {
        if self.artifact() == Some(artifact) {
            return self.policy(principal, op, input).await;
        }
        let code = self
            .code
            .previous
            .as_ref()
            .filter(|code| code.artifact.as_deref() == Some(artifact))
            .ok_or_else(|| RuntimeError::Other("bound policy unavailable".into()))?;
        let _permit = self
            .session_slots
            .try_acquire()
            .map_err(|_| RuntimeError::Other("policy busy".into()))?;
        let event = agistack_runtime::EventEnvelope::new(op, "host", &principal, input);
        let request = abi::EventEnvelope::from(event);
        let invoke = async {
            let mut guest = code.start(code.guest_config(&self.host)).await?;
            let output: Value = guest.invoke(&self.host, principal, 3, &request).await?;
            guest.dispose().await;
            Result::<Value>::Ok(output)
        };
        tokio::time::timeout(code.limits.wall(), invoke)
            .await
            .map_err(|_| RuntimeError::Other("bound policy timed out".into()))?
            .map_err(|_| RuntimeError::Other("bound policy failed".into()))
    }
    async fn policy(
        &self,
        principal: PrincipalContext,
        op: &str,
        input: Value,
    ) -> RuntimeResult<Value> {
        let event = agistack_runtime::EventEnvelope::new(op, "host", &principal, input);
        self.invoke(principal, 3, &abi::EventEnvelope::from(event))
            .await
            .map_err(|_| RuntimeError::Other("stream policy invocation failed".into()))
    }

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
        let mut principal = agistack_runtime::scoped_api::guest::guest_principal(&self.host, &env);
        if self.code.artifact.is_some() {
            let session_tool = !env.caller_superadmin && env.caller_auth_method == "session_tool";
            let sid = env.payload["session_id"].as_str().or_else(|| {
                if session_tool {
                    env.user_id.strip_prefix("session:")
                } else {
                    None
                }
            });
            if let Some(sid) = sid.map(str::to_owned) {
                if session_tool {
                    if env.user_id != format!("session:{sid}") {
                        return Err(RuntimeError::Other("session tool mismatch".into()));
                    }
                    principal.auth_method = "session_tool".into();
                }
                return self
                    .session_call(principal, &sid, 3, &abi::EventEnvelope::from(env))
                    .await;
            }
        }
        let allow_isolation = self.code.manifest.runtime.parallel
            && self.code.artifact.is_none()
            && !env.caller_superadmin
            && env.caller_auth_method == "session_tool"
            && (env.topic == "tools.catalog" || env.topic.starts_with("tools.invoke."))
            && env.payload["session_id"].as_str().is_some_and(|sid| {
                !sid.is_empty() && env.user_id.strip_prefix("session:") == Some(sid)
            })
            && self
                .code
                .manifest
                .events
                .intercepts
                .iter()
                .any(|i| i.topic == "tools.catalog");
        self.invoke_with_slot(
            principal,
            3,
            &abi::EventEnvelope::from(env),
            allow_isolation,
        )
        .await
        .map_err(|e| {
            RuntimeError::Other(
                if e.downcast_ref::<GuestConflict>().is_some() {
                    "conflict: operation identifier reused with different arguments"
                } else {
                    "wasm guest event failed"
                }
                .into(),
            )
        })
    }
}
