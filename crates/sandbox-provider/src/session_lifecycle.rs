//! Lifecycle management helpers (`list_leases`, `pause`, `resume`, `destroy`, `destroy_all`,
//! `detach_local_leases_only`, `reap_idle`, `exec_ephemeral`) for [`crate::SessionSandboxManager`].

use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult};

use crate::provider::{
    now_ms, CloudSandboxProvider, SandboxCreateSpec, SandboxProviderError, SandboxProviderResult,
    SandboxState,
};
use crate::provider_workspace::WorkspacePersistenceMode;
use crate::session_fallback::{
    combine_dual_failure_error, is_degradable_error, EphemeralSandboxGuard, SessionSandboxConfig,
    SessionSandboxLease,
};
use crate::session_manager::{CreateSpecParams, SessionSandboxManager};

impl SessionSandboxManager {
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
        let _mode_guard = self.mode_transition_lock.read().await;
        let lease = self.find_lease_by_sandbox_id(tenant_id, sandbox_id)?;
        let key = (lease.tenant_id, lease.session_id);
        let lock = self.session_lock(&key).await;
        let _guard = lock.lock().await;
        let current = self
            .leases
            .read()
            .ok()
            .and_then(|g| g.get(&key).cloned())
            .filter(|cur| cur.sandbox_id == sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let provider = self.resolve_provider(Some(&current.provider_id))?;
        if let Err(err) = provider.pause_sandbox(sandbox_id).await {
            if matches!(err, SandboxProviderError::NotFound(_)) {
                self.sync_lease_state(&key, sandbox_id, SandboxState::Unknown);
            }
            return Err(err);
        }
        self.sync_lease_state(&key, sandbox_id, SandboxState::Paused);
        Ok(())
    }

    pub async fn resume_sandbox_by_id(
        &self,
        tenant_id: &str,
        sandbox_id: &str,
    ) -> SandboxProviderResult<SessionSandboxLease> {
        let _mode_guard = self.mode_transition_lock.read().await;
        let lease = self.find_lease_by_sandbox_id(tenant_id, sandbox_id)?;
        let key = (lease.tenant_id, lease.session_id);
        let lock = self.session_lock(&key).await;
        let _guard = lock.lock().await;
        let current = self
            .leases
            .read()
            .ok()
            .and_then(|g| g.get(&key).cloned())
            .filter(|cur| cur.sandbox_id == sandbox_id && cur.tenant_id == tenant_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let provider = self.resolve_provider(Some(&current.provider_id))?;
        self.enforce_provider_durability(&provider)?;

        let is_durable = self.persistence_mode() == WorkspacePersistenceMode::DurableVolume;
        let mounts = if is_durable {
            if self.has_pending_durable_create(&current.tenant_id, &current.session_id) {
                return Err(SandboxProviderError::Conflict(format!(
                    "WORKSPACE_RECONCILING: cannot resume sandbox '{sandbox_id}' while a durable create intent is unresolved"
                )));
            }
            let bound = self.session_volume_mounts(&current.tenant_id, &current.session_id);
            if bound.is_empty() {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "paused sandbox '{sandbox_id}' has no DurableVolume bindings for session ({}, {})",
                    current.tenant_id, current.session_id
                )));
            }
            bound
        } else {
            Vec::new()
        };

        let live = match provider.get_sandbox(sandbox_id).await? {
            Some(inst) => inst,
            None => {
                self.sync_lease_state(&key, sandbox_id, SandboxState::Unknown);
                return Err(SandboxProviderError::NotFound(sandbox_id.to_string()));
            }
        };
        if live.tenant_id != current.tenant_id
            || (!live.session_id.is_empty() && live.session_id != current.session_id)
        {
            return Err(SandboxProviderError::DurabilityViolation(format!(
                "sandbox '{sandbox_id}' remote tenant/session identity does not match authorized session ({}, {})",
                current.tenant_id, current.session_id
            )));
        }
        if is_durable {
            if !Self::instance_matches_durable_mounts(&live, &mounts) {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "paused sandbox '{sandbox_id}' mounts do not satisfy DurableVolume bindings for session ({}, {})",
                    current.tenant_id, current.session_id
                )));
            }
            if !self.session_owns_writable_mounts(&key, &live.volume_mounts) {
                return Err(SandboxProviderError::Conflict(format!(
                    "WORKSPACE_LEASE_HELD: session ({}, {}) does not hold writer ownership for paused sandbox '{sandbox_id}' writable mounts",
                    current.tenant_id, current.session_id
                )));
            }
        }
        if live.state != SandboxState::Paused {
            self.sync_lease_state(&key, sandbox_id, live.state);
            return Err(SandboxProviderError::Conflict(format!(
                "cannot resume sandbox '{sandbox_id}' in state {:?}; expected Paused",
                live.state
            )));
        }

        let resumed = provider.resume_sandbox(sandbox_id).await?;
        let updated = SessionSandboxLease::from(&resumed);
        if let Ok(mut leases) = self.leases.write() {
            leases.insert(key, updated.clone());
        }
        Ok(updated)
    }

    pub async fn destroy_sandbox_by_id(
        &self,
        tenant_id: &str,
        sandbox_id: &str,
    ) -> SandboxProviderResult<()> {
        let _mode_guard = self.mode_transition_lock.read().await;
        let lease = self.find_lease_by_sandbox_id(tenant_id, sandbox_id)?;
        let key = (lease.tenant_id, lease.session_id);
        let lock = self.session_lock(&key).await;
        {
            let _guard = lock.lock().await;
            let current = self
                .leases
                .read()
                .ok()
                .and_then(|g| g.get(&key).cloned())
                .filter(|cur| cur.sandbox_id == sandbox_id)
                .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
            if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
                // Verify remote absence BEFORE removing the lease or releasing writable-volume
                // writer reservations (fail closed if the sandbox remains attached).
                self.terminate_and_verify_durable_lease(&key, &current, &[])
                    .await?;
            } else {
                let provider = self.resolve_provider(Some(&current.provider_id))?;
                provider.destroy_sandbox(sandbox_id).await?;
                if let Ok(mut leases) = self.leases.write() {
                    if leases
                        .get(&key)
                        .is_some_and(|cur| cur.sandbox_id == sandbox_id)
                    {
                        leases.remove(&key);
                    }
                }
                if !self.has_pending_durable_create(&key.0, &key.1)
                    && self.leases.read().is_ok_and(|g| !g.contains_key(&key))
                {
                    self.release_unused_writable_volumes_for_session(&key, &[]);
                }
            }
        }
        drop(lock);
        self.prune_session_lock(&key).await;
        Ok(())
    }

    /// Destroy all active per-session sandboxes cleanly during plugin unload/shutdown.
    pub async fn destroy_all_sandboxes(&self) -> usize {
        let _mode_guard = self.mode_transition_lock.read().await;
        if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
            let candidates: Vec<SessionSandboxLease> = self
                .leases
                .read()
                .map(|g| g.values().cloned().collect())
                .unwrap_or_default();
            let mut destroyed = 0;
            for lease in candidates {
                let key = (lease.tenant_id.clone(), lease.session_id.clone());
                let lock = self.session_lock(&key).await;
                let _guard = lock.lock().await;
                let current = self
                    .leases
                    .read()
                    .ok()
                    .and_then(|g| g.get(&key).cloned())
                    .filter(|cur| cur.sandbox_id == lease.sandbox_id);
                let Some(current) = current else {
                    continue;
                };
                match tokio::time::timeout(
                    Duration::from_secs(5),
                    self.terminate_and_verify_durable_lease(&key, &current, &[]),
                )
                .await
                {
                    Ok(Ok(())) => destroyed += 1,
                    Ok(Err(err)) => {
                        tracing::warn!(
                            provider = %current.provider_id,
                            sandbox_id = %current.sandbox_id,
                            error = %err,
                            "failed to verify durable sandbox termination on dispose; retaining lease and writer ownership"
                        );
                    }
                    Err(_) => {
                        tracing::warn!(
                            provider = %current.provider_id,
                            sandbox_id = %current.sandbox_id,
                            "timed out verifying durable sandbox termination on dispose; retaining lease and writer ownership"
                        );
                    }
                }
            }
            let all_clean = self.leases.read().is_ok_and(|g| g.is_empty())
                && self
                    .pending_durable_creates
                    .read()
                    .is_ok_and(|g| g.is_empty());
            if all_clean {
                if let Ok(mut mounts) = self.session_volume_mounts.write() {
                    mounts.clear();
                }
                if let Ok(mut owners) = self.writable_volume_owners.write() {
                    owners.clear();
                }
                self.session_locks.lock().await.clear();
            } else {
                self.prune_orphan_session_locks().await;
            }
            return destroyed;
        }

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
        if let Ok(mut owners) = self.writable_volume_owners.write() {
            owners.clear();
        }
        self.session_locks.lock().await.clear();
        destroyed
    }

    /// Drain local in-memory leases and locks during graceful Pod shutdown without destroying
    /// remote persistent MicroVMs or external Volumes (RFC 0002 section 5.1 SIGTERM pre-drain).
    pub async fn detach_local_leases_only(&self) -> Vec<SessionSandboxLease> {
        let _mode_guard = self.mode_transition_lock.read().await;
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
        if let Ok(mut owners) = self.writable_volume_owners.write() {
            owners.clear();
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
            let _mode_guard = self.mode_transition_lock.read().await;
            let key = (lease.tenant_id.clone(), lease.session_id.clone());
            let lock = self.session_lock(&key).await;
            let _guard = lock.lock().await;
            let current = self
                .leases
                .read()
                .ok()
                .and_then(|g| g.get(&key).cloned())
                .filter(|cur| {
                    cur.sandbox_id == lease.sandbox_id
                        && cur.state == SandboxState::Running
                        && cur.last_used_at_ms < cutoff
                });
            let Some(current) = current else {
                continue;
            };
            let Ok(provider) = self.resolve_provider(Some(&current.provider_id)) else {
                continue;
            };
            if provider.capabilities().supports_pause_resume {
                if provider.pause_sandbox(&current.sandbox_id).await.is_ok() {
                    if let Ok(mut leases) = self.leases.write() {
                        if let Some(entry) = leases.get_mut(&key) {
                            if entry.sandbox_id == current.sandbox_id {
                                entry.state = SandboxState::Paused;
                            }
                        }
                    }
                    reaped += 1;
                }
            } else if self.persistence_mode() == WorkspacePersistenceMode::DurableVolume {
                if self
                    .terminate_and_verify_durable_lease(&key, &current, &[])
                    .await
                    .is_ok()
                {
                    reaped += 1;
                }
            } else if provider.destroy_sandbox(&current.sandbox_id).await.is_ok() {
                if let Ok(mut leases) = self.leases.write() {
                    if leases
                        .get(&key)
                        .is_some_and(|cur| cur.sandbox_id == current.sandbox_id)
                    {
                        leases.remove(&key);
                    }
                }
                if !self.has_pending_durable_create(&key.0, &key.1) {
                    self.release_unused_writable_volumes_for_session(&key, &[]);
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
        _initial_cfg: &SessionSandboxConfig,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let _mode_guard = self.mode_transition_lock.read().await;
        let cfg = self.config();
        let cfg = &cfg;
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
