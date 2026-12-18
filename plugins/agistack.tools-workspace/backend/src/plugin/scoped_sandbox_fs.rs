//! Remote cloud sandbox filesystem tool execution over `ScopedHostApi::sandbox_fs`.
//!
//! When an isolated cloud sandbox provider (e.g. CubeSandbox MicroVM or hardened per-session Docker)
//! is active for a session, workspace file tools (`read`, `write`, `edit`, `list`, `glob`, `grep`)
//! execute directly inside that sandbox without touching the cloud host filesystem.

use agistack_plugin_sdk::native::{
    PrincipalContext, RuntimeError, RuntimeResult, SandboxFsOp, SandboxFsRequest, ScopedHostApi,
};
use base64::Engine;
use serde_json::{json, Value};

pub(crate) fn is_remote_fs_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "read" | "write" | "edit" | "list" | "glob" | "grep"
    )
}

pub(crate) async fn invoke_remote_fs_tool(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    session_id: Option<&str>,
    tool_name: &str,
    args: &Value,
) -> RuntimeResult<String> {
    let sid = session_id.map(str::to_string);
    match tool_name {
        "read" => {
            let path = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("read requires 'path'".into()))?;
            let res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::ReadFile,
                        path: path.to_string(),
                        session_id: sid,
                        sandbox_id: None,
                        provider: None,
                        content_base64: None,
                        recursive: false,
                    },
                )
                .await?;
            if !res.ok || !res.exists {
                return Err(RuntimeError::Other(
                    res.error
                        .unwrap_or_else(|| format!("file not found in sandbox: {path}")),
                ));
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(res.content_base64.as_deref().unwrap_or(""))
                .map_err(|e| RuntimeError::Other(format!("invalid sandbox file encoding: {e}")))?;
            let content = String::from_utf8_lossy(&bytes).into_owned();
            let offset = args
                .get("offset")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .max(1) as usize;
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(2000) as usize;
            let lines: Vec<String> = content
                .lines()
                .enumerate()
                .skip(offset.saturating_sub(1))
                .take(limit)
                .map(|(i, line)| format!("{:>5} | {line}", i + 1))
                .collect();
            Ok(lines.join("\n"))
        }
        "write" => {
            let path = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("write requires 'path'".into()))?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("write requires 'content'".into()))?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(content.as_bytes());
            let res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::WriteFile,
                        path: path.to_string(),
                        session_id: sid,
                        sandbox_id: None,
                        provider: None,
                        content_base64: Some(encoded),
                        recursive: false,
                    },
                )
                .await?;
            Ok(json!({
                "ok": res.ok,
                "path": path,
                "bytes_written": res.size_bytes,
                "sandbox": true
            })
            .to_string())
        }
        "edit" => {
            let path = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("edit requires 'path'".into()))?;
            let old_text = args
                .get("old_string")
                .or_else(|| args.get("old_text"))
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("edit requires 'old_string'".into()))?;
            let new_text = args
                .get("new_string")
                .or_else(|| args.get("new_text"))
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("edit requires 'new_string'".into()))?;
            let replace_all = args
                .get("replace_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let read_res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::ReadFile,
                        path: path.to_string(),
                        session_id: sid.clone(),
                        sandbox_id: None,
                        provider: None,
                        content_base64: None,
                        recursive: false,
                    },
                )
                .await?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(read_res.content_base64.as_deref().unwrap_or(""))
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            let original = String::from_utf8_lossy(&bytes).into_owned();
            if !original.contains(old_text) {
                return Err(RuntimeError::Other(format!(
                    "old_string not found in sandbox file '{path}'"
                )));
            }
            let updated = if replace_all {
                original.replace(old_text, new_text)
            } else {
                original.replacen(old_text, new_text, 1)
            };
            let encoded = base64::engine::general_purpose::STANDARD.encode(updated.as_bytes());
            let write_res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::WriteFile,
                        path: path.to_string(),
                        session_id: sid,
                        sandbox_id: None,
                        provider: None,
                        content_base64: Some(encoded),
                        recursive: false,
                    },
                )
                .await?;
            Ok(json!({
                "ok": write_res.ok,
                "path": path,
                "bytes_written": write_res.size_bytes,
                "sandbox": true
            })
            .to_string())
        }
        "list" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
            let res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::ListDir,
                        path: path.to_string(),
                        session_id: sid,
                        sandbox_id: None,
                        provider: None,
                        content_base64: None,
                        recursive: false,
                    },
                )
                .await?;
            let formatted: Vec<String> = res
                .entries
                .iter()
                .map(|e| {
                    if e.is_dir {
                        format!("{}/", e.name)
                    } else {
                        e.name.clone()
                    }
                })
                .collect();
            Ok(formatted.join("\n"))
        }
        "glob" => {
            let pattern = args.get("pattern").and_then(Value::as_str).unwrap_or("*");
            let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
            let res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::ListDir,
                        path: path.to_string(),
                        session_id: sid,
                        sandbox_id: None,
                        provider: None,
                        content_base64: None,
                        recursive: true,
                    },
                )
                .await?;
            let needle = pattern.trim_start_matches("**/").trim_start_matches('*');
            let matched: Vec<String> = res
                .entries
                .into_iter()
                .filter(|e| !e.is_dir && (needle.is_empty() || e.path.contains(needle)))
                .map(|e| e.path)
                .collect();
            Ok(matched.join("\n"))
        }
        "grep" => {
            let pattern = args
                .get("pattern")
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("grep requires 'pattern'".into()))?;
            let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
            let res = host
                .sandbox_fs(
                    principal,
                    SandboxFsRequest {
                        op: SandboxFsOp::ListDir,
                        path: path.to_string(),
                        session_id: sid.clone(),
                        sandbox_id: None,
                        provider: None,
                        content_base64: None,
                        recursive: true,
                    },
                )
                .await?;
            let mut hits = Vec::new();
            for entry in res.entries.into_iter().filter(|e| !e.is_dir).take(128) {
                if let Ok(file_res) = host
                    .sandbox_fs(
                        principal,
                        SandboxFsRequest {
                            op: SandboxFsOp::ReadFile,
                            path: entry.path.clone(),
                            session_id: sid.clone(),
                            sandbox_id: None,
                            provider: None,
                            content_base64: None,
                            recursive: false,
                        },
                    )
                    .await
                {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD
                        .decode(file_res.content_base64.as_deref().unwrap_or(""))
                    {
                        let text = String::from_utf8_lossy(&bytes);
                        for (idx, line) in text.lines().enumerate() {
                            if line.contains(pattern) {
                                hits.push(format!("{}:{}:{}", entry.path, idx + 1, line));
                                if hits.len() >= 200 {
                                    return Ok(hits.join("\n"));
                                }
                            }
                        }
                    }
                }
            }
            Ok(hits.join("\n"))
        }
        other => Err(RuntimeError::Other(format!(
            "unsupported remote sandbox fs tool '{other}'"
        ))),
    }
}
