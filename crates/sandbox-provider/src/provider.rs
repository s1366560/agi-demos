//! Provider-agnostic cloud sandbox SPI (`CloudSandboxProvider`) and registry.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult, SandboxFsRequest, SandboxFsResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::provider_workspace::{
    RemotePersistenceStatus, VmSnapshotCreateSpec, VmSnapshotInfo, VolumeAttachSpec,
    VolumeContentUrl, VolumeContentUrlSpec, VolumeCreateSpec, VolumeInfo, VolumeMountSpec,
};

/// Error type returned by [`CloudSandboxProvider`] implementations.
#[derive(Debug, Error)]
pub enum SandboxProviderError {
    #[error("sandbox provider configuration invalid: {0}")]
    InvalidConfig(String),
    #[error("sandbox '{0}' not found")]
    NotFound(String),
    #[error("sandbox provider '{0}' is unavailable: {1}")]
    Unavailable(String, String),
    #[error("sandbox operation unsupported by provider '{0}': {1}")]
    Unsupported(String, String),
    #[error("sandbox request failed: {0}")]
    Transport(String),
    #[error("sandbox execution error: {0}")]
    Execution(String),
    #[error("volume '{0}' is currently mounted by one or more sandboxes")]
    VolumeInUse(String),
    #[error("volume '{0}' not found")]
    VolumeNotFound(String),
    #[error("sandbox provider conflict: {0}")]
    Conflict(String),
    #[error("durable workspace requirement violated: {0}")]
    DurabilityViolation(String),
}

pub type SandboxProviderResult<T> = Result<T, SandboxProviderError>;

/// Lifecycle state of an isolated cloud sandbox instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxState {
    Starting,
    Running,
    Paused,
    Stopped,
    Failed,
    Unknown,
}

/// Capabilities advertised by a cloud sandbox infrastructure provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxProviderCapabilities {
    pub hardware_isolated: bool,
    pub supports_pause_resume: bool,
    pub supports_snapshots: bool,
    pub supports_remote_fs: bool,
    pub supports_egress_policy: bool,
    pub supports_persistent_session: bool,
    #[serde(default)]
    pub supports_volumes: bool,
    #[serde(default)]
    pub supports_volume_v2_private_data: bool,
    #[serde(default)]
    pub supports_volume_hot_attach: bool,
    #[serde(default)]
    pub supports_volume_content_read: bool,
    #[serde(default)]
    pub supports_durable_workspace: bool,
}

/// Health probe outcome for a sandbox infrastructure provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderHealth {
    pub provider_id: String,
    pub healthy: bool,
    pub latency_ms: u64,
    pub message: String,
}

/// Specification used to provision a new isolated cloud sandbox.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SandboxCreateSpec {
    pub tenant_id: String,
    pub session_id: String,
    #[serde(default)]
    pub template_id: Option<String>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub allow_internet_access: bool,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub env_vars: BTreeMap<String, String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(default)]
    pub volume_mounts: Vec<VolumeMountSpec>,
    #[serde(default)]
    pub require_durable_volume: bool,
}

/// Descriptor for a provisioned cloud sandbox instance.
///
/// Custom `Debug` implementation redacts `access_token` to avoid leaking `envd` secrets to logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct SandboxInstance {
    pub sandbox_id: String,
    pub provider_id: String,
    pub tenant_id: String,
    pub session_id: String,
    pub template_id: String,
    pub state: SandboxState,
    pub workdir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    pub created_at_ms: u64,
    pub last_used_at_ms: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volume_mounts: Vec<VolumeMountSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_snapshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_remote_status: Option<RemotePersistenceStatus>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, String>,
}

impl fmt::Debug for SandboxInstance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SandboxInstance")
            .field("sandbox_id", &self.sandbox_id)
            .field("provider_id", &self.provider_id)
            .field("tenant_id", &self.tenant_id)
            .field("session_id", &self.session_id)
            .field("template_id", &self.template_id)
            .field("state", &self.state)
            .field("workdir", &self.workdir)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("endpoint", &self.endpoint)
            .field("created_at_ms", &self.created_at_ms)
            .field("last_used_at_ms", &self.last_used_at_ms)
            .field("volume_mounts", &self.volume_mounts)
            .field("backend", &self.backend)
            .field("pause_snapshot_id", &self.pause_snapshot_id)
            .field("pause_remote_status", &self.pause_remote_status)
            .field("metadata", &self.metadata)
            .finish()
    }
}

/// Pluggable SPI for independent cloud sandbox infrastructures (CubeSandbox/E2B, Docker, K8s, etc.).
#[async_trait]
pub trait CloudSandboxProvider: Send + Sync {
    fn provider_id(&self) -> &str;
    fn display_name(&self) -> &str;
    fn capabilities(&self) -> SandboxProviderCapabilities;

    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth>;

    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance>;

    async fn get_sandbox(&self, sandbox_id: &str)
        -> SandboxProviderResult<Option<SandboxInstance>>;

    async fn pause_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            format!("pause_sandbox('{sandbox_id}') is not supported"),
        ))
    }

    async fn resume_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<SandboxInstance> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            format!("resume_sandbox('{sandbox_id}') is not supported"),
        ))
    }

    async fn destroy_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()>;

    async fn list_sandboxes(
        &self,
        tenant_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<SandboxInstance>>;

    /// List all remote sandboxes directly from the provider control plane, including
    /// `running`, `paused`, and `unknown` (still-creating / exited) instances.
    async fn list_remote_sandboxes(&self) -> SandboxProviderResult<Vec<SandboxInstance>> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "list_remote_sandboxes is not supported".into(),
        ))
    }

    /// Rehydrate an externally-provisioned sandbox (with decrypted `envd` token) into the local
    /// provider cache for cross-Pod warm handoff.
    fn register_external_instance(&self, _instance: SandboxInstance) -> SandboxProviderResult<()> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "register_external_instance is not supported".into(),
        ))
    }

    async fn create_volume(&self, _spec: VolumeCreateSpec) -> SandboxProviderResult<VolumeInfo> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "create_volume is not supported".into(),
        ))
    }

    async fn get_volume(&self, _volume_id: &str) -> SandboxProviderResult<Option<VolumeInfo>> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "get_volume is not supported".into(),
        ))
    }

    async fn list_volumes(&self) -> SandboxProviderResult<Vec<VolumeInfo>> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "list_volumes is not supported".into(),
        ))
    }

    async fn delete_volume(&self, _volume_id: &str) -> SandboxProviderResult<()> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "delete_volume is not supported".into(),
        ))
    }

    async fn attach_volume(
        &self,
        _sandbox_id: &str,
        _spec: VolumeAttachSpec,
    ) -> SandboxProviderResult<()> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "attach_volume is not supported".into(),
        ))
    }

    async fn get_volume_content_url(
        &self,
        _volume_id: &str,
        _spec: VolumeContentUrlSpec,
    ) -> SandboxProviderResult<VolumeContentUrl> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "get_volume_content_url is not supported".into(),
        ))
    }

    async fn create_vm_snapshot(
        &self,
        _sandbox_id: &str,
        _spec: VmSnapshotCreateSpec,
    ) -> SandboxProviderResult<VmSnapshotInfo> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "create_vm_snapshot is not supported".into(),
        ))
    }

    async fn get_vm_snapshot(
        &self,
        _snapshot_id_or_name: &str,
    ) -> SandboxProviderResult<Option<VmSnapshotInfo>> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "get_vm_snapshot is not supported".into(),
        ))
    }

    async fn list_vm_snapshots(
        &self,
        _sandbox_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<VmSnapshotInfo>> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "list_vm_snapshots is not supported".into(),
        ))
    }

    async fn delete_vm_snapshot(&self, _snapshot_id: &str) -> SandboxProviderResult<()> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "delete_vm_snapshot is not supported".into(),
        ))
    }

    async fn rollback_vm_snapshot(
        &self,
        _sandbox_id: &str,
        _snapshot_id: &str,
    ) -> SandboxProviderResult<()> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "rollback_vm_snapshot is not supported".into(),
        ))
    }

    async fn wait_vm_snapshot_remote_ready(
        &self,
        _snapshot_id_or_name: &str,
        _timeout: Duration,
        _poll_interval: Duration,
    ) -> SandboxProviderResult<VmSnapshotInfo> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "wait_vm_snapshot_remote_ready is not supported".into(),
        ))
    }

    async fn wait_pause_remote_ready(
        &self,
        _sandbox_id: &str,
        _timeout: Duration,
        _poll_interval: Duration,
    ) -> SandboxProviderResult<SandboxInstance> {
        Err(SandboxProviderError::Unsupported(
            self.provider_id().to_string(),
            "wait_pause_remote_ready is not supported".into(),
        ))
    }

    async fn exec(
        &self,
        sandbox_id: &str,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult>;

    async fn fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult>;
}

/// Registry of available [`CloudSandboxProvider`] drivers for runtime switching.
#[derive(Clone, Default)]
pub struct SandboxProviderRegistry {
    providers: Arc<RwLock<BTreeMap<String, Arc<dyn CloudSandboxProvider>>>>,
}

impl SandboxProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, provider: Arc<dyn CloudSandboxProvider>) {
        if let Ok(mut guard) = self.providers.write() {
            guard.insert(provider.provider_id().to_string(), provider);
        }
    }

    pub fn replace_all(&self, providers: Vec<Arc<dyn CloudSandboxProvider>>) {
        if let Ok(mut guard) = self.providers.write() {
            guard.clear();
            for provider in providers {
                guard.insert(provider.provider_id().to_string(), provider);
            }
        }
    }

    pub fn get(&self, provider_id: &str) -> Option<Arc<dyn CloudSandboxProvider>> {
        self.providers
            .read()
            .ok()
            .and_then(|guard| guard.get(provider_id).cloned())
    }

    pub fn list(&self) -> Vec<Arc<dyn CloudSandboxProvider>> {
        self.providers
            .read()
            .map(|guard| guard.values().cloned().collect())
            .unwrap_or_default()
    }

    pub fn ids(&self) -> Vec<String> {
        self.providers
            .read()
            .map(|guard| guard.keys().cloned().collect())
            .unwrap_or_default()
    }
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
