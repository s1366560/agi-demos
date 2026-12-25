//! Atomic persistence-mode & provider-reconfiguration barrier for [`SessionSandboxManager`].
//!
//! Coordinates runtime configuration transitions (`/configure`) with in-flight sandbox
//! provisioning (`ensure_session_sandbox`, `exec_ephemeral`, `reconcile_pending_durable_create`,
//! pause/resume/destroy) so mode transitions:
//! 1. Reject switching modes while ANY active lease, unresolved pending durable create intent,
//!    or writable-volume single-writer reservation remains held.
//! 2. Hold an exclusive write barrier (`mode_transition_lock`) across validation, persistence,
//!    and live-state commit so concurrent provisioning can never race between precondition checks
//!    and mode activation.
//! 3. Provide a full snapshot/restore rollback path if any downstream step fails.

use std::sync::Arc;

use tokio::sync::RwLockWriteGuard;

use crate::provider::{CloudSandboxProvider, SandboxProviderError, SandboxProviderResult};
use crate::provider_workspace::WorkspacePersistenceMode;
use crate::session_fallback::{SandboxLifecycleMode, SessionSandboxConfig};
use crate::session_manager::SessionSandboxManager;

/// Snapshot of live [`SessionSandboxManager`] provider/config/mode state for atomic rollback.
#[derive(Clone)]
pub struct RuntimeManagerSnapshot {
    providers: Vec<Arc<dyn CloudSandboxProvider>>,
    active_provider: Arc<dyn CloudSandboxProvider>,
    config: SessionSandboxConfig,
    persistence_mode: WorkspacePersistenceMode,
}

/// Exclusive write guard coordinating runtime mode/provider transitions with session provisioning.
///
/// Lock ordering invariant (deadlock-free total order):
/// `configure_lock` -> `mode_transition_lock` (this guard) -> `session_lock` -> sync `RwLock`s.
pub struct RuntimeTransitionGuard<'a> {
    manager: &'a SessionSandboxManager,
    _write_guard: RwLockWriteGuard<'a, ()>,
}

impl SessionSandboxManager {
    /// Count of unresolved durable create intents currently awaiting reconciliation.
    pub fn pending_durable_create_count(&self) -> usize {
        self.pending_durable_creates
            .read()
            .map(|g| g.len())
            .unwrap_or(0)
    }

    /// Count of writable persistent volumes currently reserved under single-writer ownership.
    pub fn writable_volume_owner_count(&self) -> usize {
        self.writable_volume_owners
            .read()
            .map(|g| g.len())
            .unwrap_or(0)
    }

    /// Acquire the exclusive runtime-transition write barrier, waiting for any in-flight
    /// provisioning/reconciliation calls to finish and blocking new ones until dropped.
    pub async fn lock_runtime_transition(&self) -> RuntimeTransitionGuard<'_> {
        let write_guard = self.mode_transition_lock.write().await;
        RuntimeTransitionGuard {
            manager: self,
            _write_guard: write_guard,
        }
    }

    pub(crate) fn check_mode_transition_blockers(
        &self,
        from: WorkspacePersistenceMode,
        to: WorkspacePersistenceMode,
        conflict_on_ephemeral_upgrade_leases: bool,
    ) -> SandboxProviderResult<()> {
        if from == to {
            return Ok(());
        }
        let active_leases = self.leases.read().map(|g| g.len()).unwrap_or(0);
        if active_leases > 0 {
            let msg = format!(
                "cannot switch persistence_mode from {from:?} to {to:?} while {active_leases} active session lease(s) exist; destroy or detach them first"
            );
            return if to == WorkspacePersistenceMode::DurableVolume
                && !conflict_on_ephemeral_upgrade_leases
            {
                Err(SandboxProviderError::DurabilityViolation(msg))
            } else {
                Err(SandboxProviderError::Conflict(msg))
            };
        }
        let pending_creates = self.pending_durable_create_count();
        if pending_creates > 0 {
            return Err(SandboxProviderError::Conflict(format!(
                "WORKSPACE_RECONCILING: cannot switch persistence_mode from {from:?} to {to:?} while {pending_creates} unresolved durable create intent(s) exist; reconcile or clear them first"
            )));
        }
        let writable_owners = self.writable_volume_owner_count();
        if writable_owners > 0 {
            return Err(SandboxProviderError::Conflict(format!(
                "WORKSPACE_LEASE_HELD: cannot switch persistence_mode from {from:?} to {to:?} while {writable_owners} writable volume reservation(s) remain held; release or reconcile them first"
            )));
        }
        Ok(())
    }
}

impl RuntimeTransitionGuard<'_> {
    pub fn current_mode(&self) -> WorkspacePersistenceMode {
        self.manager.persistence_mode()
    }

    /// Capture a rollback snapshot of the live manager's providers, active provider, config, and mode.
    pub fn snapshot(&self) -> RuntimeManagerSnapshot {
        RuntimeManagerSnapshot {
            providers: self.manager.registry.list(),
            active_provider: self.manager.active_provider(),
            config: self.manager.config(),
            persistence_mode: self.manager.persistence_mode(),
        }
    }

    /// Validate all provider, lifecycle, fallback, and active/pending state invariants
    /// while provisioning is quiescent under the exclusive write barrier.
    pub fn validate(
        &self,
        target_mode: WorkspacePersistenceMode,
        active: &Arc<dyn CloudSandboxProvider>,
        config: &SessionSandboxConfig,
    ) -> SandboxProviderResult<()> {
        if target_mode == WorkspacePersistenceMode::DurableVolume {
            if !active.capabilities().supports_durable_workspace {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "cannot enable DurableVolume mode while active provider '{}' is non-durable",
                    active.provider_id()
                )));
            }
            if config.lifecycle == SandboxLifecycleMode::Ephemeral {
                return Err(SandboxProviderError::DurabilityViolation(
                    "cannot enable DurableVolume mode while SandboxLifecycleMode::Ephemeral is configured; switch to PerSession first".into(),
                ));
            }
            if config.fallback_enabled
                || config
                    .fallback_provider
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
            {
                return Err(SandboxProviderError::DurabilityViolation(
                    "DurableVolume mode forbids automatic fallback degradation".into(),
                ));
            }
        }
        self.manager
            .check_mode_transition_blockers(self.current_mode(), target_mode, true)
    }

    /// Atomically apply validated providers, active provider, config, and persistence mode
    /// under the exclusive write barrier.
    pub fn apply(
        &self,
        providers: Vec<Arc<dyn CloudSandboxProvider>>,
        active: Arc<dyn CloudSandboxProvider>,
        mut config: SessionSandboxConfig,
        target_mode: WorkspacePersistenceMode,
    ) -> SandboxProviderResult<()> {
        self.validate(target_mode, &active, &config)?;
        if target_mode == WorkspacePersistenceMode::DurableVolume {
            config.fallback_enabled = false;
            config.fallback_provider = None;
        }
        let mut mode_guard = self.manager.persistence_mode.write().map_err(|_| {
            SandboxProviderError::Execution("persistence_mode lock poisoned".into())
        })?;
        self.manager.registry.replace_all(providers);
        self.manager.registry.register(Arc::clone(&active));
        if let Ok(mut guard) = self.manager.active_provider.write() {
            *guard = active;
        }
        if let Ok(mut guard) = self.manager.config.write() {
            *guard = config;
        }
        *mode_guard = target_mode;
        drop(mode_guard);
        self.manager.reset_circuit();
        Ok(())
    }

    /// Unconditionally restore a previously captured live manager snapshot on rollback.
    pub fn restore(&self, snapshot: RuntimeManagerSnapshot) {
        if let Ok(mut mode_guard) = self.manager.persistence_mode.write() {
            self.manager.registry.replace_all(snapshot.providers);
            self.manager
                .registry
                .register(Arc::clone(&snapshot.active_provider));
            if let Ok(mut guard) = self.manager.active_provider.write() {
                *guard = snapshot.active_provider;
            }
            if let Ok(mut guard) = self.manager.config.write() {
                *guard = snapshot.config;
            }
            *mode_guard = snapshot.persistence_mode;
        }
        self.manager.reset_circuit();
    }
}
