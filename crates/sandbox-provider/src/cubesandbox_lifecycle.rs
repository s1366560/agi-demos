//! CubeSandbox authoritative remote state probing, pre-validated resume, and durable
//! post-create volume-mount contract verification with fail-closed cleanup.

use reqwest::StatusCode;
use serde_json::json;

use super::{CubeSandboxProvider, CONTROL_PLANE_TIMEOUT};
use crate::cubesandbox_config::CubeVolumeMountDto;
use crate::cubesandbox_http::{
    classify_cube_http_error, prepare_cube_request, read_bounded_err_text, MAX_CUBE_JSON_BYTES,
};
use crate::provider::{
    now_ms, CloudSandboxProvider, SandboxInstance, SandboxProviderError, SandboxProviderResult,
    SandboxState,
};
use crate::provider_workspace::{verify_durable_volume_mounts_contract, VolumeMountSpec};

impl CubeSandboxProvider {
    /// Merge remote `GET /sandboxes/{id}` snapshot with local-only cached fields
    /// (`access_token`, `created_at_ms`, `workdir`, `endpoint`) while keeping all
    /// remote lifecycle/mount/persistence fields strictly authoritative.
    fn merge_remote_with_cache(
        &self,
        sandbox_id: &str,
        mut remote: SandboxInstance,
    ) -> SandboxInstance {
        if let Some(cached) = self.cached_instance(sandbox_id) {
            remote.access_token = cached.access_token;
            remote.created_at_ms = cached.created_at_ms;
            remote.workdir = cached.workdir;
            if let Some(ep) = cached.endpoint {
                remote.endpoint = Some(ep);
            }
            if !remote.metadata.contains_key("agistack_tenant") {
                remote.tenant_id = cached.tenant_id;
            }
            if !remote.metadata.contains_key("agistack_session") {
                remote.session_id = cached.session_id;
            }
        }
        remote
    }

    pub(super) async fn cube_get_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        match self.fetch_remote_sandbox(sandbox_id).await? {
            Some(remote) => {
                let merged = self.merge_remote_with_cache(sandbox_id, remote);
                if let Ok(mut guard) = self.instances.write() {
                    guard.insert(sandbox_id.to_string(), merged.clone());
                }
                Ok(Some(merged))
            }
            None => {
                if let Ok(mut guard) = self.instances.write() {
                    guard.remove(sandbox_id);
                }
                Ok(None)
            }
        }
    }

    pub(super) async fn cube_resume_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<SandboxInstance> {
        if sandbox_id.trim().is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "sandbox_id must not be empty".into(),
            ));
        }
        // Validate local registration, remote existence, tenant/session identity, and Paused
        // state BEFORE issuing `POST /sandboxes/{id}/resume` so failures never mutate remote state.
        let cached = self
            .cached_instance(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let mut live = self
            .cube_get_sandbox(sandbox_id)
            .await?
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;

        if live.tenant_id != cached.tenant_id
            || (!live.session_id.is_empty()
                && !cached.session_id.is_empty()
                && live.session_id != cached.session_id)
        {
            return Err(SandboxProviderError::Conflict(format!(
                "refusing to resume sandbox '{sandbox_id}': remote tenant/session identity does not match local lease"
            )));
        }
        if live.state != SandboxState::Paused {
            return Err(SandboxProviderError::Conflict(format!(
                "cannot resume sandbox '{sandbox_id}' in state {:?}; expected Paused",
                live.state
            )));
        }

        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (_, virtual_host) = self.envd_route(&cfg, sandbox_id, None);
        let _ = self.envd_headers(&cfg, &virtual_host, live.access_token.as_deref())?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}/resume")),
            CONTROL_PLANE_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .json(&json!({ "timeout": cfg.default_timeout_secs }))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_bounded_err_text(resp).await;
            if status == StatusCode::NOT_FOUND {
                if let Ok(mut guard) = self.instances.write() {
                    guard.remove(sandbox_id);
                }
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("resume sandbox '{sandbox_id}' failed"),
                status,
                Some(&err_body),
            ));
        }

        live.state = SandboxState::Running;
        live.last_used_at_ms = now_ms();
        if let Ok(mut guard) = self.instances.write() {
            guard.insert(sandbox_id.to_string(), live.clone());
        }
        Ok(live)
    }

    /// Clean up a newly created durable sandbox that violated the requested mount contract and
    /// verify remote absence. Returns `DurabilityViolation` ONLY when absence is confirmed;
    /// otherwise returns `Unavailable` so callers keep pending-create reconciliation fail-closed.
    async fn cube_cleanup_noncompliant_sandbox(
        &self,
        sandbox_id: &str,
        violation_reason: String,
    ) -> SandboxProviderError {
        if let Ok(mut guard) = self.instances.write() {
            guard.remove(sandbox_id);
        }
        if let Err(del_err) = self.destroy_sandbox(sandbox_id).await {
            return SandboxProviderError::Unavailable(
                self.provider_id.clone(),
                format!(
                    "durable sandbox '{sandbox_id}' violated mount contract ({violation_reason}) and cleanup DELETE failed ({del_err}); reconciliation required"
                ),
            );
        }
        let absence_confirmed = match self.list_remote_sandboxes().await {
            Ok(remote) => remote.iter().all(|s| s.sandbox_id != sandbox_id),
            Err(SandboxProviderError::Unsupported(_, _)) => {
                matches!(self.fetch_remote_sandbox(sandbox_id).await, Ok(None))
            }
            Err(_) => false,
        };
        if absence_confirmed {
            SandboxProviderError::DurabilityViolation(violation_reason)
        } else {
            SandboxProviderError::Unavailable(
                self.provider_id.clone(),
                format!(
                    "durable sandbox '{sandbox_id}' violated mount contract ({violation_reason}) and could not be confirmed absent after DELETE; reconciliation required"
                ),
            )
        }
    }

    /// Verify actual returned/queried volume mounts satisfy the durable creation contract.
    /// Never fabricates mounts from the request when `require_durable_volume == true`.
    pub(super) async fn cube_verify_and_finalize_created_mounts(
        &self,
        sandbox_id: &str,
        workdir: &str,
        expected_mounts: &[VolumeMountSpec],
        created_mounts: Vec<CubeVolumeMountDto>,
    ) -> SandboxProviderResult<Vec<VolumeMountSpec>> {
        if !created_mounts.is_empty() {
            let actual: Vec<VolumeMountSpec> = created_mounts
                .into_iter()
                .map(VolumeMountSpec::from)
                .collect();
            return match verify_durable_volume_mounts_contract(&actual, expected_mounts, workdir) {
                Ok(verified) => Ok(verified),
                Err(err) => Err(self
                    .cube_cleanup_noncompliant_sandbox(sandbox_id, err.to_string())
                    .await),
            };
        }

        // `POST /sandboxes` 201 omitted `volumeMounts`; probe `GET /sandboxes/{id}` for actual
        // remote confirmation before accepting or failing closed.
        match self.fetch_remote_sandbox(sandbox_id).await {
            Ok(Some(remote)) => {
                if !matches!(remote.state, SandboxState::Running | SandboxState::Starting) {
                    let reason = format!(
                        "durable sandbox '{sandbox_id}' reported abnormal state {:?} during creation verification",
                        remote.state
                    );
                    return Err(self
                        .cube_cleanup_noncompliant_sandbox(sandbox_id, reason)
                        .await);
                }
                match verify_durable_volume_mounts_contract(
                    &remote.volume_mounts,
                    expected_mounts,
                    workdir,
                ) {
                    Ok(verified) => Ok(verified),
                    Err(err) => Err(self
                        .cube_cleanup_noncompliant_sandbox(sandbox_id, err.to_string())
                        .await),
                }
            }
            Ok(None) => {
                let reason = format!(
                    "durable sandbox '{sandbox_id}' omitted volumeMounts on create and was not found on GET /sandboxes/{sandbox_id}"
                );
                Err(self
                    .cube_cleanup_noncompliant_sandbox(sandbox_id, reason)
                    .await)
            }
            Err(probe_err) => {
                let reason = format!(
                    "durable sandbox '{sandbox_id}' omitted volumeMounts on create and confirmation GET failed: {probe_err}"
                );
                let _ = self.destroy_sandbox(sandbox_id).await;
                Err(SandboxProviderError::Unavailable(
                    self.provider_id.clone(),
                    reason,
                ))
            }
        }
    }
}
