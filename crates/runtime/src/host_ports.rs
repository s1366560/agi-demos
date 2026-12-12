//! Host-owned scoped service ports and zero-copy model binding (`wasm32-clean`).

use std::any::Any;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::security::PrincipalContext;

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
}

/// Host-provided tenant-and-plugin-isolated KV storage port.
#[async_trait]
pub trait ScopedStoragePort: Send + Sync {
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

/// Availability snapshot for host-owned confinement backends.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxAvailability {
    pub os_confinement_available: bool,
    pub docker_available: bool,
}

/// Host-owned execution confinement port (OS bwrap/Landlock/Seatbelt or Docker).
#[async_trait]
pub trait ScopedSandboxPort: Send + Sync {
    async fn exec(
        &self,
        principal: &PrincipalContext,
        plugin_id: &str,
        request: SandboxExecRequest,
    ) -> RuntimeResult<SandboxExecResult>;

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
}
