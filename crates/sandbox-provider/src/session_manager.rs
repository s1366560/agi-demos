//! Per-session isolated cloud sandbox lifecycle manager with hot-switchable providers.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use agistack_runtime::{SandboxExecRequest, SandboxExecResult, SandboxFsRequest, SandboxFsResult};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderRegistry,
    SandboxProviderResult, SandboxState,
};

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

/// Configuration for [`SessionSandboxManager`].
#[derive(Debug, Clone)]
pub struct SessionSandboxConfig {
    pub lifecycle: SandboxLifecycleMode,
    pub idle_timeout_secs: u64,
    pub default_template_id: Option<String>,
    pub allow_internet_access: bool,
}

impl Default for SessionSandboxConfig {
    fn default() -> Self {
        Self {
            lifecycle: SandboxLifecycleMode::PerSession,
            idle_timeout_secs: 600,
            default_template_id: None,
            allow_internet_access: false,
        }
    }
}

type SessionKey = (String, String);
type SessionLockMap = Mutex<HashMap<SessionKey, Arc<Mutex<()>>>>;

/// Manages per-session isolated cloud sandboxes and supports runtime switching across providers.
pub struct SessionSandboxManager {
    registry: SandboxProviderRegistry,
    active_provider: RwLock<Arc<dyn CloudSandboxProvider>>,
    config: RwLock<SessionSandboxConfig>,
    leases: RwLock<HashMap<SessionKey, SessionSandboxLease>>,
    session_locks: SessionLockMap,
}

impl SessionSandboxManager {
    pub fn new(
        registry: SandboxProviderRegistry,
        initial_provider: Arc<dyn CloudSandboxProvider>,
        config: SessionSandboxConfig,
    ) -> Self {
        registry.register(Arc::clone(&initial_provider));
        Self {
            registry,
            active_provider: RwLock::new(initial_provider),
            config: RwLock::new(config),
            leases: RwLock::new(HashMap::new()),
            session_locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn registry(&self) -> &SandboxProviderRegistry {
        &self.registry
    }

    pub fn active_provider(&self) -> Arc<dyn CloudSandboxProvider> {
        self.active_provider
            .read()
            .map(|g| Arc::clone(&g))
            .unwrap_or_else(|e| Arc::clone(&e.into_inner()))
    }

    pub fn active_provider_id(&self) -> String {
        self.active_provider().provider_id().to_string()
    }

    pub fn active_capabilities(&self) -> SandboxProviderCapabilities {
        self.active_provider().capabilities()
    }

    pub fn config(&self) -> SessionSandboxConfig {
        self.config
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone())
    }

    /// Hot-switch the active sandbox infrastructure provider at runtime.
    pub fn switch_provider(
        &self,
        provider: Arc<dyn CloudSandboxProvider>,
        new_config: Option<SessionSandboxConfig>,
    ) {
        self.registry.register(Arc::clone(&provider));
        if let Ok(mut guard) = self.active_provider.write() {
            *guard = provider;
        }
        if let Some(cfg) = new_config {
            if let Ok(mut guard) = self.config.write() {
                *guard = cfg;
            }
        }
    }

    pub async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        self.active_provider().health_check().await
    }

    async fn session_lock(&self, key: &(String, String)) -> Arc<Mutex<()>> {
        let mut locks = self.session_locks.lock().await;
        Arc::clone(
            locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    fn resolve_provider(
        &self,
        provider_override: Option<&str>,
    ) -> SandboxProviderResult<Arc<dyn CloudSandboxProvider>> {
        if let Some(id) = provider_override.map(str::trim).filter(|s| !s.is_empty()) {
            self.registry.get(id).ok_or_else(|| {
                SandboxProviderError::Unavailable(
                    id.to_string(),
                    "requested sandbox provider is not registered".into(),
                )
            })
        } else {
            Ok(self.active_provider())
        }
    }

    /// Lazily create or resume the isolated sandbox bound to `(tenant_id, session_id)`.
    pub async fn ensure_session_sandbox(
        &self,
        tenant_id: &str,
        session_id: &str,
        provider_override: Option<&str>,
        template_override: Option<&str>,
    ) -> SandboxProviderResult<(Arc<dyn CloudSandboxProvider>, SessionSandboxLease)> {
        let key = (tenant_id.to_string(), session_id.to_string());
        let lock = self.session_lock(&key).await;
        let _guard = lock.lock().await;

        let target_provider = self.resolve_provider(provider_override)?;

        if let Some(existing) = self.leases.read().ok().and_then(|g| g.get(&key).cloned()) {
            let lease_provider = self
                .registry
                .get(&existing.provider_id)
                .unwrap_or_else(|| Arc::clone(&target_provider));
            if existing.provider_id == target_provider.provider_id() {
                if existing.state == SandboxState::Paused
                    && lease_provider.capabilities().supports_pause_resume
                {
                    let resumed = lease_provider.resume_sandbox(&existing.sandbox_id).await?;
                    let lease = SessionSandboxLease::from(&resumed);
                    if let Ok(mut leases) = self.leases.write() {
                        leases.insert(key, lease.clone());
                    }
                    return Ok((lease_provider, lease));
                }
                if let Ok(Some(live)) = lease_provider.get_sandbox(&existing.sandbox_id).await {
                    if live.state == SandboxState::Running {
                        let mut updated = existing;
                        updated.last_used_at_ms = now_ms();
                        if let Ok(mut leases) = self.leases.write() {
                            leases.insert(key, updated.clone());
                        }
                        return Ok((lease_provider, updated));
                    }
                }
            }
        }

        let cfg = self.config();
        let spec = SandboxCreateSpec {
            tenant_id: tenant_id.to_string(),
            session_id: session_id.to_string(),
            template_id: template_override
                .map(str::to_string)
                .or(cfg.default_template_id),
            timeout_secs: Some(cfg.idle_timeout_secs.max(60)),
            allow_internet_access: cfg.allow_internet_access,
            ..Default::default()
        };
        let created = target_provider.create_sandbox(spec).await?;
        let lease = SessionSandboxLease::from(&created);
        if let Ok(mut leases) = self.leases.write() {
            leases.insert(key, lease.clone());
        }
        Ok((target_provider, lease))
    }

    /// Execute a command inside the session's isolated sandbox (or an ephemeral sandbox).
    pub async fn exec_for_session(
        &self,
        tenant_id: &str,
        session_id: Option<&str>,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let cfg = self.config();
        let effective_session = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if cfg.lifecycle == SandboxLifecycleMode::Ephemeral || effective_session.is_none() {
            let provider = self.resolve_provider(req.provider.as_deref())?;
            let ephemeral_session = effective_session
                .unwrap_or_else(|| format!("ephemeral-{}", uuid::Uuid::new_v4().simple()));
            let spec = SandboxCreateSpec {
                tenant_id: tenant_id.to_string(),
                session_id: ephemeral_session,
                template_id: req.template.clone().or(cfg.default_template_id),
                timeout_secs: Some(cfg.idle_timeout_secs.max(60)),
                allow_internet_access: req.allow_network || cfg.allow_internet_access,
                ..Default::default()
            };
            let inst = provider.create_sandbox(spec).await?;
            let result = provider.exec(&inst.sandbox_id, req).await;
            let _ = provider.destroy_sandbox(&inst.sandbox_id).await;
            return result;
        }

        let sid = effective_session.unwrap_or_default();
        let (provider, lease) = self
            .ensure_session_sandbox(
                tenant_id,
                &sid,
                req.provider.as_deref(),
                req.template.as_deref(),
            )
            .await?;
        let res = provider.exec(&lease.sandbox_id, req).await;
        if let Ok(mut leases) = self.leases.write() {
            if let Some(entry) = leases.get_mut(&(tenant_id.to_string(), sid)) {
                entry.last_used_at_ms = now_ms();
            }
        }
        res
    }

    /// Execute a filesystem operation inside the session's isolated sandbox.
    pub async fn fs_op_for_session(
        &self,
        tenant_id: &str,
        session_id: Option<&str>,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let sid = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default");
        let (provider, lease) = self
            .ensure_session_sandbox(tenant_id, sid, req.provider.as_deref(), None)
            .await?;
        let res = provider.fs_op(&lease.sandbox_id, req).await;
        if let Ok(mut leases) = self.leases.write() {
            if let Some(entry) = leases.get_mut(&(tenant_id.to_string(), sid.to_string())) {
                entry.last_used_at_ms = now_ms();
            }
        }
        res
    }

    pub fn list_leases(&self, tenant_id: Option<&str>) -> Vec<SessionSandboxLease> {
        self.leases
            .read()
            .map(|guard| {
                guard
                    .values()
                    .filter(|l| tenant_id.is_none_or(|t| l.tenant_id == t))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn pause_sandbox_by_id(
        &self,
        tenant_id: &str,
        sandbox_id: &str,
    ) -> SandboxProviderResult<()> {
        let lease = self.find_lease_by_sandbox_id(tenant_id, sandbox_id)?;
        let provider = self.resolve_provider(Some(&lease.provider_id))?;
        provider.pause_sandbox(sandbox_id).await?;
        if let Ok(mut leases) = self.leases.write() {
            if let Some(entry) = leases.get_mut(&(lease.tenant_id, lease.session_id)) {
                entry.state = SandboxState::Paused;
            }
        }
        Ok(())
    }

    pub async fn resume_sandbox_by_id(
        &self,
        tenant_id: &str,
        sandbox_id: &str,
    ) -> SandboxProviderResult<SessionSandboxLease> {
        let lease = self.find_lease_by_sandbox_id(tenant_id, sandbox_id)?;
        let provider = self.resolve_provider(Some(&lease.provider_id))?;
        let resumed = provider.resume_sandbox(sandbox_id).await?;
        let updated = SessionSandboxLease::from(&resumed);
        if let Ok(mut leases) = self.leases.write() {
            leases.insert((lease.tenant_id, lease.session_id), updated.clone());
        }
        Ok(updated)
    }

    pub async fn destroy_sandbox_by_id(
        &self,
        tenant_id: &str,
        sandbox_id: &str,
    ) -> SandboxProviderResult<()> {
        let lease = self.find_lease_by_sandbox_id(tenant_id, sandbox_id)?;
        let provider = self.resolve_provider(Some(&lease.provider_id))?;
        provider.destroy_sandbox(sandbox_id).await?;
        if let Ok(mut leases) = self.leases.write() {
            leases.remove(&(lease.tenant_id, lease.session_id));
        }
        Ok(())
    }

    /// Reap sandboxes idle longer than `idle_timeout_secs` (pause if supported, else destroy).
    pub async fn reap_idle(&self) -> usize {
        let timeout_ms = self.config().idle_timeout_secs.saturating_mul(1000);
        let cutoff = now_ms().saturating_sub(timeout_ms);
        let candidates: Vec<SessionSandboxLease> = self
            .leases
            .read()
            .map(|g| {
                g.values()
                    .filter(|l| l.state == SandboxState::Running && l.last_used_at_ms < cutoff)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let mut reaped = 0;
        for lease in candidates {
            let Ok(provider) = self.resolve_provider(Some(&lease.provider_id)) else {
                continue;
            };
            if provider.capabilities().supports_pause_resume {
                if provider.pause_sandbox(&lease.sandbox_id).await.is_ok() {
                    if let Ok(mut leases) = self.leases.write() {
                        if let Some(entry) = leases.get_mut(&(lease.tenant_id, lease.session_id)) {
                            entry.state = SandboxState::Paused;
                        }
                    }
                    reaped += 1;
                }
            } else if provider.destroy_sandbox(&lease.sandbox_id).await.is_ok() {
                if let Ok(mut leases) = self.leases.write() {
                    leases.remove(&(lease.tenant_id, lease.session_id));
                }
                reaped += 1;
            }
        }
        reaped
    }

    fn find_lease_by_sandbox_id(
        &self,
        tenant_id: &str,
        sandbox_id: &str,
    ) -> SandboxProviderResult<SessionSandboxLease> {
        let guard = self
            .leases
            .read()
            .map_err(|_| SandboxProviderError::Execution("sandbox leases lock poisoned".into()))?;
        guard
            .values()
            .find(|l| l.sandbox_id == sandbox_id && l.tenant_id == tenant_id)
            .cloned()
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))
    }
}

/// Zero-copy wrapper stored inside `HostKernel::active_sandbox_provider`.
#[derive(Clone)]
pub struct BoundCloudSandboxHandle(pub Arc<SessionSandboxManager>);
