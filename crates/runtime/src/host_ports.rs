//! Host-owned scoped service ports and zero-copy model binding (`wasm32-clean`).

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::security::PrincipalContext;

pub mod desktop;
pub use desktop::{
    DesktopAudioFrame, DesktopAudioOpenRequest, DesktopAudioRequest, DesktopAudioResponse,
    DesktopAudioStream, DesktopBrowserRequest, DesktopBrowserResponse, DesktopConsentProposal,
    DesktopConsentVerdict, DesktopHotkeyBinding, DesktopInputRequest, DesktopInputResponse,
    DesktopInspectRequest, DesktopInspectResponse, DesktopLeaseScope, DesktopMouseButton,
    DesktopSurfaceRequest, DesktopSurfaceResponse, HostRealtimeModelBinding,
    HostRealtimeModelMetadata, ScopedDesktopPort,
};

/// Host-provided tenant-and-plugin-isolated encrypted secret store port.
#[async_trait]
pub trait ScopedSecretPort: Send + Sync {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>>;
    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()>;
    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool>;

    /// Purge all persisted secrets across all tenants owned by `plugin_id` (called on uninstall).
    async fn purge_plugin(&self, _plugin_id: &str) -> RuntimeResult<u64> {
        Ok(0)
    }
}

/// Host-provided tenant-and-plugin-isolated KV storage port.
#[async_trait]
pub trait ScopedStoragePort: Send + Sync {
    /// Under the same write lock, assign the next sequence or return the
    /// first value committed for this identity. A caller compares the payload.
    async fn append_once(
        &self,
        _tenant: &str,
        _plugin: &str,
        _prefix: &str,
        _item: &str,
        _value: Value,
        _check: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> RuntimeResult<Value> {
        Err(RuntimeError::Other("atomic append unavailable".into()))
    }
    async fn get_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>>;
    async fn set_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: Value,
    ) -> RuntimeResult<()>;
    async fn delete_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool>;
    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>>;

    /// Purge all persisted KV entries across all tenants owned by `plugin_id` (called on uninstall).
    async fn purge_plugin(&self, _plugin_id: &str) -> RuntimeResult<u64> {
        Ok(0)
    }
}

/// Structured command execution request passed across [`ScopedSandboxPort`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxExecRequest {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default)]
    pub workspace_root: Option<String>,
    #[serde(default)]
    pub sandbox_mode: Option<String>,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub docker_image: Option<String>,
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
    #[serde(default)]
    pub writable_paths: Vec<String>,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub template: Option<String>,
}

/// Filesystem operation kind executed inside an isolated remote sandbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxFsOp {
    Stat,
    ReadFile,
    WriteFile,
    Delete,
    ListDir,
    Mkdir,
    Exists,
}

/// Structured filesystem request executed inside a session-scoped cloud sandbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxFsRequest {
    pub op: SandboxFsOp,
    pub path: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub recursive: bool,
}

/// Directory entry returned by [`SandboxFsOp::ListDir`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxFsEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub modified_ms: u64,
}

/// Structured filesystem response returned by [`ScopedSandboxPort::fs_op`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxFsResult {
    pub ok: bool,
    #[serde(default)]
    pub exists: bool,
    #[serde(default)]
    pub is_dir: bool,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub modified_ms: u64,
    #[serde(default)]
    pub content_base64: Option<String>,
    #[serde(default)]
    pub entries: Vec<SandboxFsEntry>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Structured execution result returned by [`ScopedSandboxPort`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxExecResult {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
    #[serde(default)]
    pub stdout_truncated: bool,
    #[serde(default)]
    pub stderr_truncated: bool,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub duration_ms: u64,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub denial: Option<Value>,
}

/// Availability snapshot for host-owned confinement backends and pluggable cloud sandboxes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxAvailability {
    pub os_confinement_available: bool,
    pub docker_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_provider: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<String>,
}

/// Serializable metadata describing the currently bound active cloud sandbox provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSandboxProviderMetadata {
    pub owner_plugin: String,
    pub provider_id: String,
    pub display_name: String,
    #[serde(default)]
    pub remote_fs_enabled: bool,
}

/// Zero-copy capability-gated active cloud sandbox provider binding stored inside [`crate::HostKernel`].
///
/// Mirrors [`HostModelBinding`]: concrete runtime types stay erased behind
/// `Arc<dyn Any + Send + Sync>` so `agistack-runtime` stays 100% `wasm32-unknown-unknown` clean.
#[derive(Clone)]
pub struct HostSandboxProviderBinding {
    pub metadata: HostSandboxProviderMetadata,
    handle: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for HostSandboxProviderBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSandboxProviderBinding")
            .field("metadata", &self.metadata)
            .finish()
    }
}

impl HostSandboxProviderBinding {
    pub fn new<T: Send + Sync + 'static>(
        owner_plugin: impl Into<String>,
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        remote_fs_enabled: bool,
        handle: Arc<T>,
    ) -> Self {
        Self {
            metadata: HostSandboxProviderMetadata {
                owner_plugin: owner_plugin.into(),
                provider_id: provider_id.into(),
                display_name: display_name.into(),
                remote_fs_enabled,
            },
            handle,
        }
    }

    pub fn downcast<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.handle).downcast::<T>().ok()
    }
}

/// Structured batched skill discovery request executed inside a remote sandbox.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxSkillDiscoveryRequest {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub sandbox_id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub include_home: bool,
    #[serde(default)]
    pub max_total_bytes: Option<usize>,
}

/// Structured batched skill discovery response returned by [`ScopedSandboxPort::discover_skills`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxSkillDiscoveryResult {
    pub complete: bool,
    #[serde(default)]
    pub candidates: Vec<Value>,
    #[serde(default)]
    pub total_bytes: usize,
    #[serde(default)]
    pub error: Option<String>,
}

/// Host-owned execution confinement port (OS bwrap/Landlock/Seatbelt, Docker, or pluggable cloud sandbox).
#[async_trait]
pub trait ScopedSandboxPort: Send + Sync {
    /// Readiness only. Never pull an image or start a container for discovery.
    async fn docker_image_available(&self, _image: &str) -> RuntimeResult<bool> {
        Ok(false)
    }

    /// Only endpoints provisioned for this plugin and this authenticated subject.
    async fn endpoints(
        &self,
        _host: &crate::ScopedHostApi,
        _principal: &PrincipalContext,
    ) -> RuntimeResult<Vec<crate::sandbox_duplex::SandboxEndpoint>> {
        Ok(Vec::new())
    }

    async fn open(
        &self,
        _host: &crate::ScopedHostApi,
        _principal: &PrincipalContext,
        _request: crate::sandbox_duplex::SandboxOpen,
    ) -> RuntimeResult<Box<dyn crate::sandbox_duplex::SandboxSession>> {
        Err(crate::RuntimeError::Other(
            "duplex execution unavailable".into(),
        ))
    }

    async fn exec(
        &self,
        principal: &PrincipalContext,
        plugin_id: &str,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult>;

    async fn fs_op(
        &self,
        _principal: &PrincipalContext,
        _plugin_id: &str,
        _request: SandboxFsRequest,
    ) -> RuntimeResult<SandboxFsResult> {
        Err(RuntimeError::Other("sandbox filesystem unavailable".into()))
    }

    async fn discover_skills(
        &self,
        _principal: &PrincipalContext,
        _plugin_id: &str,
        _request: SandboxSkillDiscoveryRequest,
    ) -> RuntimeResult<SandboxSkillDiscoveryResult> {
        Ok(SandboxSkillDiscoveryResult {
            complete: false,
            candidates: Vec::new(),
            total_bytes: 0,
            error: Some("remote skill discovery unavailable".into()),
        })
    }

    fn uses_remote_fs(&self, _session_id: Option<&str>) -> bool {
        false
    }

    async fn availability(&self) -> RuntimeResult<SandboxAvailability> {
        Ok(SandboxAvailability::default())
    }
}

/// Serializable metadata describing the currently bound active LLM handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostModelMetadata {
    pub owner_plugin: String,
    pub provider: String,
    pub model: String,
    pub llm_intelligence: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit: Option<usize>,
}

/// Zero-copy capability-gated active model binding stored inside [`crate::HostKernel`].
///
/// The concrete runtime port type (e.g. `BoundModelHandle(Arc<dyn SurfaceModelPort>)`)
/// stays erased as `Arc<dyn Any + Send + Sync>` so `agistack-runtime` remains strictly
/// independent of `agistack-core` and 100% `wasm32-unknown-unknown` clean.
#[derive(Clone)]
pub struct HostModelBinding {
    pub metadata: HostModelMetadata,
    handle: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for HostModelBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostModelBinding")
            .field("metadata", &self.metadata)
            .finish()
    }
}

impl HostModelBinding {
    pub fn new<T: Send + Sync + 'static>(
        owner_plugin: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
        llm_intelligence: bool,
        context_limit: Option<usize>,
        handle: Arc<T>,
    ) -> Self {
        Self {
            metadata: HostModelMetadata {
                owner_plugin: owner_plugin.into(),
                provider: provider.into(),
                model: model.into(),
                llm_intelligence,
                context_limit,
            },
            handle,
        }
    }

    pub fn downcast<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.handle).downcast::<T>().ok()
    }
}

type ScopedKvMap = BTreeMap<(String, String, String), Value>;

/// Pure in-memory default [`ScopedStoragePort`] (wasm32-clean).
#[derive(Clone, Default)]
pub struct InMemoryScopedStorage {
    data: Arc<RwLock<ScopedKvMap>>,
}

impl InMemoryScopedStorage {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ScopedStoragePort for InMemoryScopedStorage {
    async fn append_once(
        &self,
        tenant: &str,
        plugin: &str,
        prefix: &str,
        item: &str,
        value: Value,
        check: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> RuntimeResult<Value> {
        let mut data = self
            .data
            .write()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        if !check() {
            return Err(RuntimeError::Other("storage authority expired".into()));
        }
        let mut next = 0;
        for ((t, p, key), stored) in data.iter() {
            if t != tenant || p != plugin {
                continue;
            }
            let Some(suffix) = key.strip_prefix(prefix) else {
                continue;
            };
            let (index, id) = suffix
                .split_once(':')
                .filter(|(i, _)| i.len() == 16)
                .ok_or_else(|| RuntimeError::Other("invalid sequence".into()))?;
            if id == item {
                return Ok(stored.clone());
            }
            let seq = index
                .parse::<u64>()
                .ok()
                .filter(|n| *n < 9_999_999_999_999_999)
                .ok_or_else(|| RuntimeError::Other("invalid sequence".into()))?;
            next = next.max(seq + 1);
        }
        data.insert(
            (
                tenant.into(),
                plugin.into(),
                format!("{prefix}{next:016}:{item}"),
            ),
            value.clone(),
        );
        Ok(value)
    }
    async fn get_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<Value>> {
        let guard = self
            .data
            .read()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        Ok(guard
            .get(&(
                tenant_id.to_string(),
                plugin_id.to_string(),
                key.to_string(),
            ))
            .cloned())
    }

    async fn set_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: Value,
    ) -> RuntimeResult<()> {
        let mut guard = self
            .data
            .write()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        guard.insert(
            (
                tenant_id.to_string(),
                plugin_id.to_string(),
                key.to_string(),
            ),
            value,
        );
        Ok(())
    }

    async fn delete_value(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        let mut guard = self
            .data
            .write()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        Ok(guard
            .remove(&(
                tenant_id.to_string(),
                plugin_id.to_string(),
                key.to_string(),
            ))
            .is_some())
    }

    async fn list_keys(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        prefix: &str,
    ) -> RuntimeResult<Vec<String>> {
        let guard = self
            .data
            .read()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        Ok(guard
            .keys()
            .filter(|(t, p, k)| t == tenant_id && p == plugin_id && k.starts_with(prefix))
            .map(|(_, _, k)| k.clone())
            .collect())
    }

    async fn purge_plugin(&self, plugin_id: &str) -> RuntimeResult<u64> {
        let mut guard = self
            .data
            .write()
            .map_err(|_| RuntimeError::Other("kv store lock poisoned".into()))?;
        let before = guard.len();
        guard.retain(|(_, p, _), _| p != plugin_id);
        Ok(before.saturating_sub(guard.len()) as u64)
    }
}

const fn default_js_max_wall_ms() -> u64 {
    15_000
}

/// Resource quota enforced by a [`WasmJsExecutorPort`] implementation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsExecQuota {
    pub max_fuel: u64,
    pub max_tool_calls: usize,
    pub max_memory_bytes: usize,
    pub max_output_bytes: usize,
    #[serde(default = "default_js_max_wall_ms")]
    pub max_wall_ms: u64,
}

impl Default for JsExecQuota {
    fn default() -> Self {
        Self {
            max_fuel: 100_000_000,
            max_tool_calls: 32,
            max_memory_bytes: 16 * 1024 * 1024,
            max_output_bytes: 64 * 1024,
            max_wall_ms: default_js_max_wall_ms(),
        }
    }
}

/// Request envelope dispatched to a sandboxed JS/WASM executor (`wasm32-clean`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsExecRequest {
    pub program_id: String,
    pub source: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub quota: JsExecQuota,
}

/// Result returned by a host tool callback invoked from inside a sandboxed JS guest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsToolCallOutcome {
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
    pub output: Value,
    pub is_error: bool,
    pub result_preview: String,
}

/// Result returned after executing a sandboxed JS guest program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JsExecOutcome {
    pub output: Value,
    pub output_truncated: bool,
    pub tool_calls_used: usize,
    pub fuel_used: u64,
}

/// Host callback bridge allowing a sandboxed JS guest to invoke permitted tools.
#[async_trait]
pub trait JsToolInvoker: Send + Sync {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> RuntimeResult<JsToolCallOutcome>;
}

/// Per-mount counters for the resident JavaScript execution path.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct JsWarmStats {
    pub created: u64,
    pub reused: u64,
    pub discarded: u64,
    pub disposed: u64,
    pub peak_memory_bytes: usize,
    pub max_memory_bytes: usize,
}

/// The executor owns all engine state. Each invocation receives a fresh
/// request-bound bridge and the authenticated principal used for isolation.
#[async_trait]
pub trait PreparedJsPlugin: Send + Sync {
    async fn invoke(
        &self,
        kind: &'static str,
        request: &JsExecRequest,
        principal: &PrincipalContext,
        invoker: &dyn JsToolInvoker,
    ) -> RuntimeResult<JsExecOutcome>;

    async fn dispose(&self);
    fn stats(&self) -> JsWarmStats;
}

/// Host-injected sandboxed JS/WASM execution port decoupling `agistack-plugins`
/// and `agistack-api` from concrete Wasmtime / `agistack-core` PTC dependencies.
#[async_trait]
pub trait WasmJsExecutorPort: Send + Sync {
    /// Optional optimization. Executors returning None retain one-shot source execution.
    fn prepare_js_plugin(
        &self,
        _source: &str,
        _wrapped_source: &str,
        _quota: &JsExecQuota,
        _cache_dir: Option<&std::path::Path>,
    ) -> RuntimeResult<Option<Arc<dyn PreparedJsPlugin>>> {
        Ok(None)
    }

    /// Only invoked for bytes taken from a verified, trusted publisher.
    /// Executors without a compatible bytecode format use the signed source.
    fn prepare_signed_js_plugin(
        &self,
        source: &str,
        wrapped_source: &str,
        quota: &JsExecQuota,
        _verified: &[u8],
    ) -> RuntimeResult<Option<Arc<dyn PreparedJsPlugin>>> {
        self.prepare_js_plugin(source, wrapped_source, quota, None)
    }

    fn compile_session_module(
        &self,
        _selected: crate::SessionModule,
        _previous: Option<crate::SessionModule>,
    ) -> RuntimeResult<Arc<dyn crate::ZeroPrivilegePlugin>> {
        Err(RuntimeError::Other(
            "session Wasm modules are unavailable".into(),
        ))
    }

    /// Compiled guests are opt-in. A JS-only host cannot silently activate one.
    fn compile_wasm_module(
        &self,
        _bytes: &[u8],
        _expected: crate::PluginManifestV2,
    ) -> RuntimeResult<Arc<dyn crate::ZeroPrivilegePlugin>> {
        Err(RuntimeError::Other(
            "compiled wasm plugins are unavailable".into(),
        ))
    }

    async fn execute(
        &self,
        request: &JsExecRequest,
        invoker: &dyn JsToolInvoker,
    ) -> RuntimeResult<JsExecOutcome>;

    fn validate_js_syntax(&self, source: &str) -> RuntimeResult<()>;
}
