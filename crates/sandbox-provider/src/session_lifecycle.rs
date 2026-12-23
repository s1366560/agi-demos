//! Lifecycle management helpers (`list_leases`, `pause`, `resume`, `destroy`, `destroy_all`,
//! `reap_idle`) for [`crate::SessionSandboxManager`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult};
use tokio::sync::Mutex;

use crate::provider::{
    now_ms, CloudSandboxProvider, SandboxCreateSpec, SandboxInstance, SandboxProviderError,
    SandboxProviderRegistry, SandboxProviderResult, SandboxState,
};
use crate::provider_workspace::{
    ensure_durable_workdir_mount, validate_volume_mounts, VolumeMountSpec, WorkspacePersistenceMode,
};
use crate::session_fallback::{
    combine_dual_failure_error, is_degradable_error, EphemeralSandboxGuard, FallbackCircuitState,
    SandboxLifecycleMode, SessionSandboxConfig, SessionSandboxLease,
};
use crate::session_manager::{CreateSpecParams, SessionSandboxManager};
use crate::workspace_reconcile::{
    apply_workspace_create_metadata, reconcile_workspace_attachments, PendingCreateIntent,
    ReconcileClearReason, WorkspaceReconcileOutcome, WorkspaceReconcileRequest,
};

const SESSION_MANAGER_PROJECT_SCOPE: &str = "_session";

#[derive(Debug, Clone)]
pub(crate) struct PendingDurableCreate {
    pub provider_id: String,
    pub primary_volume_id: String,
    pub intent: PendingCreateIntent,
}

fn is_definite_non_creating_error(err: &SandboxProviderError) -> bool {
    matches!(
        err,
        SandboxProviderError::InvalidConfig(_)
            | SandboxProviderError::DurabilityViolation(_)
            | SandboxProviderError::Conflict(_)
            | SandboxProviderError::Unsupported(_, _)
    )
}

impl SessionSandboxManager {
    /// Construct a Cloud durable [`SessionSandboxManager`] locked to
    /// [`WorkspacePersistenceMode::DurableVolume`]. Rejects any initial provider that does not
    /// advertise `supports_durable_workspace == true` and permanently suppresses fallback downgrade.
    pub fn new_durable(
        registry: SandboxProviderRegistry,
        initial_provider: Arc<dyn CloudSandboxProvider>,
        mut config: SessionSandboxConfig,
    ) -> SandboxProviderResult<Self> {
        if !initial_provider.capabilities().supports_durable_workspace {
            return Err(SandboxProviderError::DurabilityViolation(format!(
                "provider '{}' does not support durable cross-node workspaces",
                initial_provider.provider_id()
            )));
        }
        if config.lifecycle == SandboxLifecycleMode::Ephemeral {
            return Err(SandboxProviderError::DurabilityViolation(
                "DurableVolume mode requires SandboxLifecycleMode::PerSession; ephemeral per-command lifecycle is forbidden to preserve single-writer volume fencing".into(),
            ));
        }
        config.fallback_enabled = false;
        config.fallback_provider = None;
        registry.register(Arc::clone(&initial_provider));
        Ok(Self {
            registry,
            active_provider: RwLock::new(initial_provider),
            config: RwLock::new(config),
            leases: RwLock::new(HashMap::new()),
            session_volume_mounts: RwLock::new(HashMap::new()),
            pending_durable_creates: RwLock::new(HashMap::new()),
            durable_epoch: AtomicI64::new(1),
            session_locks: Mutex::new(HashMap::new()),
            circuit: RwLock::new(FallbackCircuitState::default()),
            on_degraded: RwLock::new(None),
            persistence_mode: RwLock::new(WorkspacePersistenceMode::DurableVolume),
        })
    }

    pub fn persistence_mode(&self) -> WorkspacePersistenceMode {
        self.persistence_mode
            .read()
            .map(|g| *g)
            .unwrap_or_else(|e| *e.into_inner())
    }

    pub(crate) fn instance_matches_durable_mounts(
        inst: &SandboxInstance,
        expected: &[VolumeMountSpec],
    ) -> bool {
        ensure_durable_workdir_mount(&inst.volume_mounts, &inst.workdir).is_ok()
            && expected.iter().all(|m| inst.volume_mounts.contains(m))
    }

    /// Terminate a superseded durable sandbox and verify it is absent on the provider BEFORE
    /// mounting a replacement writer on the same persistent workspace (single-writer safety).
    pub(crate) async fn terminate_and_verify_durable_lease(
        &self,
        key: &(String, String),
        old: &SessionSandboxLease,
    ) -> SandboxProviderResult<()> {
        let old_provider = self.registry.get(&old.provider_id).ok_or_else(|| {
            SandboxProviderError::Unavailable(
                old.provider_id.clone(),
                format!(
                    "cannot verify termination of superseded durable sandbox '{}' because provider '{}' is not registered",
                    old.sandbox_id, old.provider_id
                ),
            )
        })?;
        old_provider.destroy_sandbox(&old.sandbox_id).await?;
        match old_provider.list_remote_sandboxes().await {
            Ok(remote) => {
                if remote.iter().any(|s| s.sandbox_id == old.sandbox_id) {
                    return Err(SandboxProviderError::Conflict(format!(
                        "superseded durable sandbox '{}' still present on provider after DELETE; refusing to mount replacement writer",
                        old.sandbox_id
                    )));
                }
            }
            Err(SandboxProviderError::Unsupported(_, _)) => {
                if old_provider.get_sandbox(&old.sandbox_id).await?.is_some() {
                    return Err(SandboxProviderError::Conflict(format!(
                        "superseded durable sandbox '{}' still present after DELETE; refusing to mount replacement writer",
                        old.sandbox_id
                    )));
                }
            }
            Err(err) => return Err(err),
        }
        if let Ok(mut leases) = self.leases.write() {
            if leases
                .get(key)
                .is_some_and(|cur| cur.sandbox_id == old.sandbox_id)
            {
                leases.remove(key);
            }
        }
        Ok(())
    }

    pub fn set_persistence_mode(
        &self,
        mode: WorkspacePersistenceMode,
    ) -> SandboxProviderResult<()> {
        let mut guard = self.persistence_mode.write().map_err(|_| {
            SandboxProviderError::Execution("persistence_mode lock poisoned".into())
        })?;
        if mode == WorkspacePersistenceMode::DurableVolume {
            let active = self.active_provider();
            if !active.capabilities().supports_durable_workspace {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "cannot enable DurableVolume mode while active provider '{}' is non-durable",
                    active.provider_id()
                )));
            }
            if self.config().lifecycle == SandboxLifecycleMode::Ephemeral {
                return Err(SandboxProviderError::DurabilityViolation(
                    "cannot enable DurableVolume mode while SandboxLifecycleMode::Ephemeral is configured; switch to PerSession first".into(),
                ));
            }
            if *guard != WorkspacePersistenceMode::DurableVolume {
                let active_leases = self.leases.read().map(|g| g.len()).unwrap_or(0);
                if active_leases > 0 {
                    return Err(SandboxProviderError::DurabilityViolation(format!(
                        "cannot enable DurableVolume mode while {active_leases} pre-existing session lease(s) are active; destroy or detach them first"
                    )));
                }
            }
            if let Ok(mut cfg) = self.config.write() {
                cfg.fallback_enabled = false;
                cfg.fallback_provider = None;
            }
            self.reset_circuit();
        }
        *guard = mode;
        Ok(())
    }

    pub fn try_switch_provider(
        &self,
        provider: Arc<dyn CloudSandboxProvider>,
        mut new_config: Option<SessionSandboxConfig>,
    ) -> SandboxProviderResult<()> {
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            if !provider.capabilities().supports_durable_workspace {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "cannot switch to non-durable provider '{}' while DurableVolume mode is active",
                    provider.provider_id()
                )));
            }
            if let Some(ref mut cfg) = new_config {
                if cfg.lifecycle == SandboxLifecycleMode::Ephemeral {
                    return Err(SandboxProviderError::DurabilityViolation(
                        "cannot configure SandboxLifecycleMode::Ephemeral while DurableVolume mode is active".into(),
                    ));
                }
                cfg.fallback_enabled = false;
                cfg.fallback_provider = None;
            }
        }
        self.switch_provider(provider, new_config);
        Ok(())
    }

    pub(crate) fn enforce_provider_durability(
        &self,
        provider: &Arc<dyn CloudSandboxProvider>,
    ) -> SandboxProviderResult<()> {
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume
            && !provider.capabilities().supports_durable_workspace
        {
            return Err(SandboxProviderError::DurabilityViolation(format!(
                "provider '{}' is non-durable and cannot serve DurableVolume workspaces",
                provider.provider_id()
            )));
        }
        Ok(())
    }

    /// Bind persistent external volume mounts to `(tenant_id, session_id)` for subsequent
    /// sandbox provisioning (required before provisioning under `DurableVolume` mode).
    pub fn bind_session_volume_mounts(
        &self,
        tenant_id: &str,
        session_id: &str,
        mounts: Vec<VolumeMountSpec>,
    ) -> SandboxProviderResult<()> {
        if mounts.is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "bind_session_volume_mounts requires at least one volume mount; use unbind_session_volume_mounts to clear".into(),
            ));
        }
        let validated = validate_volume_mounts(&mounts)?;
        let mut guard = self.session_volume_mounts.write().map_err(|_| {
            SandboxProviderError::Execution("session_volume_mounts lock poisoned".into())
        })?;
        guard.insert((tenant_id.to_string(), session_id.to_string()), validated);
        Ok(())
    }

    pub fn unbind_session_volume_mounts(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> Option<Vec<VolumeMountSpec>> {
        self.session_volume_mounts
            .write()
            .ok()
            .and_then(|mut g| g.remove(&(tenant_id.to_string(), session_id.to_string())))
    }

    pub fn session_volume_mounts(&self, tenant_id: &str, session_id: &str) -> Vec<VolumeMountSpec> {
        self.session_volume_mounts
            .read()
            .ok()
            .and_then(|g| {
                g.get(&(tenant_id.to_string(), session_id.to_string()))
                    .cloned()
            })
            .unwrap_or_default()
    }

    pub fn has_pending_durable_create(&self, tenant_id: &str, session_id: &str) -> bool {
        self.pending_durable_creates
            .read()
            .map(|g| g.contains_key(&(tenant_id.to_string(), session_id.to_string())))
            .unwrap_or(false)
    }

    /// Reconcile an unresolved durable sandbox creation attempt for `(tenant_id, session_id)`.
    /// Clears the pending state ONLY when Condition A (provider confirmed terminal deletion) or
    /// Condition B (`provider_enforced_fencing == true` at a strictly newer epoch) succeeds.
    pub async fn reconcile_pending_durable_create(
        &self,
        tenant_id: &str,
        session_id: &str,
        provider_enforced_fencing: bool,
    ) -> SandboxProviderResult<WorkspaceReconcileOutcome> {
        let key = (tenant_id.to_string(), session_id.to_string());
        let lock = self.session_lock(&key).await;
        let _guard = lock.lock().await;
        self.reconcile_pending_durable_create_locked(&key, provider_enforced_fencing)
            .await
    }

    /// Explicit audited operator escape hatch to clear an unresolved pending create after
    /// verifying on CubeAPI/CubeMaster that no in-flight creation remains (RFC 0002 section 5.1).
    pub async fn force_clear_pending_durable_create_after_audit(
        &self,
        tenant_id: &str,
        session_id: &str,
    ) -> bool {
        let key = (tenant_id.to_string(), session_id.to_string());
        let lock = self.session_lock(&key).await;
        let _guard = lock.lock().await;
        self.pending_durable_creates
            .write()
            .ok()
            .and_then(|mut g| g.remove(&key))
            .is_some()
    }

    pub(crate) async fn reconcile_pending_durable_create_locked(
        &self,
        key: &(String, String),
        provider_enforced_fencing: bool,
    ) -> SandboxProviderResult<WorkspaceReconcileOutcome> {
        let pending = self
            .pending_durable_creates
            .read()
            .ok()
            .and_then(|g| g.get(key).cloned());
        let Some(pending) = pending else {
            return Ok(WorkspaceReconcileOutcome::Cleared {
                destroyed_sandbox_ids: Vec::new(),
                reason: ReconcileClearReason::NoPendingIntentAndClean,
            });
        };
        let provider = self.registry.get(&pending.provider_id).ok_or_else(|| {
            SandboxProviderError::Unavailable(
                pending.provider_id.clone(),
                format!(
                    "cannot reconcile pending durable create '{}' because provider '{}' is not registered",
                    pending.intent.intent_id, pending.provider_id
                ),
            )
        })?;
        let current_lease_epoch = if provider_enforced_fencing {
            self.durable_epoch.fetch_add(1, Ordering::SeqCst)
        } else {
            pending.intent.lease_epoch
        };
        let req = WorkspaceReconcileRequest {
            tenant_id: key.0.clone(),
            project_id: SESSION_MANAGER_PROJECT_SCOPE.into(),
            workspace_id: key.1.clone(),
            volume_id: pending.primary_volume_id.clone(),
            known_active_sandbox_id: None,
            current_lease_epoch,
            pending_intent: Some(pending.intent.clone()),
            provider_enforced_fencing,
            include_readonly_mounts: false,
        };
        let outcome = reconcile_workspace_attachments(provider.as_ref(), &req).await?;
        if matches!(outcome, WorkspaceReconcileOutcome::Cleared { .. }) {
            if let Ok(mut g) = self.pending_durable_creates.write() {
                if g.get(key)
                    .is_some_and(|p| p.intent.intent_id == pending.intent.intent_id)
                {
                    g.remove(key);
                }
            }
        }
        Ok(outcome)
    }

    pub(crate) async fn ensure_no_unresolved_durable_create_locked(
        &self,
        key: &(String, String),
        mounts: &[VolumeMountSpec],
    ) -> SandboxProviderResult<()> {
        if self.has_pending_durable_create(&key.0, &key.1) {
            match self
                .reconcile_pending_durable_create_locked(key, false)
                .await?
            {
                WorkspaceReconcileOutcome::Cleared { .. } => {}
                WorkspaceReconcileOutcome::HoldReconciling { reason, .. } => {
                    return Err(SandboxProviderError::Conflict(format!(
                        "WORKSPACE_RECONCILING: {reason}"
                    )));
                }
            }
        }
        // Also block if another session on this manager holds an unresolved pending create
        // targeting any of the same persistent volumes.
        let conflict = self.pending_durable_creates.read().ok().and_then(|g| {
            g.iter().find_map(|(other_key, pending)| {
                if other_key != key
                    && mounts
                        .iter()
                        .any(|m| m.volume_id == pending.primary_volume_id)
                {
                    Some((other_key.1.clone(), pending.primary_volume_id.clone()))
                } else {
                    None
                }
            })
        });
        if let Some((other_session, vol_id)) = conflict {
            return Err(SandboxProviderError::Conflict(format!(
                "WORKSPACE_RECONCILING: volume '{vol_id}' has an unresolved pending durable create in session '{other_session}'"
            )));
        }
        Ok(())
    }

    pub(crate) async fn create_durable_sandbox_tracked(
        &self,
        key: &(String, String),
        provider: &Arc<dyn CloudSandboxProvider>,
        spec: &mut SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        let (primary_vol_id, primary_ro) = spec
            .volume_mounts
            .iter()
            .find(|m| !m.read_only)
            .or_else(|| spec.volume_mounts.first())
            .map(|m| (m.volume_id.clone(), m.read_only))
            .ok_or_else(|| {
                SandboxProviderError::DurabilityViolation(format!(
                    "DurableVolume mode requires a persistent volume mount bound to session ({}, {})",
                    key.0, key.1
                ))
            })?;
        let intent_id = format!("mgr-intent-{}", uuid::Uuid::new_v4().simple());
        let lease_epoch = self.durable_epoch.fetch_add(1, Ordering::SeqCst);
        apply_workspace_create_metadata(
            spec,
            SESSION_MANAGER_PROJECT_SCOPE,
            &key.1,
            &primary_vol_id,
            &intent_id,
            lease_epoch,
            primary_ro,
        );
        let pending = PendingDurableCreate {
            provider_id: provider.provider_id().to_string(),
            primary_volume_id: primary_vol_id,
            intent: PendingCreateIntent {
                intent_id: intent_id.clone(),
                lease_epoch,
                started_at_ms: now_ms(),
            },
        };
        // Persist unresolved intent BEFORE awaiting `create_sandbox` so timeouts, post-201
        // `wait_envd_ready` failures, and cancelled futures all fail closed on subsequent retries.
        {
            let mut guard = self.pending_durable_creates.write().map_err(|_| {
                SandboxProviderError::Execution("pending_durable_creates lock poisoned".into())
            })?;
            guard.insert(key.clone(), pending);
        }

        match provider.create_sandbox(spec.clone()).await {
            Ok(created) => {
                if let Ok(mut guard) = self.pending_durable_creates.write() {
                    if guard
                        .get(key)
                        .is_some_and(|p| p.intent.intent_id == intent_id)
                    {
                        guard.remove(key);
                    }
                }
                Ok(created)
            }
            Err(err) => {
                if is_definite_non_creating_error(&err) {
                    if let Ok(mut guard) = self.pending_durable_creates.write() {
                        if guard
                            .get(key)
                            .is_some_and(|p| p.intent.intent_id == intent_id)
                        {
                            guard.remove(key);
                        }
                    }
                }
                Err(err)
            }
        }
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
        self.enforce_provider_durability(&provider)?;
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            let mounts = self.session_volume_mounts(&lease.tenant_id, &lease.session_id);
            let live = provider
                .get_sandbox(sandbox_id)
                .await?
                .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
            if mounts.is_empty() || !Self::instance_matches_durable_mounts(&live, &mounts) {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "paused sandbox '{sandbox_id}' mounts do not satisfy DurableVolume bindings for session ({}, {})",
                    lease.tenant_id, lease.session_id
                )));
            }
        }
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
        let key = (lease.tenant_id, lease.session_id);
        if let Ok(mut leases) = self.leases.write() {
            leases.remove(&key);
        }
        self.prune_session_lock(&key).await;
        Ok(())
    }

    /// Destroy all active per-session sandboxes cleanly during plugin unload/shutdown.
    pub async fn destroy_all_sandboxes(&self) -> usize {
        let drained: Vec<SessionSandboxLease> = self
            .leases
            .write()
            .map(|mut g| std::mem::take(&mut *g).into_values().collect())
            .unwrap_or_default();
        let mut destroyed = 0;
        for lease in drained {
            let Some(provider) = self.registry.get(&lease.provider_id) else {
                continue;
            };
            match tokio::time::timeout(
                Duration::from_secs(5),
                provider.destroy_sandbox(&lease.sandbox_id),
            )
            .await
            {
                Ok(Ok(())) => destroyed += 1,
                Ok(Err(err)) => {
                    tracing::warn!(
                        provider = %lease.provider_id,
                        sandbox_id = %lease.sandbox_id,
                        error = %err,
                        "failed to destroy cloud sandbox on dispose"
                    );
                }
                Err(_) => {
                    tracing::warn!(
                        provider = %lease.provider_id,
                        sandbox_id = %lease.sandbox_id,
                        "timed out destroying cloud sandbox on dispose"
                    );
                }
            }
        }
        if let Ok(mut mounts) = self.session_volume_mounts.write() {
            mounts.clear();
        }
        if let Ok(mut pending) = self.pending_durable_creates.write() {
            pending.clear();
        }
        self.session_locks.lock().await.clear();
        destroyed
    }

    /// Drain local in-memory leases and locks during graceful Pod shutdown without destroying
    /// remote persistent MicroVMs or external Volumes (RFC 0002 section 5.1 SIGTERM pre-drain).
    pub async fn detach_local_leases_only(&self) -> Vec<SessionSandboxLease> {
        let drained = self
            .leases
            .write()
            .map(|mut g| std::mem::take(&mut *g).into_values().collect())
            .unwrap_or_default();
        if let Ok(mut mounts) = self.session_volume_mounts.write() {
            mounts.clear();
        }
        if let Ok(mut pending) = self.pending_durable_creates.write() {
            pending.clear();
        }
        self.session_locks.lock().await.clear();
        drained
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
        self.prune_orphan_session_locks().await;
        reaped
    }

    pub(crate) async fn exec_ephemeral_on(
        provider: Arc<dyn CloudSandboxProvider>,
        spec: SandboxCreateSpec,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let inst = provider.create_sandbox(spec).await?;
        let guard = EphemeralSandboxGuard::new(Arc::clone(&provider), inst.sandbox_id.clone());
        let res = provider.exec(&inst.sandbox_id, req).await;
        guard.destroy_now().await;
        res
    }

    pub(crate) async fn exec_ephemeral(
        &self,
        tenant_id: &str,
        effective_session: Option<String>,
        req: SandboxExecRequest,
        cfg: &SessionSandboxConfig,
    ) -> SandboxProviderResult<SandboxExecResult> {
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            return Err(SandboxProviderError::DurabilityViolation(
                "ephemeral execution (anonymous session or SandboxLifecycleMode::Ephemeral) is forbidden under DurableVolume mode to enforce single-writer workspace fencing".into(),
            ));
        }

        let ephemeral_session = effective_session
            .unwrap_or_else(|| format!("ephemeral-{}", uuid::Uuid::new_v4().simple()));

        if req
            .provider
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            let provider = self.resolve_provider(req.provider.as_deref())?;
            let spec = Self::build_create_spec(CreateSpecParams {
                tenant_id,
                session_id: &ephemeral_session,
                template_override: req.template.as_deref(),
                allow_network: req.allow_network,
                cfg,
                is_fallback: false,
                require_durable_volume: false,
                volume_mounts: Vec::new(),
            });
            return Self::exec_ephemeral_on(provider, spec, req).await;
        }

        let primary = self.active_provider();
        let primary_id = primary.provider_id().to_string();
        let fallback = self.resolve_fallback_provider(&primary_id, cfg);

        if self.should_fast_path_fallback(cfg) {
            if let Some(fb) = fallback {
                let spec = Self::build_create_spec(CreateSpecParams {
                    tenant_id,
                    session_id: &ephemeral_session,
                    template_override: req.template.as_deref(),
                    allow_network: req.allow_network,
                    cfg,
                    is_fallback: true,
                    require_durable_volume: false,
                    volume_mounts: Vec::new(),
                });
                return Self::exec_ephemeral_on(fb, spec, req).await;
            }
        }

        let primary_spec = Self::build_create_spec(CreateSpecParams {
            tenant_id,
            session_id: &ephemeral_session,
            template_override: req.template.as_deref(),
            allow_network: req.allow_network,
            cfg,
            is_fallback: false,
            require_durable_volume: false,
            volume_mounts: Vec::new(),
        });
        match Self::exec_ephemeral_on(Arc::clone(&primary), primary_spec, req.clone()).await {
            Ok(out) => {
                self.reset_circuit();
                Ok(out)
            }
            Err(primary_err) if is_degradable_error(&primary_err) => {
                let Some(fb) = fallback else {
                    return Err(primary_err);
                };
                let fallback_id = fb.provider_id().to_string();
                self.trip_circuit(&primary_id, &fallback_id, primary_err.to_string());
                let fb_spec = Self::build_create_spec(CreateSpecParams {
                    tenant_id,
                    session_id: &ephemeral_session,
                    template_override: req.template.as_deref(),
                    allow_network: req.allow_network,
                    cfg,
                    is_fallback: true,
                    require_durable_volume: false,
                    volume_mounts: Vec::new(),
                });
                Self::exec_ephemeral_on(fb, fb_spec, req)
                    .await
                    .map_err(|fb_err| {
                        combine_dual_failure_error(&primary_id, &primary_err, &fallback_id, &fb_err)
                    })
            }
            Err(err) => Err(err),
        }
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
