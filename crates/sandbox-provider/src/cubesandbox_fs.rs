//! CubeSandbox `envd` remote filesystem operations (`GET/POST /files`, ConnectRPC `/filesystem.Filesystem/*`).

use agistack_runtime::{SandboxFsEntry, SandboxFsOp, SandboxFsRequest, SandboxFsResult};
use base64::Engine;
use serde_json::{json, Value};

use super::CubeSandboxProvider;
use crate::provider::{SandboxProviderError, SandboxProviderResult};

impl CubeSandboxProvider {
    pub(super) async fn envd_fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let inst = self
            .cached_instance(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        let (envd_base, virtual_host) = self.envd_route(sandbox_id, None);
        let headers = self.envd_headers(&virtual_host, inst.access_token.as_deref())?;
        let path = self.normalize_sandbox_path(&req.path);

        match req.op {
            SandboxFsOp::ReadFile => {
                let url = format!("{}/files", envd_base.trim_end_matches('/'));
                let resp = self
                    .http
                    .get(&url)
                    .headers(headers)
                    .query(&[
                        ("path", path.as_str()),
                        ("username", &self.config.process_user),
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
                    return Err(SandboxProviderError::Execution(format!(
                        "envd GET /files failed ({})",
                        resp.status()
                    )));
                }
                let bytes = resp
                    .bytes()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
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
                let resp = self
                    .http
                    .post(&url)
                    .headers(headers)
                    .query(&[
                        ("path", path.as_str()),
                        ("username", &self.config.process_user),
                    ])
                    .body(bytes.clone())
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() {
                    return Err(SandboxProviderError::Execution(format!(
                        "envd POST /files failed ({})",
                        resp.status()
                    )));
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
                let resp = self
                    .http
                    .post(&url)
                    .headers(headers)
                    .json(&json!({ "path": path }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if resp.status().as_u16() == 404 || !resp.status().is_success() {
                    return Ok(SandboxFsResult {
                        ok: true,
                        exists: false,
                        ..Default::default()
                    });
                }
                let val: Value = resp.json().await.unwrap_or(Value::Null);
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
                let resp = self
                    .http
                    .post(&url)
                    .headers(headers)
                    .json(&json!({ "path": path, "depth": if req.recursive { 8 } else { 1 } }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() {
                    return Err(SandboxProviderError::Execution(format!(
                        "envd ListDir failed ({})",
                        resp.status()
                    )));
                }
                let val: Value = resp
                    .json()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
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
                let resp = self
                    .http
                    .post(&url)
                    .headers(headers)
                    .json(&json!({ "path": path }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() {
                    return Err(SandboxProviderError::Execution(format!(
                        "envd MakeDir failed ({})",
                        resp.status()
                    )));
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
                let resp = self
                    .http
                    .post(&url)
                    .headers(headers)
                    .json(&json!({ "path": path }))
                    .send()
                    .await
                    .map_err(|e| SandboxProviderError::Transport(e.to_string()))?;
                if !resp.status().is_success() && resp.status().as_u16() != 404 {
                    return Err(SandboxProviderError::Execution(format!(
                        "envd Remove failed ({})",
                        resp.status()
                    )));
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
