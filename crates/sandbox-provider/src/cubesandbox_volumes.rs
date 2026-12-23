//! CubeSandbox persistent external Volume REST wire protocol (`>= 0.6.0` CRUD,
//! `>= 0.8.0` `/v2/volumes` `private_data` with no v1 fallback, `>= 0.9.0` hot-attach &
//! content-url presign) routed strictly through `agistack-net-guard`.

use std::time::Duration;

use agistack_net_guard::read_response_json_strict;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::CubeSandboxProvider;
use crate::cubesandbox_http::{
    classify_cube_http_error, map_net_guard_err, prepare_cube_request, read_bounded_err_text,
    MAX_CUBE_JSON_BYTES,
};
use crate::provider::{SandboxProviderError, SandboxProviderResult};
use crate::provider_workspace::{
    validate_volume_id, validate_volume_mount_path, validate_volume_private_data, VolumeAttachSpec,
    VolumeContentUrl, VolumeContentUrlSpec, VolumeCreateSpec, VolumeInfo, VolumeMountSpec,
};

const VOLUME_OP_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Deserialize)]
struct CubeVolumeDto {
    #[serde(rename = "volumeID", alias = "id")]
    volume_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    driver: Option<String>,
    #[serde(default)]
    token: Option<String>,
}

impl From<CubeVolumeDto> for VolumeInfo {
    fn from(dto: CubeVolumeDto) -> Self {
        let name = dto.name.unwrap_or_else(|| dto.volume_id.clone());
        Self {
            volume_id: dto.volume_id,
            name,
            driver: dto.driver,
            token: dto.token,
        }
    }
}

#[derive(Debug, Deserialize)]
struct CubeContentUrlDto {
    url: String,
    #[serde(rename = "expiresAtMs", alias = "expires_at_ms", default)]
    expires_at_ms: Option<u64>,
}

fn is_missing_route_404(status: StatusCode, body: &str) -> bool {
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
    pub(super) async fn cube_create_volume(
        &self,
        spec: VolumeCreateSpec,
    ) -> SandboxProviderResult<VolumeInfo> {
        validate_volume_id(&spec.name)?;
        let use_v2 = spec.private_data.is_some();
        if let Some(ref pd) = spec.private_data {
            validate_volume_private_data(pd)?;
        }

        let mut payload = Map::new();
        payload.insert("name".into(), Value::String(spec.name));
        if let Some(driver) = spec
            .driver
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
        {
            payload.insert("driver".into(), Value::String(driver));
        }
        if let Some(pd) = spec.private_data {
            payload.insert("private_data".into(), Value::String(pd));
        }

        // CRITICAL: `private_data` MUST strictly hit `/v2/volumes` (>= 0.8.0) and NEVER fall back to `/volumes`.
        let endpoint = if use_v2 { "/v2/volumes" } else { "/volumes" };
        let min_ver = if use_v2 { ">= 0.8.0" } else { ">= 0.6.0" };
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, endpoint),
            VOLUME_OP_TIMEOUT,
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
            if matches!(
                status,
                StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED
            ) {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!("POST {endpoint} requires CubeSandbox {min_ver} ({status}): {body}"),
                ));
            }
            if status == StatusCode::CONFLICT {
                return Err(SandboxProviderError::Conflict(format!(
                    "POST {endpoint} conflict ({status}): {body}"
                )));
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("POST {endpoint} failed"),
                status,
                Some(&body),
            ));
        }

        let dto: CubeVolumeDto = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        Ok(VolumeInfo::from(dto))
    }

    pub(super) async fn cube_get_volume(
        &self,
        volume_id: &str,
    ) -> SandboxProviderResult<Option<VolumeInfo>> {
        validate_volume_id(volume_id)?;
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/volumes/{volume_id}")),
            VOLUME_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            if is_missing_route_404(status, &body) {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!("GET /volumes/{{id}} requires CubeSandbox >= 0.6.0 ({status}): {body}"),
                ));
            }
            if status == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("GET /volumes/{volume_id} failed"),
                status,
                Some(&body),
            ));
        }

        let dto: CubeVolumeDto = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        Ok(Some(VolumeInfo::from(dto)))
    }

    pub(super) async fn cube_list_volumes(&self) -> SandboxProviderResult<Vec<VolumeInfo>> {
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, "/volumes"),
            VOLUME_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .get(url)
            .headers(headers)
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            if matches!(
                status,
                StatusCode::NOT_FOUND
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED
            ) {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!("GET /volumes requires CubeSandbox >= 0.6.0 ({status}): {body}"),
                ));
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                "GET /volumes failed",
                status,
                Some(&body),
            ));
        }

        let raw: Value = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        let arr = if raw.is_array() {
            raw
        } else if let Some(v) = raw.get("volumes").or_else(|| raw.get("items")) {
            v.clone()
        } else {
            Value::Array(Vec::new())
        };
        let dtos: Vec<CubeVolumeDto> = serde_json::from_value(arr).map_err(|e| {
            SandboxProviderError::Transport(format!("invalid /volumes payload: {e}"))
        })?;
        Ok(dtos.into_iter().map(VolumeInfo::from).collect())
    }

    pub(super) async fn cube_delete_volume(&self, volume_id: &str) -> SandboxProviderResult<()> {
        validate_volume_id(volume_id)?;
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/volumes/{volume_id}")),
            VOLUME_OP_TIMEOUT,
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
        if is_missing_route_404(status, &body) {
            return Err(SandboxProviderError::Unsupported(
                self.provider_id.clone(),
                format!("DELETE /volumes/{{id}} requires CubeSandbox >= 0.6.0 ({status}): {body}"),
            ));
        }
        match status {
            StatusCode::CONFLICT => Err(SandboxProviderError::VolumeInUse(volume_id.to_string())),
            StatusCode::NOT_FOUND => {
                Err(SandboxProviderError::VolumeNotFound(volume_id.to_string()))
            }
            _ => Err(classify_cube_http_error(
                &self.provider_id,
                &format!("DELETE /volumes/{volume_id} failed"),
                status,
                Some(&body),
            )),
        }
    }

    pub(super) async fn cube_attach_volume(
        &self,
        sandbox_id: &str,
        spec: VolumeAttachSpec,
    ) -> SandboxProviderResult<()> {
        validate_volume_id(&spec.volume_id)?;
        let mount_path = validate_volume_mount_path(&spec.mount_path)?;
        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/sandboxes/{sandbox_id}/volumes")),
            VOLUME_OP_TIMEOUT,
            MAX_CUBE_JSON_BYTES,
        )
        .await?;
        let resp = client
            .post(url)
            .headers(headers)
            .json(&json!({
                "volumeID": spec.volume_id,
                "path": mount_path,
                "readOnly": spec.read_only,
            }))
            .send()
            .await
            .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;

        let status = resp.status();
        if !status.is_success() {
            let body = read_bounded_err_text(resp).await;
            if is_missing_route_404(status, &body) {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!(
                        "POST /sandboxes/{{id}}/volumes hot-attach requires CubeSandbox >= 0.9.0 ({status}): {body}"
                    ),
                ));
            }
            if status == StatusCode::NOT_FOUND {
                return Err(SandboxProviderError::NotFound(sandbox_id.to_string()));
            }
            if status == StatusCode::CONFLICT {
                return Err(SandboxProviderError::Conflict(format!(
                    "attach volume '{}' to sandbox '{sandbox_id}' conflict ({status}): {body}",
                    spec.volume_id
                )));
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("POST /sandboxes/{sandbox_id}/volumes failed"),
                status,
                Some(&body),
            ));
        }

        let mount = VolumeMountSpec {
            volume_id: spec.volume_id,
            mount_path,
            read_only: spec.read_only,
        };
        if let Ok(mut guard) = self.instances.write() {
            if let Some(inst) = guard.get_mut(sandbox_id) {
                if !inst.volume_mounts.iter().any(|m| m == &mount) {
                    inst.volume_mounts.push(mount);
                }
            }
        }
        Ok(())
    }

    pub(super) async fn cube_get_volume_content_url(
        &self,
        volume_id: &str,
        spec: VolumeContentUrlSpec,
    ) -> SandboxProviderResult<VolumeContentUrl> {
        validate_volume_id(volume_id)?;
        let mut payload = Map::new();
        if let Some(p) = spec
            .path
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            payload.insert("path".into(), Value::String(p));
        }
        if let Some(p) = spec
            .prefix
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            payload.insert("prefix".into(), Value::String(p));
        }
        if payload.is_empty() {
            return Err(SandboxProviderError::InvalidConfig(
                "content-url request requires non-empty path or prefix".into(),
            ));
        }

        let cfg = self.config();
        let headers = self.control_headers(&cfg)?;
        let (client, url) = prepare_cube_request(
            &self.api_url(&cfg, &format!("/volumes/{volume_id}/content-url")),
            VOLUME_OP_TIMEOUT,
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
            let lower = body.to_ascii_lowercase();
            let presign_unimplemented = status == StatusCode::INTERNAL_SERVER_ERROR
                && (lower.contains("presign")
                    || lower.contains("not implemented")
                    || lower.contains("unsupported"));
            if is_missing_route_404(status, &body) || presign_unimplemented {
                return Err(SandboxProviderError::Unsupported(
                    self.provider_id.clone(),
                    format!(
                        "POST /volumes/{volume_id}/content-url unsupported (requires CubeSandbox >= 0.9.0 and driver presign hook; juicefs does not implement presign) ({status}): {body}"
                    ),
                ));
            }
            if status == StatusCode::NOT_FOUND {
                return Err(SandboxProviderError::VolumeNotFound(volume_id.to_string()));
            }
            return Err(classify_cube_http_error(
                &self.provider_id,
                &format!("POST /volumes/{volume_id}/content-url failed"),
                status,
                Some(&body),
            ));
        }

        let dto: CubeContentUrlDto = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
            .await
            .map_err(map_net_guard_err)?;
        Ok(VolumeContentUrl {
            url: dto.url,
            expires_at_ms: dto.expires_at_ms,
        })
    }
}
