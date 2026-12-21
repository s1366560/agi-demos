//! Lifecycle management helpers (`list_leases`, `pause`, `resume`, `destroy`, `destroy_all`,
//! `reap_idle`) for [`crate::SessionSandboxManager`].

use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{SandboxExecRequest, SandboxExecResult};

use crate::provider::{
    now_ms, CloudSandboxProvider, SandboxCreateSpec, SandboxProviderError, SandboxProviderResult,
    SandboxState,
};
use crate::session_fallback::{
    combine_dual_failure_error, is_degradable_error, EphemeralSandboxGuard, SessionSandboxConfig,
    SessionSandboxLease,
};
use crate::session_manager::SessionSandboxManager;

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
        self.session_locks.lock().await.clear();
        destroyed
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
        let ephemeral_session = effective_session
            .unwrap_or_else(|| format!("ephemeral-{}", uuid::Uuid::new_v4().simple()));

        if req
            .provider
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        {
            let provider = self.resolve_provider(req.provider.as_deref())?;
            let spec = Self::build_create_spec(
                tenant_id,
                &ephemeral_session,
                req.template.as_deref(),
                req.allow_network,
                cfg,
                false,
            );
            return Self::exec_ephemeral_on(provider, spec, req).await;
        }

        let primary = self.active_provider();
        let primary_id = primary.provider_id().to_string();
        let fallback = self.resolve_fallback_provider(&primary_id, cfg);

        if self.should_fast_path_fallback(cfg) {
            if let Some(fb) = fallback {
                let spec = Self::build_create_spec(
                    tenant_id,
                    &ephemeral_session,
                    req.template.as_deref(),
                    req.allow_network,
                    cfg,
                    true,
                );
                return Self::exec_ephemeral_on(fb, spec, req).await;
            }
        }

        let primary_spec = Self::build_create_spec(
            tenant_id,
            &ephemeral_session,
            req.template.as_deref(),
            req.allow_network,
            cfg,
            false,
        );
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
                let fb_spec = Self::build_create_spec(
                    tenant_id,
                    &ephemeral_session,
                    req.template.as_deref(),
                    req.allow_network,
                    cfg,
                    true,
                );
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
