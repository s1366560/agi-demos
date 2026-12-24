//! Per-session isolated cloud sandbox lifecycle manager with hot-switchable providers,
//! circuit-breaker fallback degradation (CubeSandbox default -> hardened Docker fallback),
//! RAII ephemeral cleanup, and lock pruning.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicI64;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult, SandboxFsRequest, SandboxFsResult};
use tokio::sync::Mutex;

use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxProviderCapabilities,
    SandboxProviderError, SandboxProviderRegistry, SandboxProviderResult, SandboxState,
};
use crate::provider_workspace::{VolumeMountSpec, WorkspacePersistenceMode};
use crate::session_durable::PendingDurableCreate;
use crate::session_fallback::{
    combine_dual_failure_error, is_degradable_error, is_forbidden_fallback_id, FallbackCircuitState,
};

pub use crate::session_fallback::{
    DegradationCallback, DegradationEvent, SandboxFallbackStatus, SandboxLifecycleMode,
    SessionSandboxConfig, SessionSandboxLease, DEFAULT_FALLBACK_COOLDOWN_MS,
};

type SessionKey = (String, String);
type SessionLockMap = Mutex<HashMap<SessionKey, Arc<Mutex<()>>>>;

pub(crate) struct CreateSpecParams<'a> {
    pub tenant_id: &'a str,
    pub session_id: &'a str,
    pub template_override: Option<&'a str>,
    pub allow_network: bool,
    pub cfg: &'a SessionSandboxConfig,
    pub is_fallback: bool,
    pub require_durable_volume: bool,
    pub volume_mounts: Vec<VolumeMountSpec>,
}

struct MidSessionFallbackParams<'a> {
    key: &'a SessionKey,
    primary_id: &'a str,
    dead_sandbox_id: &'a str,
    fallback: &'a Arc<dyn CloudSandboxProvider>,
    template_override: Option<&'a str>,
    cfg: &'a SessionSandboxConfig,
    primary_err: &'a SandboxProviderError,
}

/// Manages per-session isolated cloud sandboxes and supports runtime switching and
/// transparent circuit-breaker degradation across providers.
pub struct SessionSandboxManager {
    pub(crate) registry: SandboxProviderRegistry,
    pub(crate) active_provider: RwLock<Arc<dyn CloudSandboxProvider>>,
    pub(crate) config: RwLock<SessionSandboxConfig>,
    pub(crate) leases: RwLock<HashMap<SessionKey, SessionSandboxLease>>,
    pub(crate) session_volume_mounts: RwLock<HashMap<SessionKey, Vec<VolumeMountSpec>>>,
    pub(crate) pending_durable_creates: RwLock<HashMap<SessionKey, PendingDurableCreate>>,
    pub(crate) writable_volume_owners: RwLock<HashMap<String, SessionKey>>,
    pub(crate) durable_epoch: AtomicI64,
    pub(crate) session_locks: SessionLockMap,
    pub(crate) circuit: RwLock<FallbackCircuitState>,
    pub(crate) on_degraded: RwLock<Option<DegradationCallback>>,
    pub(crate) persistence_mode: RwLock<WorkspacePersistenceMode>,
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
            session_volume_mounts: RwLock::new(HashMap::new()),
            pending_durable_creates: RwLock::new(HashMap::new()),
            writable_volume_owners: RwLock::new(HashMap::new()),
            durable_epoch: AtomicI64::new(1),
            session_locks: Mutex::new(HashMap::new()),
            circuit: RwLock::new(FallbackCircuitState::default()),
            on_degraded: RwLock::new(None),
            persistence_mode: RwLock::new(WorkspacePersistenceMode::EphemeralLocalDev),
        }
    }

    pub fn registry(&self) -> &SandboxProviderRegistry {
        &self.registry
    }

    pub fn set_degradation_hook(&self, cb: DegradationCallback) {
        if let Ok(mut guard) = self.on_degraded.write() {
            *guard = Some(cb);
        }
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

    pub fn fallback_status(&self) -> SandboxFallbackStatus {
        let configured = self.active_provider_id();
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            return SandboxFallbackStatus {
                configured_provider: configured.clone(),
                effective_provider: configured,
                fallback_provider: None,
                fallback_enabled: false,
                degraded: false,
                fallback_reason: None,
            };
        }
        let cfg = self.config();
        let circuit = self
            .circuit
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        let effective = if circuit.degraded {
            circuit
                .effective_provider_id
                .unwrap_or_else(|| configured.clone())
        } else {
            configured.clone()
        };
        SandboxFallbackStatus {
            configured_provider: configured,
            effective_provider: effective,
            fallback_provider: cfg.fallback_provider,
            fallback_enabled: cfg.fallback_enabled,
            degraded: circuit.degraded,
            fallback_reason: if circuit.degraded {
                circuit.last_primary_error
            } else {
                None
            },
        }
    }

    pub(crate) fn reset_circuit(&self) {
        if let Ok(mut guard) = self.circuit.write() {
            *guard = FallbackCircuitState::default();
        }
    }

    pub(crate) fn trip_circuit(&self, primary_id: &str, fallback_id: &str, reason: String) {
        let now = now_ms();
        if let Ok(mut guard) = self.circuit.write() {
            guard.degraded = true;
            guard.degraded_since_ms = Some(now);
            guard.effective_provider_id = Some(fallback_id.to_string());
            guard.last_primary_error = Some(reason.clone());
        }
        tracing::warn!(
            primary = %primary_id,
            fallback = %fallback_id,
            reason = %reason,
            "primary cloud sandbox provider unavailable; degrading to fallback"
        );
        let cb = self.on_degraded.read().ok().and_then(|g| g.clone());
        if let Some(hook) = cb {
            hook(DegradationEvent {
                primary_provider: primary_id.to_string(),
                fallback_provider: fallback_id.to_string(),
                reason,
            });
        }
    }

    pub(crate) fn should_fast_path_fallback(&self, cfg: &SessionSandboxConfig) -> bool {
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            return false;
        }
        let circuit = self
            .circuit
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|e| e.into_inner().clone());
        if !circuit.degraded {
            return false;
        }
        let Some(since) = circuit.degraded_since_ms else {
            return false;
        };
        now_ms().saturating_sub(since) < cfg.fallback_cooldown_ms
    }

    pub(crate) fn resolve_fallback_provider(
        &self,
        primary_id: &str,
        cfg: &SessionSandboxConfig,
    ) -> Option<Arc<dyn CloudSandboxProvider>> {
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            return None;
        }
        if !cfg.fallback_enabled {
            return None;
        }
        let fallback_id = cfg
            .fallback_provider
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        if is_forbidden_fallback_id(fallback_id) || fallback_id.eq_ignore_ascii_case(primary_id) {
            return None;
        }
        self.registry.get(fallback_id)
    }

    /// Hot-switch the active sandbox infrastructure provider at runtime and reset circuit state.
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
        self.reset_circuit();
    }

    /// Atomically refresh ALL providers in the registry, update active provider/config,
    /// and reset fallback circuit state.
    pub fn refresh_providers(
        &self,
        providers: Vec<Arc<dyn CloudSandboxProvider>>,
        active: Arc<dyn CloudSandboxProvider>,
        new_config: Option<SessionSandboxConfig>,
    ) {
        self.registry.replace_all(providers);
        self.registry.register(Arc::clone(&active));
        if let Ok(mut guard) = self.active_provider.write() {
            *guard = active;
        }
        if let Some(cfg) = new_config {
            if let Ok(mut guard) = self.config.write() {
                *guard = cfg;
            }
        }
        self.reset_circuit();
    }

    pub async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        self.active_provider().health_check().await
    }

    pub(crate) async fn session_lock(&self, key: &(String, String)) -> Arc<Mutex<()>> {
        let mut locks = self.session_locks.lock().await;
        Arc::clone(
            locks
                .entry(key.clone())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    pub(crate) async fn prune_session_lock(&self, key: &SessionKey) {
        let mut locks = self.session_locks.lock().await;
        if let Some(entry) = locks.get(key) {
            if Arc::strong_count(entry) == 1 {
                locks.remove(key);
            }
        }
    }

    pub(crate) async fn prune_orphan_session_locks(&self) {
        let active_keys: HashSet<SessionKey> = self
            .leases
            .read()
            .map(|g| g.keys().cloned().collect())
            .unwrap_or_default();
        let mut locks = self.session_locks.lock().await;
        locks.retain(|k, v| active_keys.contains(k) || Arc::strong_count(v) > 1);
    }

    pub(crate) fn resolve_provider(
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

    pub(crate) fn build_create_spec(params: CreateSpecParams<'_>) -> SandboxCreateSpec {
        // CRITICAL: Never forward primary's `default_template_id` (e.g. CubeSandbox `"base"`)
        // to the fallback provider (e.g. Docker `"agistack/execd:latest"`).
        let template_id = if params.is_fallback {
            params.template_override.map(str::to_string)
        } else {
            params
                .template_override
                .map(str::to_string)
                .or_else(|| params.cfg.default_template_id.clone())
        };
        SandboxCreateSpec {
            tenant_id: params.tenant_id.to_string(),
            session_id: params.session_id.to_string(),
            template_id,
            timeout_secs: Some(params.cfg.idle_timeout_secs.max(60)),
            allow_internet_access: params.allow_network || params.cfg.allow_internet_access,
            volume_mounts: params.volume_mounts,
            require_durable_volume: params.require_durable_volume,
            ..Default::default()
        }
    }

    async fn destroy_superseded_lease(&self, superseded: Option<SessionSandboxLease>) {
        let Some(old) = superseded else {
            return;
        };
        if let Some(provider) = self.registry.get(&old.provider_id) {
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                provider.destroy_sandbox(&old.sandbox_id),
            )
            .await;
        }
    }

    async fn provision_or_reuse_on_provider(
        &self,
        key: &SessionKey,
        provider: &Arc<dyn CloudSandboxProvider>,
        template_override: Option<&str>,
        cfg: &SessionSandboxConfig,
        is_fallback: bool,
    ) -> SandboxProviderResult<SessionSandboxLease> {
        let require_durable = self.persistence_mode() == WorkspacePersistenceMode::DurableVolume;
        let mounts = self.session_volume_mounts(&key.0, &key.1);
        if require_durable && mounts.is_empty() {
            return Err(SandboxProviderError::DurabilityViolation(format!(
                "DurableVolume mode requires a persistent volume mount bound to session ({}, {})",
                key.0, key.1
            )));
        }
        let newly_reserved = if require_durable {
            self.ensure_durable_provisioning_ready_locked(key, &mounts)
                .await?
        } else {
            Vec::new()
        };

        let existing = self.leases.read().ok().and_then(|g| g.get(key).cloned());
        if let Some(ref lease) = existing {
            if lease.provider_id == provider.provider_id() {
                let live_opt = if require_durable {
                    match provider.get_sandbox(&lease.sandbox_id).await {
                        Ok(v) => v,
                        Err(err) => {
                            self.rollback_writable_volume_reservations(key, &newly_reserved);
                            return Err(err);
                        }
                    }
                } else {
                    provider.get_sandbox(&lease.sandbox_id).await.ok().flatten()
                };
                let mounts_compatible = !require_durable
                    || live_opt
                        .as_ref()
                        .is_some_and(|live| Self::instance_matches_durable_mounts(live, &mounts));
                if mounts_compatible {
                    if lease.state == SandboxState::Paused
                        && provider.capabilities().supports_pause_resume
                    {
                        let resumed = match provider.resume_sandbox(&lease.sandbox_id).await {
                            Ok(r) => r,
                            Err(err) => {
                                self.rollback_writable_volume_reservations(key, &newly_reserved);
                                return Err(err);
                            }
                        };
                        let updated = SessionSandboxLease::from(&resumed);
                        if let Ok(mut leases) = self.leases.write() {
                            leases.insert(key.clone(), updated.clone());
                        }
                        return Ok(updated);
                    }
                    if live_opt
                        .as_ref()
                        .is_some_and(|live| live.state == SandboxState::Running)
                    {
                        let mut updated = lease.clone();
                        updated.last_used_at_ms = now_ms();
                        if let Ok(mut leases) = self.leases.write() {
                            leases.insert(key.clone(), updated.clone());
                        }
                        return Ok(updated);
                    }
                }
            }
        }

        // In DurableVolume mode, NEVER mount a replacement VM before confirming the superseded
        // writer is terminated and gone from the provider (fail closed on delete/list error).
        if require_durable {
            if let Some(ref old_lease) = existing {
                let keep_rw: Vec<String> = mounts
                    .iter()
                    .filter(|m| !m.read_only)
                    .map(|m| m.volume_id.clone())
                    .collect();
                if let Err(err) = self
                    .terminate_and_verify_durable_lease(key, old_lease, &keep_rw)
                    .await
                {
                    self.rollback_writable_volume_reservations(key, &newly_reserved);
                    return Err(err);
                }
            }
        }

        let mut spec = Self::build_create_spec(CreateSpecParams {
            tenant_id: &key.0,
            session_id: &key.1,
            template_override,
            allow_network: false,
            cfg,
            is_fallback,
            require_durable_volume: require_durable,
            volume_mounts: mounts,
        });
        let created = if require_durable {
            self.create_durable_sandbox_tracked(key, provider, &mut spec)
                .await?
        } else {
            provider.create_sandbox(spec).await?
        };
        let lease = SessionSandboxLease::from(&created);
        let superseded = self
            .leases
            .write()
            .ok()
            .and_then(|mut leases| leases.insert(key.clone(), lease.clone()))
            .filter(|old| old.sandbox_id != lease.sandbox_id);
        if !require_durable {
            self.destroy_superseded_lease(superseded).await;
        }
        Ok(lease)
    }

    /// Lazily create or resume the isolated sandbox bound to `(tenant_id, session_id)`.
    pub async fn ensure_session_sandbox(
        &self,
        tenant_id: &str,
        session_id: &str,
        provider_override: Option<&str>,
        template_override: Option<&str>,
    ) -> SandboxProviderResult<(Arc<dyn CloudSandboxProvider>, SessionSandboxLease)> {
        let cfg = self.config();
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            if cfg.lifecycle == SandboxLifecycleMode::Ephemeral {
                return Err(SandboxProviderError::DurabilityViolation(
                    "SandboxLifecycleMode::Ephemeral is forbidden under DurableVolume mode".into(),
                ));
            }
            if tenant_id.trim().is_empty() || session_id.trim().is_empty() {
                return Err(SandboxProviderError::DurabilityViolation(
                    "DurableVolume mode requires non-empty tenant_id and session_id".into(),
                ));
            }
        }
        let key = (tenant_id.to_string(), session_id.to_string());
        let lock = self.session_lock(&key).await;
        let _guard = lock.lock().await;

        // Explicit provider override bypasses circuit breaker & fallback completely,
        // but still enforces DurableVolume mode fail-closed.
        if provider_override.is_some_and(|s| !s.trim().is_empty()) {
            let target = self.resolve_provider(provider_override)?;
            self.enforce_provider_durability(&target)?;
            let lease = self
                .provision_or_reuse_on_provider(&key, &target, template_override, &cfg, false)
                .await?;
            return Ok((target, lease));
        }

        let primary = self.active_provider();
        self.enforce_provider_durability(&primary)?;
        let primary_id = primary.provider_id().to_string();
        let fallback = self.resolve_fallback_provider(&primary_id, &cfg);

        // Fast-path directly to fallback while circuit is degraded within cooldown window.
        if self.should_fast_path_fallback(&cfg) {
            if let Some(fb) = fallback {
                let lease = self
                    .provision_or_reuse_on_provider(&key, &fb, template_override, &cfg, true)
                    .await?;
                return Ok((fb, lease));
            }
        }

        // Closed circuit or half-open recovery probe after cooldown elapsed.
        match self
            .provision_or_reuse_on_provider(&key, &primary, template_override, &cfg, false)
            .await
        {
            Ok(lease) => {
                self.reset_circuit();
                Ok((primary, lease))
            }
            Err(primary_err) if is_degradable_error(&primary_err) => {
                let Some(fb) = fallback else {
                    return Err(primary_err);
                };
                let fallback_id = fb.provider_id().to_string();
                self.trip_circuit(&primary_id, &fallback_id, primary_err.to_string());
                match self
                    .provision_or_reuse_on_provider(&key, &fb, template_override, &cfg, true)
                    .await
                {
                    Ok(lease) => Ok((fb, lease)),
                    Err(fb_err) => Err(combine_dual_failure_error(
                        &primary_id,
                        &primary_err,
                        &fallback_id,
                        &fb_err,
                    )),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn touch_lease(&self, key: &SessionKey) {
        if let Ok(mut leases) = self.leases.write() {
            if let Some(entry) = leases.get_mut(key) {
                entry.last_used_at_ms = now_ms();
            }
        }
    }

    async fn evict_dead_primary_lease(&self, key: &SessionKey, dead_sandbox_id: &str) {
        let removed = self.leases.write().ok().and_then(|mut g| {
            if g.get(key).is_some_and(|l| l.sandbox_id == dead_sandbox_id) {
                g.remove(key)
            } else {
                None
            }
        });
        self.destroy_superseded_lease(removed).await;
    }

    async fn provision_fallback_after_primary_failure(
        &self,
        params: MidSessionFallbackParams<'_>,
    ) -> SandboxProviderResult<SessionSandboxLease> {
        let fallback_id = params.fallback.provider_id();
        let lock = self.session_lock(params.key).await;
        let _guard = lock.lock().await;
        self.evict_dead_primary_lease(params.key, params.dead_sandbox_id)
            .await;
        self.trip_circuit(
            params.primary_id,
            fallback_id,
            params.primary_err.to_string(),
        );
        self.provision_or_reuse_on_provider(
            params.key,
            params.fallback,
            params.template_override,
            params.cfg,
            true,
        )
        .await
        .map_err(|fb_err| {
            combine_dual_failure_error(params.primary_id, params.primary_err, fallback_id, &fb_err)
        })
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
            return self
                .exec_ephemeral(tenant_id, effective_session, req, &cfg)
                .await;
        }

        let sid = effective_session.unwrap_or_default();
        let key = (tenant_id.to_string(), sid.clone());
        let has_override = req
            .provider
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let (provider, lease) = self
            .ensure_session_sandbox(
                tenant_id,
                &sid,
                req.provider.as_deref(),
                req.template.as_deref(),
            )
            .await?;

        let primary_id = self.active_provider_id();
        let res = provider.exec(&lease.sandbox_id, req.clone()).await;
        match res {
            Ok(out) => {
                self.touch_lease(&key);
                Ok(out)
            }
            Err(primary_err)
                if !has_override
                    && provider.provider_id() == primary_id
                    && is_degradable_error(&primary_err) =>
            {
                let Some(fb) = self.resolve_fallback_provider(&primary_id, &cfg) else {
                    return Err(primary_err);
                };
                let fallback_id = fb.provider_id().to_string();
                let fb_lease = self
                    .provision_fallback_after_primary_failure(MidSessionFallbackParams {
                        key: &key,
                        primary_id: &primary_id,
                        dead_sandbox_id: &lease.sandbox_id,
                        fallback: &fb,
                        template_override: req.template.as_deref(),
                        cfg: &cfg,
                        primary_err: &primary_err,
                    })
                    .await?;
                let fb_res = fb.exec(&fb_lease.sandbox_id, req).await;
                if fb_res.is_ok() {
                    self.touch_lease(&key);
                }
                fb_res.map_err(|fb_err| {
                    combine_dual_failure_error(&primary_id, &primary_err, &fallback_id, &fb_err)
                })
            }
            Err(err) => Err(err),
        }
    }

    /// Execute a filesystem operation inside the session's isolated sandbox.
    pub async fn fs_op_for_session(
        &self,
        tenant_id: &str,
        session_id: Option<&str>,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let cfg = self.config();
        let trimmed_sid = session_id.map(str::trim).filter(|s| !s.is_empty());
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            if cfg.lifecycle == SandboxLifecycleMode::Ephemeral {
                return Err(SandboxProviderError::DurabilityViolation(
                    "SandboxLifecycleMode::Ephemeral is forbidden under DurableVolume mode".into(),
                ));
            }
            if trimmed_sid.is_none() {
                return Err(SandboxProviderError::DurabilityViolation(
                    "DurableVolume mode requires an explicit non-empty session_id for fs operations".into(),
                ));
            }
        }
        let sid = trimmed_sid.unwrap_or("default");
        let key = (tenant_id.to_string(), sid.to_string());
        let has_override = req
            .provider
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        let (provider, lease) = self
            .ensure_session_sandbox(tenant_id, sid, req.provider.as_deref(), None)
            .await?;

        let primary_id = self.active_provider_id();
        let res = provider.fs_op(&lease.sandbox_id, req.clone()).await;
        match res {
            Ok(out) => {
                self.touch_lease(&key);
                Ok(out)
            }
            Err(primary_err)
                if !has_override
                    && provider.provider_id() == primary_id
                    && is_degradable_error(&primary_err) =>
            {
                let Some(fb) = self.resolve_fallback_provider(&primary_id, &cfg) else {
                    return Err(primary_err);
                };
                let fallback_id = fb.provider_id().to_string();
                let fb_lease = self
                    .provision_fallback_after_primary_failure(MidSessionFallbackParams {
                        key: &key,
                        primary_id: &primary_id,
                        dead_sandbox_id: &lease.sandbox_id,
                        fallback: &fb,
                        template_override: None,
                        cfg: &cfg,
                        primary_err: &primary_err,
                    })
                    .await?;
                let fb_res = fb.fs_op(&fb_lease.sandbox_id, req).await;
                if fb_res.is_ok() {
                    self.touch_lease(&key);
                }
                fb_res.map_err(|fb_err| {
                    combine_dual_failure_error(&primary_id, &primary_err, &fallback_id, &fb_err)
                })
            }
            Err(err) => Err(err),
        }
    }

    #[cfg(test)]
    pub(crate) async fn session_lock_count(&self) -> usize {
        self.session_locks.lock().await.len()
    }

    #[cfg(test)]
    pub(crate) fn set_lease_last_used_for_test(
        &self,
        tenant_id: &str,
        session_id: &str,
        ts_ms: u64,
    ) {
        if let Ok(mut g) = self.leases.write() {
            if let Some(entry) = g.get_mut(&(tenant_id.to_string(), session_id.to_string())) {
                entry.last_used_at_ms = ts_ms;
            }
        }
    }
}

/// Zero-copy wrapper stored inside `HostKernel::active_sandbox_provider`.
#[derive(Clone)]
pub struct BoundCloudSandboxHandle(pub Arc<SessionSandboxManager>);

#[cfg(test)]
#[path = "session_manager_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "session_manager_edge_tests.rs"]
mod edge_tests;
