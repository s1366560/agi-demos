//! Durable workspace mode enforcement, atomic writable-volume writer reservation,
//! pending-create tracking, and provider reconciliation helpers for [`crate::SessionSandboxManager`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock};

use tokio::sync::Mutex;

use crate::provider::{
    now_ms, CloudSandboxProvider, SandboxCreateSpec, SandboxInstance, SandboxProviderError,
    SandboxProviderRegistry, SandboxProviderResult, SandboxState,
};
use crate::provider_workspace::{
    ensure_durable_workdir_mount, validate_volume_mounts, verify_durable_volume_mounts_contract,
    VolumeMountSpec, WorkspacePersistenceMode,
};
use crate::session_fallback::{
    FallbackCircuitState, SandboxLifecycleMode, SessionSandboxConfig, SessionSandboxLease,
};
use crate::session_manager::SessionSandboxManager;
use crate::workspace_reconcile::{
    apply_workspace_create_metadata, reconcile_readonly_create_intent_stateful,
    reconcile_workspace_attachments_stateful, PendingCreateIntent, ReadOnlyIntentReconcileRequest,
    ReconcileClearReason, ReconcileProgress, WorkspaceReconcileOutcome, WorkspaceReconcileRequest,
};

const SESSION_MANAGER_PROJECT_SCOPE: &str = "_session";

#[derive(Debug, Clone)]
pub(crate) struct PendingDurableCreate {
    pub provider_id: String,
    pub primary_volume_id: String,
    pub read_only: bool,
    pub intent: PendingCreateIntent,
    pub reconcile_progress: ReconcileProgress,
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
    /// advertise `supports_durable_workspace == true` or uses `SandboxLifecycleMode::Ephemeral`,
    /// and permanently suppresses fallback downgrade.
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
            writable_volume_owners: RwLock::new(HashMap::new()),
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

    pub(crate) fn sync_lease_state(
        &self,
        key: &(String, String),
        sandbox_id: &str,
        state: SandboxState,
    ) {
        if let Ok(mut leases) = self.leases.write() {
            if let Some(entry) = leases.get_mut(key) {
                if entry.sandbox_id == sandbox_id {
                    entry.state = state;
                }
            }
        }
    }

    pub(crate) fn session_owns_writable_mounts(
        &self,
        key: &(String, String),
        mounts: &[VolumeMountSpec],
    ) -> bool {
        let Ok(owners) = self.writable_volume_owners.read() else {
            return false;
        };
        mounts
            .iter()
            .filter(|m| !m.read_only)
            .all(|m| owners.get(&m.volume_id) == Some(key))
    }

    pub(crate) fn instance_matches_durable_mounts(
        inst: &SandboxInstance,
        expected: &[VolumeMountSpec],
    ) -> bool {
        let Ok(norm_actual) = validate_volume_mounts(&inst.volume_mounts) else {
            return false;
        };
        let Ok(norm_expected) = validate_volume_mounts(expected) else {
            return false;
        };
        !norm_expected.is_empty()
            && ensure_durable_workdir_mount(&norm_actual, &inst.workdir).is_ok()
            && norm_expected.iter().all(|m| norm_actual.contains(m))
    }

    /// Atomically reserve writer ownership for every writable volume in `mounts` for `key`.
    /// Read-only mounts (`read_only == true`) never conflict with or acquire writer reservations.
    /// Returns the list of volume IDs newly inserted by this call so callers can roll back
    /// strictly those reservations on pre-create failures.
    pub(crate) fn reserve_writable_volumes_for_session(
        &self,
        key: &(String, String),
        mounts: &[VolumeMountSpec],
    ) -> SandboxProviderResult<Vec<String>> {
        let rw_vols: Vec<&str> = mounts
            .iter()
            .filter(|m| !m.read_only)
            .map(|m| m.volume_id.as_str())
            .collect();
        if rw_vols.is_empty() {
            return Ok(Vec::new());
        }
        let mut owners = self.writable_volume_owners.write().map_err(|_| {
            SandboxProviderError::Execution("writable_volume_owners lock poisoned".into())
        })?;
        for &vol_id in &rw_vols {
            if let Some(other) = owners.get(vol_id) {
                if other != key {
                    return Err(SandboxProviderError::Conflict(format!(
                        "WORKSPACE_LEASE_HELD: writable volume '{vol_id}' is already reserved by session ({}, {})",
                        other.0, other.1
                    )));
                }
            }
        }
        let mut newly_reserved = Vec::new();
        for vol_id in rw_vols {
            if !owners.contains_key(vol_id) {
                owners.insert(vol_id.to_string(), key.clone());
                newly_reserved.push(vol_id.to_string());
            }
        }
        Ok(newly_reserved)
    }

    /// Roll back specific newly-inserted writable-volume reservations for `key`.
    pub(crate) fn rollback_writable_volume_reservations(
        &self,
        key: &(String, String),
        newly_reserved: &[String],
    ) {
        if newly_reserved.is_empty() {
            return;
        }
        if let Ok(mut owners) = self.writable_volume_owners.write() {
            for vol_id in newly_reserved {
                if owners.get(vol_id) == Some(key) {
                    owners.remove(vol_id);
                }
            }
        }
    }

    /// Release any writable-volume reservations owned by `key` that are not listed in `keep_volumes`.
    pub(crate) fn release_unused_writable_volumes_for_session(
        &self,
        key: &(String, String),
        keep_volumes: &[String],
    ) {
        if let Ok(mut owners) = self.writable_volume_owners.write() {
            owners.retain(|vol_id, owner| owner != key || keep_volumes.iter().any(|k| k == vol_id));
        }
    }

    /// Terminate a durable sandbox and verify it is absent on the provider BEFORE removing its
    /// lease or releasing writable-volume writer ownership (single-writer safety).
    pub(crate) async fn terminate_and_verify_durable_lease(
        &self,
        key: &(String, String),
        old: &SessionSandboxLease,
        keep_writable_volumes: &[String],
    ) -> SandboxProviderResult<()> {
        let old_provider = self.registry.get(&old.provider_id).ok_or_else(|| {
            SandboxProviderError::Unavailable(
                old.provider_id.clone(),
                format!(
                    "cannot verify termination of durable sandbox '{}' because provider '{}' is not registered",
                    old.sandbox_id, old.provider_id
                ),
            )
        })?;
        old_provider.destroy_sandbox(&old.sandbox_id).await?;
        match old_provider.list_remote_sandboxes().await {
            Ok(remote) => {
                if remote.iter().any(|s| s.sandbox_id == old.sandbox_id) {
                    return Err(SandboxProviderError::Conflict(format!(
                        "durable sandbox '{}' still present on provider after DELETE; retaining lease and writer ownership",
                        old.sandbox_id
                    )));
                }
            }
            Err(SandboxProviderError::Unsupported(_, _)) => {
                if old_provider.get_sandbox(&old.sandbox_id).await?.is_some() {
                    return Err(SandboxProviderError::Conflict(format!(
                        "durable sandbox '{}' still present after DELETE; retaining lease and writer ownership",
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
        if !keep_writable_volumes.is_empty() || !self.has_pending_durable_create(&key.0, &key.1) {
            self.release_unused_writable_volumes_for_session(key, keep_writable_volumes);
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
    /// Retains confirmed-deletion evidence across transient follow-up list failures and clears
    /// pending state ONLY when Condition A or Condition B succeeds.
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
        let removed = self
            .pending_durable_creates
            .write()
            .ok()
            .and_then(|mut g| g.remove(&key))
            .is_some();
        if removed && self.leases.read().is_ok_and(|g| !g.contains_key(&key)) {
            self.release_unused_writable_volumes_for_session(&key, &[]);
        }
        removed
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
        let mut progress = pending.reconcile_progress.clone();
        let res = if pending.read_only {
            let ro_req = ReadOnlyIntentReconcileRequest {
                tenant_id: key.0.clone(),
                project_id: SESSION_MANAGER_PROJECT_SCOPE.into(),
                workspace_id: key.1.clone(),
                volume_id: pending.primary_volume_id.clone(),
                current_lease_epoch,
                pending_intent: pending.intent.clone(),
                provider_enforced_fencing,
            };
            reconcile_readonly_create_intent_stateful(provider.as_ref(), &ro_req, &mut progress)
                .await
        } else {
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
            reconcile_workspace_attachments_stateful(provider.as_ref(), &req, &mut progress).await
        };
        match res {
            Ok(outcome @ WorkspaceReconcileOutcome::Cleared { .. }) => {
                if let Ok(mut g) = self.pending_durable_creates.write() {
                    if g.get(key)
                        .is_some_and(|p| p.intent.intent_id == pending.intent.intent_id)
                    {
                        g.remove(key);
                    }
                }
                if self.leases.read().is_ok_and(|g| !g.contains_key(key)) {
                    self.release_unused_writable_volumes_for_session(key, &[]);
                }
                Ok(outcome)
            }
            Ok(outcome @ WorkspaceReconcileOutcome::HoldReconciling { .. }) => {
                self.save_pending_reconcile_progress(key, &pending.intent.intent_id, progress);
                Ok(outcome)
            }
            Err(err) => {
                self.save_pending_reconcile_progress(key, &pending.intent.intent_id, progress);
                Err(err)
            }
        }
    }

    fn save_pending_reconcile_progress(
        &self,
        key: &(String, String),
        intent_id: &str,
        progress: ReconcileProgress,
    ) {
        if let Ok(mut g) = self.pending_durable_creates.write() {
            if let Some(entry) = g.get_mut(key) {
                if entry.intent.intent_id == intent_id {
                    entry.reconcile_progress = progress;
                }
            }
        }
    }

    pub(crate) async fn try_reuse_or_resume_existing_lease(
        &self,
        key: &(String, String),
        lease: &SessionSandboxLease,
        provider: &Arc<dyn CloudSandboxProvider>,
        require_durable: bool,
        mounts: &[VolumeMountSpec],
        newly_reserved: &[String],
    ) -> SandboxProviderResult<Option<SessionSandboxLease>> {
        if lease.provider_id != provider.provider_id() {
            return Ok(None);
        }
        let live_opt = if require_durable {
            match provider.get_sandbox(&lease.sandbox_id).await {
                Ok(v) => v,
                Err(err) => {
                    self.sync_lease_state(key, &lease.sandbox_id, SandboxState::Unknown);
                    self.rollback_writable_volume_reservations(key, newly_reserved);
                    return Err(err);
                }
            }
        } else {
            provider.get_sandbox(&lease.sandbox_id).await.ok().flatten()
        };
        match live_opt {
            Some(ref live) => {
                if live.state != lease.state {
                    self.sync_lease_state(key, &lease.sandbox_id, live.state);
                }
            }
            None => {
                self.sync_lease_state(key, &lease.sandbox_id, SandboxState::Unknown);
            }
        }
        let Some(live) = live_opt else {
            return Ok(None);
        };
        let mounts_compatible =
            !require_durable || Self::instance_matches_durable_mounts(&live, mounts);
        let identity_ok = live.tenant_id == key.0
            && (!require_durable || live.session_id.is_empty() || live.session_id == key.1);
        if !mounts_compatible || !identity_ok {
            return Ok(None);
        }
        if live.state == SandboxState::Paused && provider.capabilities().supports_pause_resume {
            let resumed = match provider.resume_sandbox(&lease.sandbox_id).await {
                Ok(r) => r,
                Err(err) => {
                    self.rollback_writable_volume_reservations(key, newly_reserved);
                    return Err(err);
                }
            };
            let updated = SessionSandboxLease::from(&resumed);
            if let Ok(mut leases) = self.leases.write() {
                leases.insert(key.clone(), updated.clone());
            }
            return Ok(Some(updated));
        }
        if live.state == SandboxState::Running {
            let mut updated = lease.clone();
            updated.state = SandboxState::Running;
            updated.last_used_at_ms = now_ms();
            if let Ok(mut leases) = self.leases.write() {
                leases.insert(key.clone(), updated.clone());
            }
            return Ok(Some(updated));
        }
        Ok(None)
    }

    pub(crate) async fn ensure_durable_provisioning_ready_locked(
        &self,
        key: &(String, String),
        mounts: &[VolumeMountSpec],
    ) -> SandboxProviderResult<Vec<String>> {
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
        // Atomically claim writer ownership for all writable mounts across both pending creates
        // and active leases on this manager (read-only mounts never acquire or conflict).
        self.reserve_writable_volumes_for_session(key, mounts)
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
            read_only: primary_ro,
            intent: PendingCreateIntent {
                intent_id: intent_id.clone(),
                lease_epoch,
                started_at_ms: now_ms(),
            },
            reconcile_progress: ReconcileProgress::default(),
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
                // Defense-in-depth: verify the returned durable sandbox actually reports
                // Running state and volume mounts matching the requested durable contract.
                let contract_err = if created.state != SandboxState::Running {
                    Some(format!(
                        "durable sandbox '{}' created in non-Running state {:?}",
                        created.sandbox_id, created.state
                    ))
                } else {
                    verify_durable_volume_mounts_contract(
                        &created.volume_mounts,
                        &spec.volume_mounts,
                        &created.workdir,
                    )
                    .err()
                    .map(|e| e.to_string())
                };
                if let Some(reason) = contract_err {
                    let cleaned = if provider.destroy_sandbox(&created.sandbox_id).await.is_ok() {
                        match provider.list_remote_sandboxes().await {
                            Ok(remote) => remote.iter().all(|s| s.sandbox_id != created.sandbox_id),
                            Err(SandboxProviderError::Unsupported(_, _)) => {
                                matches!(provider.get_sandbox(&created.sandbox_id).await, Ok(None))
                            }
                            Err(_) => false,
                        }
                    } else {
                        false
                    };
                    if cleaned {
                        if let Ok(mut guard) = self.pending_durable_creates.write() {
                            if guard
                                .get(key)
                                .is_some_and(|p| p.intent.intent_id == intent_id)
                            {
                                guard.remove(key);
                            }
                        }
                        if self.leases.read().is_ok_and(|g| !g.contains_key(key)) {
                            self.release_unused_writable_volumes_for_session(key, &[]);
                        }
                        return Err(SandboxProviderError::DurabilityViolation(reason));
                    }
                    return Err(SandboxProviderError::Unavailable(
                        provider.provider_id().to_string(),
                        format!(
                            "durable sandbox '{}' violated post-create contract ({reason}) and could not be confirmed terminated; reconciliation required",
                            created.sandbox_id
                        ),
                    ));
                }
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
                    if self.leases.read().is_ok_and(|g| !g.contains_key(key)) {
                        self.release_unused_writable_volumes_for_session(key, &[]);
                    }
                }
                Err(err)
            }
        }
    }
}
