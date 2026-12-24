//! CubeSandbox VM Snapshot, Rollback, and Honest Cross-Node Remote Persistence Polling
//! (`POST /sandboxes/{id}/snapshots`, `GET /snapshots`, `DELETE /snapshots/{id}`,
//! `POST /sandboxes/{id}/rollback`, `wait_vm_snapshot_remote_ready`, `wait_pause_remote_ready`).
//!
//! Invariant (RFC 0002 section 3.2 & 3.4):
//! - VM snapshots capture MicroVM memory/rootfs ONLY (`covers_external_volume` is always `false`).
//! - External persistent Volumes NEVER roll back on `POST /sandboxes/{id}/rollback`.
//! - Cross-node durability is reported ONLY when `remoteStatus == "ready"` / `pauseRemoteStatus == "ready"`
//!   on a non-`xfs` shared backend (`cubestor` / `jfs`); local-only (`xfs` / empty status), `failed`,
//!   or timeout always fails closed with [`SandboxProviderError::DurabilityViolation`].

use std::time::Duration;

use agistack_net_guard::read_response_json_strict;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::CubeSandboxProvider;
use crate::cubesandbox_config::CubeVolumeMountDto;
use crate::cubesandbox_http::{
    classify_cube_http_error, map_net_guard_err, prepare_cube_request, read_bounded_err_text,
    MAX_CUBE_JSON_BYTES,
};
use crate::provider::{SandboxInstance, SandboxProviderError, SandboxProviderResult, SandboxState};
use crate::provider_workspace::{
    validate_vm_snapshot_name, RemotePersistenceStatus, VmSnapshotCreateSpec, VmSnapshotInfo,
    VmSnapshotMode, VolumeMountSpec,
};

const SNAPSHOT_OP_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, Deserialize)]
struct CubeSnapshotDto {
    #[serde(rename = "snapshotID", alias = "id")]
    snapshot_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(rename = "sandboxID", default)]
    sandbox_id: Option<String>,
    #[serde(default)]
    mode: Option<String>,
    #[serde(default)]
    backend: Option<String>,
    #[serde(rename = "remoteStatus", default)]
    remote_status: Option<String>,
    #[serde(rename = "volumeMounts", default)]
    volume_mounts: Vec<CubeVolumeMountDto>,
    #[serde(rename = "expiresAtMs", default)]
    expires_at_ms: Option<u64>,
    #[serde(rename = "createdAtMs", default)]
    created_at_ms: Option<u64>,
}

impl From<CubeSnapshotDto> for VmSnapshotInfo {
    fn from(dto: CubeSnapshotDto) -> Self {
        Self {
            snapshot_id: dto.snapshot_id,
            name: dto.name,
            sandbox_id: dto.sandbox_id,
            mode: VmSnapshotMode::parse_wire(dto.mode.as_deref()),
            backend: dto.backend,
            remote_status: RemotePersistenceStatus::parse_wire(dto.remote_status.as_deref()),
            // Invariant: CubeSandbox VM snapshots never cover or roll back external Volumes.
            covers_external_volume: false,
            volume_mounts: dto
                .volume_mounts
                .into_iter()
                .map(VolumeMountSpec::from)
                .collect(),
            expires_at_ms: dto.expires_at_ms,
            created_at_ms: dto.created_at_ms,
        }
    }
}

fn is_missing_route(status: StatusCode, body: &str) -> bool {
    if matches!(
        status,
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::NOT_IMPLEMENTED
    ) {
        return true;
    }
    if status != StatusCode::NOT_FOUND {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    lower.contains("404 page not found") || lower.contains("route not found")
}

impl CubeSandboxProvider {
    pub(super) async fn cube_create_vm_snapshot(
        &self,
        sandbox_id: &str,
        spec: VmSnapshotCreateSpec,
    ) -> SandboxProviderResult<VmSnapshotInfo> {
        if let Some(ref name) = spec.name {
            validate_vm_snapshot_name(name)?;
        }
        let mut payload = Map::new();
        if let Some(name) = spec.name {
            payload.insert("name".into(), Value::String(name));
        }
        if let Some(ttl) = spec.ttl_seconds {
            payload.insert("ttlSeconds".into(), json!(ttl));
        }
        payload.insert("mode".into(), Value::String(spec.mode.as_wire_str().into()));

        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}/snapshots")),
            SNAPSHOT_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .json(&Value::Object(payload))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            if is_missing_route(status, &body) {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!("POST /sandboxes/{{id}}/snapshots unsupported ({status}): {body}"),
                ));
            }
            if status == StatusCode::NOT_FOUND {
                return Err(SandboxProviderError::NotFound(sandbox_id.to_string()));
            }
            if status == StatusCode::CONFLICT {
                return Err(SandboxProviderError::Conflict(format!(
                    "create VM snapshot for sandbox '{sandbox_id}' conflict ({status}): {body}"
                )));
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("POST /sandboxes/{sandbox_id}/snapshots failed"),
                status,
                Some(&body),
            ));
        }

        let dto: CubeSnapshotDto = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        Ok(VmSnapshotInfo::from(dto))
    }

    pub(super) async fn cube_list_vm_snapshots(
        &self,
        sandbox_id: Option<&str>,
        name_filter: Option<&str>,
    ) -> SandboxProviderResult<Vec<VmSnapshotInfo>> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, "/snapshots"),
            SNAPSHOT_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let mut query: Vec<(&str, &str)> = Vec::new();
        if let Some(s) = sandbox_id.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("sandboxID", s));
        }
        if let Some(n) = name_filter.map(str::trim).filter(|s| !s.is_empty()) {
            query.push(("name", n));
        }
        let resp = client
            .get(url)
            .headers(headers)
            .query(&query)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            if is_missing_route(status, &body) {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!("GET /snapshots unsupported ({status}): {body}"),
                ));
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                "GET /snapshots failed",
                status,
                Some(&body),
            ));
        }

        let raw: Value = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        let arr = if raw.is_array() {
            raw
        } else if let Some(v) = raw.get("snapshots").or_else(|| raw.get("items")) {
            v.clone()
        } else {
            Value::Array(Vec::new())
        };
        let dtos: Vec<CubeSnapshotDto> = serde_json::from_value(arr).map_err(|e| {
            SandboxProviderError::Transport(format!("invalid /snapshots payload: {e}"))
        })?;
        Ok(dtos.into_iter().map(VmSnapshotInfo::from).collect())
    }

    pub(super) async fn cube_get_vm_snapshot(
        &self,
        snapshot_id_or_name: &str,
    ) -> SandboxProviderResult<Option<VmSnapshotInfo>> {
        let target = snapshot_id_or_name.trim();
        if target.is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "snapshot_id_or_name must not be empty".into(),
            ));
        }
        let matches = self.cube_list_vm_snapshots(None, Some(target)).await?;
        Ok(matches
            .into_iter()
            .find(|s| s.snapshot_id == target || s.name.as_deref() == Some(target)))
    }

    pub(super) async fn cube_delete_vm_snapshot(
        &self,
        snapshot_id: &str,
    ) -> SandboxProviderResult<()> {
        let target = snapshot_id.trim();
        if target.is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "snapshot_id must not be empty".into(),
            ));
        }
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/snapshots/{target}")),
            SNAPSHOT_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .delete(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = read_bounded_err_text(resp).await;
        if is_missing_route(status, &body) {
            return Err(SandboxProviderError::Unsupported(
                self.provider_id.clone(),
                format!("DELETE /snapshots/{{id}} unsupported ({status}): {body}"),
            ));
        }
        if status == StatusCode::NOT_FOUND {
            return Ok(());
        }
        Err(classify_cube_http_error(
            &self.provider_id,
            &format!("DELETE /snapshots/{target} failed"),
            status,
            Some(&body),
        ))
    }

    pub(super) async fn cube_rollback_vm_snapshot(
        &self,
        sandbox_id: &str,
        snapshot_id: &str,
    ) -> SandboxProviderResult<()> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}/rollback")),
            SNAPSHOT_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .json(&json!({ "snapshotID": snapshot_id }))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let body = read_bounded_err_text(resp).await;
        if is_missing_route(status, &body) {
            return Err(SandboxProviderError::Unsupported(
                self.provider_id.clone(),
                format!("POST /sandboxes/{{id}}/rollback unsupported ({status}): {body}"),
            ));
        }
        if status == StatusCode::NOT_FOUND {
            return Err(SandboxProviderError::NotFound(sandbox_id.to_string()));
        }
        if status == StatusCode::CONFLICT {
            return Err(SandboxProviderError::Conflict(format!(
                "rollback sandbox '{sandbox_id}' to snapshot '{snapshot_id}' conflict ({status}): {body}"
            )));
        }
        Err(classify_cube_http_error(
            &self.provider_id,
            &format!("POST /sandboxes/{sandbox_id}/rollback failed"),
            status,
            Some(&body),
        ))
    }

    pub(super) async fn cube_wait_vm_snapshot_remote_ready(
        &self,
        snapshot_id_or_name: &str,
        timeout: Duration,
        poll_interval: Duration,
    ) -> SandboxProviderResult<VmSnapshotInfo> {
        let deadline = tokio::time::Instant::now() + timeout;
        let step = poll_interval.max(MIN_POLL_INTERVAL);
        loop {
            let Some(info) = self.cube_get_vm_snapshot(snapshot_id_or_name).await? else {
                return Err(SandboxProviderError::NotFound(
                    snapshot_id_or_name.to_string(),
                ));
            };
            let is_xfs = info
                .backend
                .as_deref()
                .is_some_and(|b| b.eq_ignore_ascii_case("xfs"));
            if is_xfs || info.remote_status == RemotePersistenceStatus::LocalOnly {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "VM snapshot '{}' is node-local only (backend={:?}, remoteStatus={:?}) and cannot be reported cross-node durable",
                    info.snapshot_id, info.backend, info.remote_status
                )));
            }
            match info.remote_status {
                RemotePersistenceStatus::Ready => return Ok(info),
                RemotePersistenceStatus::Failed => {
                    return Err(SandboxProviderError::DurabilityViolation(format!(
                        "VM snapshot '{}' remote persistence failed",
                        info.snapshot_id
                    )));
                }
                RemotePersistenceStatus::Unknown => {
                    return Err(SandboxProviderError::DurabilityViolation(format!(
                        "VM snapshot '{}' returned unrecognized remoteStatus",
                        info.snapshot_id
                    )));
                }
                RemotePersistenceStatus::Pending
                | RemotePersistenceStatus::InProgress
                | RemotePersistenceStatus::LocalOnly => {}
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "timed out waiting for VM snapshot '{}' remoteStatus=ready (last={:?})",
                    info.snapshot_id, info.remote_status
                )));
            }
            tokio::time::sleep(step.min(deadline - now)).await;
        }
    }

    pub(super) async fn cube_wait_pause_remote_ready(
        &self,
        sandbox_id: &str,
        timeout: Duration,
        poll_interval: Duration,
    ) -> SandboxProviderResult<SandboxInstance> {
        let deadline = tokio::time::Instant::now() + timeout;
        let step = poll_interval.max(MIN_POLL_INTERVAL);
        loop {
            let Some(mut remote) = self.fetch_remote_sandbox(sandbox_id).await? else {
                return Err(SandboxProviderError::NotFound(sandbox_id.to_string()));
            };
            if matches!(remote.state, SandboxState::Failed | SandboxState::Stopped) {
                return Err(SandboxProviderError::Execution(format!(
                    "sandbox '{sandbox_id}' entered terminal state {:?} while waiting for pause sync",
                    remote.state
                )));
            }
            if remote.state == SandboxState::Paused {
                let is_xfs = remote
                    .backend
                    .as_deref()
                    .is_some_and(|b| b.eq_ignore_ascii_case("xfs"));
                let status = remote
                    .pause_remote_status
                    .unwrap_or(RemotePersistenceStatus::LocalOnly);
                if is_xfs || status == RemotePersistenceStatus::LocalOnly {
                    return Err(SandboxProviderError::DurabilityViolation(format!(
                        "paused sandbox '{sandbox_id}' is node-local only (backend={:?}, pauseRemoteStatus={status:?}) and not confirmed cross-node durable",
                        remote.backend
                    )));
                }
                match status {
                    RemotePersistenceStatus::Ready => {
                        // Preserve locally-known immutable/secret instance fields if this Pod
                        // already tracks the sandbox (`GET /sandboxes/{id}` omits token/workdir).
                        if let Ok(mut guard) = self.instances.write() {
                            if let Some(existing) = guard.get(sandbox_id) {
                                remote.access_token = existing.access_token.clone();
                                remote.workdir = existing.workdir.clone();
                                remote.created_at_ms = existing.created_at_ms;
                                if existing.endpoint.is_some() {
                                    remote.endpoint = existing.endpoint.clone();
                                }
                            }
                            guard.insert(sandbox_id.to_string(), remote.clone());
                        }
                        return Ok(remote);
                    }
                    RemotePersistenceStatus::Failed => {
                        return Err(SandboxProviderError::DurabilityViolation(format!(
                            "paused sandbox '{sandbox_id}' remote persistence failed"
                        )));
                    }
                    RemotePersistenceStatus::Unknown => {
                        return Err(SandboxProviderError::DurabilityViolation(format!(
                            "paused sandbox '{sandbox_id}' reported unrecognized pauseRemoteStatus"
                        )));
                    }
                    RemotePersistenceStatus::Pending
                    | RemotePersistenceStatus::InProgress
                    | RemotePersistenceStatus::LocalOnly => {}
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Err(SandboxProviderError::DurabilityViolation(format!(
                    "timed out waiting for paused sandbox '{sandbox_id}' pauseRemoteStatus=ready (state={:?}, status={:?})",
                    remote.state, remote.pause_remote_status
                )));
            }
            tokio::time::sleep(step.min(deadline - now)).await;
        }
    }
}
