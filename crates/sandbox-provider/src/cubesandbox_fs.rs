//! CubeSandbox `envd` remote filesystem operations (`GET/POST /files`, ConnectRPC `/filesystem.Filesystem/*`)
//! routed strictly through `agistack-net-guard` with bounded response readers.

use std::time::Duration;

use agistack_net_guard::{read_response_bytes_strict, read_response_json_strict};
use agistack_runtime::{SandboxFsEntry, SandboxFsOp, SandboxFsRequest, SandboxFsResult};
use base64::Engine;
use serde_json::{json, Value};

use super::CubeSandboxProvider;
use crate::cubesandbox_http::{
    classify_cube_http_error, is_cube_outage_status, map_net_guard_err, prepare_cube_request,
    read_bounded_err_text, MAX_CUBE_FILE_BYTES, MAX_CUBE_JSON_BYTES,
};
use crate::provider::{SandboxProviderError, SandboxProviderResult};

const FS_OP_TIMEOUT: Duration = Duration::from_secs(30);

impl CubeSandboxProvider {
    pub(super) async fn envd_fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let cfg = self.config();
        let inst = self
            .cached_instance(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let (envd_base, virtual_host) = self.envd_route(&cfg, sandbox_id, None);
        let headers = self.envd_headers(&cfg, &virtual_host, inst.access_token.as_deref())?;
        let path = self.normalize_sandbox_path(&cfg, &req.path);

        match req.op {
            SandboxFsOp::ReadFile => {
                let url = format!("{}/files", envd_base.trim_end_matches('/'));
                let (client, validated_url) =
                    prepare_cube_request(&url, FS_OP_TIMEOUT, MAX_CUBE_FILE_BYTES).await?;
                let resp = client
                    .get(validated_url)
                    .headers(headers)
                    .query(&[
                        ("path", path.as_str()),
                        ("username", cfg.process_user.as_str()),
                    ])
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if resp.status().as_u16() == 404 {
                    return Ok(SandboxFsResult {
                        ok: false,
                        exists: false,
                        error: Some(format!("file not found: {path}")),
                        ..Default::default()
                    });
                }
                if !resp.status().is_success() {
                    let status = resp.status();
                    let err_body = read_bounded_err_text(resp).await;
                    return Err(classify_cube_http_error(
                        &self.provider_id,
                        "envd GET /files failed",
                        status,
                        Some(&err_body),
                    ));
                }
                let bytes = read_response_bytes_strict(resp, MAX_CUBE_FILE_BYTES)
                    .await
                    .map_err(map_net_guard_err)?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: bytes.len() as u64,
                    content_base64: Some(encoded),
                    ..Default::default()
                })
            }
            SandboxFsOp::WriteFile => {
                let raw = req.content_base64.as_deref().unwrap_or("");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                let url = format!("{}/files", envd_base.trim_end_matches('/'));
                let (client, validated_url) =
                    prepare_cube_request(&url, FS_OP_TIMEOUT, MAX_CUBE_JSON_BYTES).await?;
                let resp = client
                    .post(validated_url)
                    .headers(headers)
                    .query(&[
                        ("path", path.as_str()),
                        ("username", cfg.process_user.as_str()),
                    ])
                    .body(bytes.clone())
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let err_body = read_bounded_err_text(resp).await;
                    return Err(classify_cube_http_error(
                        &self.provider_id,
                        "envd POST /files failed",
                        status,
                        Some(&err_body),
                    ));
                }
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: bytes.len() as u64,
                    ..Default::default()
                })
            }
            SandboxFsOp::Stat | SandboxFsOp::Exists => {
                let url = format!(
                    "{}/filesystem.Filesystem/Stat",
                    envd_base.trim_end_matches('/')
                );
                let (client, validated_url) =
                    prepare_cube_request(&url, FS_OP_TIMEOUT, MAX_CUBE_JSON_BYTES).await?;
                let resp = client
                    .post(validated_url)
                    .headers(headers)
                    .json(&json!({ "path": path }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                let status = resp.status();
                if is_cube_outage_status(status) {
                    let err_body = read_bounded_err_text(resp).await;
                    return Err(classify_cube_http_error(
                        &self.provider_id,
                        "envd Stat failed",
                        status,
                        Some(&err_body),
                    ));
                }
                if status.as_u16() == 404 || !status.is_success() {
                    return Ok(SandboxFsResult {
                        ok: true,
                        exists: false,
                        ..Default::default()
                    });
                }
                let val: Value = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
                    .await
                    .unwrap_or(Value::Null);
                let entry = val.get("entry").unwrap_or(&val);
                let is_dir = entry.get("type").and_then(Value::as_str).is_some_and(|t| {
                    t.eq_ignore_ascii_case("dir") || t.eq_ignore_ascii_case("file_type_directory")
                }) || entry.get("isDir").and_then(Value::as_bool).unwrap_or(false);
                let size_bytes = entry.get("size").and_then(Value::as_u64).unwrap_or(0);
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir,
                    size_bytes,
                    ..Default::default()
                })
            }
            SandboxFsOp::ListDir => {
                let url = format!(
                    "{}/filesystem.Filesystem/ListDir",
                    envd_base.trim_end_matches('/')
                );
                let (client, validated_url) =
                    prepare_cube_request(&url, FS_OP_TIMEOUT, MAX_CUBE_JSON_BYTES).await?;
                let resp = client
                    .post(validated_url)
                    .headers(headers)
                    .json(&json!({ "path": path, "depth": if req.recursive { 8 } else { 1 } }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let err_body = read_bounded_err_text(resp).await;
                    return Err(classify_cube_http_error(
                        &self.provider_id,
                        "envd ListDir failed",
                        status,
                        Some(&err_body),
                    ));
                }
                let val: Value = read_response_json_strict(resp, MAX_CUBE_JSON_BYTES)
                    .await
                    .map_err(map_net_guard_err)?;
                let entries = val
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| {
                                let name = e.get("name")?.as_str()?.to_string();
                                let entry_path = e
                                    .get("path")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                                    .unwrap_or_else(|| {
                                        format!("{}/{}", path.trim_end_matches('/'), name)
                                    });
                                let is_dir = e
                                    .get("type")
                                    .and_then(Value::as_str)
                                    .is_some_and(|t| t.to_ascii_lowercase().contains("dir"))
                                    || e.get("isDir").and_then(Value::as_bool).unwrap_or(false);
                                let size_bytes = e.get("size").and_then(Value::as_u64).unwrap_or(0);
                                Some(SandboxFsEntry {
                                    name,
                                    path: entry_path,
                                    is_dir,
                                    size_bytes,
                                    modified_ms: 0,
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: true,
                    entries,
                    ..Default::default()
                })
            }
            SandboxFsOp::Mkdir => {
                let url = format!(
                    "{}/filesystem.Filesystem/MakeDir",
                    envd_base.trim_end_matches('/')
                );
                let (client, validated_url) =
                    prepare_cube_request(&url, FS_OP_TIMEOUT, MAX_CUBE_JSON_BYTES).await?;
                let resp = client
                    .post(validated_url)
                    .headers(headers)
                    .json(&json!({ "path": path }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() {
                    let status = resp.status();
                    let err_body = read_bounded_err_text(resp).await;
                    return Err(classify_cube_http_error(
                        &self.provider_id,
                        "envd MakeDir failed",
                        status,
                        Some(&err_body),
                    ));
                }
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: true,
                    ..Default::default()
                })
            }
            SandboxFsOp::Delete => {
                let url = format!(
                    "{}/filesystem.Filesystem/Remove",
                    envd_base.trim_end_matches('/')
                );
                let (client, validated_url) =
                    prepare_cube_request(&url, FS_OP_TIMEOUT, MAX_CUBE_JSON_BYTES).await?;
                let resp = client
                    .post(validated_url)
                    .headers(headers)
                    .json(&json!({ "path": path }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() && resp.status().as_u16() != 404 {
                    let status = resp.status();
                    let err_body = read_bounded_err_text(resp).await;
                    return Err(classify_cube_http_error(
                        &self.provider_id,
                        "envd Remove failed",
                        status,
                        Some(&err_body),
                    ));
                }
                Ok(SandboxFsResult {
                    ok: true,
                    exists: false,
                    ..Default::default()
                })
            }
        }
    }
}
