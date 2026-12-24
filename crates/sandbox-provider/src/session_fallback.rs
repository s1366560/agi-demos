//! Lifecycle mode, lease DTOs, fallback circuit-breaker configuration, degradation hooks,
//! and RAII ephemeral sandbox cleanup guard for [`crate::SessionSandboxManager`].

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::provider::{CloudSandboxProvider, SandboxInstance, SandboxProviderError, SandboxState};

/// Default cooldown before attempting a half-open recovery probe of the primary provider.
pub const DEFAULT_FALLBACK_COOLDOWN_MS: u64 = 30_000;

/// Lifecycle strategy for cloud sandboxes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxLifecycleMode {
    #[default]
    PerSession,
    Ephemeral,
}

impl SandboxLifecycleMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ephemeral" | "per_command" => Self::Ephemeral,
            _ => Self::PerSession,
        }
    }
}

/// Active lease binding one `(tenant_id, session_id)` to a provisioned cloud sandbox.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSandboxLease {
    pub tenant_id: String,
    pub session_id: String,
    pub provider_id: String,
    pub sandbox_id: String,
    pub template_id: String,
    pub state: SandboxState,
    pub workdir: String,
    pub created_at_ms: u64,
    pub last_used_at_ms: u64,
}

impl From<&SandboxInstance> for SessionSandboxLease {
    fn from(inst: &SandboxInstance) -> Self {
        Self {
            tenant_id: inst.tenant_id.clone(),
            session_id: inst.session_id.clone(),
            provider_id: inst.provider_id.clone(),
            sandbox_id: inst.sandbox_id.clone(),
            template_id: inst.template_id.clone(),
            state: inst.state,
            workdir: inst.workdir.clone(),
            created_at_ms: inst.created_at_ms,
            last_used_at_ms: inst.last_used_at_ms,
        }
    }
}

/// Configuration for [`crate::SessionSandboxManager`].
#[derive(Debug, Clone)]
pub struct SessionSandboxConfig {
    pub lifecycle: SandboxLifecycleMode,
    pub idle_timeout_secs: u64,
    pub default_template_id: Option<String>,
    pub allow_internet_access: bool,
    pub fallback_provider: Option<String>,
    pub fallback_enabled: bool,
    pub fallback_cooldown_ms: u64,
}

impl Default for SessionSandboxConfig {
    fn default() -> Self {
        Self {
            lifecycle: SandboxLifecycleMode::PerSession,
            idle_timeout_secs: 600,
            default_template_id: None,
            allow_internet_access: false,
            fallback_provider: Some("docker".into()),
            fallback_enabled: true,
            fallback_cooldown_ms: DEFAULT_FALLBACK_COOLDOWN_MS,
        }
    }
}

impl SessionSandboxConfig {
    /// Preset for Cloud multi-replica durable workspaces backed by CubeSandbox:
    /// automatic fallback to ephemeral Docker/DinD is strictly disabled.
    pub fn cloud_durable_cubesandbox() -> Self {
        Self {
            fallback_provider: None,
            fallback_enabled: false,
            ..Default::default()
        }
    }
}

/// Observable fallback circuit status exposed via `agistack.cloud-sandbox` `GET /status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxFallbackStatus {
    pub configured_provider: String,
    pub effective_provider: String,
    pub fallback_provider: Option<String>,
    pub fallback_enabled: bool,
    pub degraded: bool,
    pub fallback_reason: Option<String>,
}

/// Event payload delivered to degradation hooks whenever primary -> fallback occurs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DegradationEvent {
    pub primary_provider: String,
    pub fallback_provider: String,
    pub reason: String,
}

pub type DegradationCallback = Arc<dyn Fn(DegradationEvent) + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub(crate) struct FallbackCircuitState {
    pub degraded: bool,
    pub degraded_since_ms: Option<u64>,
    pub effective_provider_id: Option<String>,
    pub last_primary_error: Option<String>,
}

/// RAII guard guaranteeing ephemeral sandboxes are destroyed even if a future is
/// cancelled or panics mid-execution.
pub(crate) struct EphemeralSandboxGuard {
    provider: Arc<dyn CloudSandboxProvider>,
    sandbox_id: String,
    disarmed: bool,
}

impl EphemeralSandboxGuard {
    pub(crate) fn new(provider: Arc<dyn CloudSandboxProvider>, sandbox_id: String) -> Self {
        Self {
            provider,
            sandbox_id,
            disarmed: false,
        }
    }

    pub(crate) async fn destroy_now(mut self) {
        let _ = self.provider.destroy_sandbox(&self.sandbox_id).await;
        self.disarmed = true;
    }
}

impl Drop for EphemeralSandboxGuard {
    fn drop(&mut self) {
        if self.disarmed {
            return;
        }
        let provider = Arc::clone(&self.provider);
        let sandbox_id = self.sandbox_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = provider.destroy_sandbox(&sandbox_id).await;
            });
        }
    }
}

pub(crate) fn is_degradable_error(err: &SandboxProviderError) -> bool {
    matches!(
        err,
        SandboxProviderError::Unavailable(_, _) | SandboxProviderError::Transport(_)
    )
}

pub(crate) fn is_forbidden_fallback_id(id: &str) -> bool {
    let lower = id.trim().to_ascii_lowercase();
    lower.is_empty() || lower == "os_local" || lower == "local"
}

pub(crate) fn combine_dual_failure_error(
    primary_id: &str,
    primary_err: &SandboxProviderError,
    fallback_id: &str,
    fb_err: &SandboxProviderError,
) -> SandboxProviderError {
    SandboxProviderError::Unavailable(
        primary_id.to_string(),
        format!(
            "primary '{primary_id}' failed ({primary_err}); fallback '{fallback_id}' also failed ({fb_err})"
        ),
    )
}
