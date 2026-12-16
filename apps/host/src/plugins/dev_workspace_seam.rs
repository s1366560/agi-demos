//! Thin Host capability seam (`host.dev_workspace.op`) exposing confined
//! workspace file listing, Git worktree management, and PTY terminal sessions
//! to the portable `agistack.dev-workspace` `wasm_module` plugin.

use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_harness::{list_workspace_files_multi, TerminalManager, WorktreeService};
use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use agistack_workspace_policy::dev_workspace_fs::validate_workspace_root_allowed;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_DEV_WORKSPACE_OP: &str = "host.dev_workspace.op";

fn canonicalize_or_keep(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn root_label(path: &Path) -> String {
    path.file_name()
        .and_then(|s| s.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

pub(crate) fn register_host_dev_workspace_seam(
    manager: &Arc<PluginManager>,
    initial_root: PathBuf,
) {
    let root = canonicalize_or_keep(&initial_root);
    let roots = Arc::new(RwLock::new(vec![root.clone()]));
    let terminals = Arc::new(TerminalManager::new(root));

    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_DEV_WORKSPACE_OP,
        Arc::new(move |env| {
            let roots = Arc::clone(&roots);
            let terminals = Arc::clone(&terminals);
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "snapshot" => {
                        let current = roots.read().map(|g| g.clone()).unwrap_or_default();
                        let primary = current.first().cloned().unwrap_or_default();
                        Ok(json!({
                            "root": primary.to_string_lossy(),
                            "roots": current.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
                        }))
                    }
                    "changes" => Ok(json!({ "changes": [] })),
                    "revert" => Err(RuntimeError::Other(
                        "conflict: revert requires an active review snapshot".into(),
                    )),
                    "route" => {
                        let method = env
                            .payload
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("GET");
                        let path = env
                            .payload
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let body = env.payload.get("body").cloned().unwrap_or_else(|| json!({}));
                        let query = env
                            .payload
                            .get("query")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        let current = roots.read().map(|g| g.clone()).unwrap_or_default();
                        let primary = current.first().cloned().unwrap_or_default();

                        match (method, path) {
                            ("GET", "/workspace") => {
                                let folders: Vec<Value> = current
                                    .iter()
                                    .enumerate()
                                    .map(|(i, p)| {
                                        json!({
                                            "path": p.to_string_lossy(),
                                            "name": root_label(p),
                                            "is_primary": i == 0,
                                        })
                                    })
                                    .collect();
                                Ok(json!({
                                    "root": primary.to_string_lossy(),
                                    "folders": folders,
                                }))
                            }
                            ("POST", "/workspace/switch") => {
                                let raw = body
                                    .get("path")
                                    .or_else(|| body.get("root"))
                                    .and_then(Value::as_str)
                                    .ok_or_else(|| {
                                        RuntimeError::Other("missing workspace path".into())
                                    })?;
                                let candidate = PathBuf::from(raw.trim());
                                if !candidate.is_dir() {
                                    return Err(RuntimeError::Other(format!(
                                        "workspace directory does not exist: {raw}"
                                    )));
                                }
                                let canon = candidate
                                    .canonicalize()
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                validate_workspace_root_allowed(&canon)
                                    .map_err(|e| RuntimeError::Other(format!("denied: {e}")))?;
                                if let Ok(mut guard) = roots.write() {
                                    *guard = vec![canon.clone()];
                                }
                                terminals.set_workspace_roots(vec![canon.clone()]);
                                Ok(json!({
                                    "root": canon.to_string_lossy(),
                                    "roots": [canon.to_string_lossy()],
                                }))
                            }
                            ("POST", "/workspace/reload") => Ok(json!({
                                "root": primary.to_string_lossy(),
                                "roots": current.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
                            })),
                            ("GET", "/files") => {
                                let q = query
                                    .get("q")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let limit = query
                                    .get("limit")
                                    .and_then(Value::as_str)
                                    .and_then(|s| s.parse::<usize>().ok())
                                    .unwrap_or(200);
                                let labeled: Vec<(String, PathBuf)> = current
                                    .iter()
                                    .map(|p| (root_label(p), p.clone()))
                                    .collect();
                                let files = list_workspace_files_multi(&labeled, q, limit);
                                let items: Vec<Value> = files
                                    .into_iter()
                                    .map(|f| {
                                        json!({
                                            "path": f.path,
                                            "is_dir": f.is_dir,
                                            "size_bytes": f.size_bytes,
                                            "folder_name": f.folder_name,
                                            "folder_root": f.folder_root,
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "files": items }))
                            }
                            ("GET", "/worktrees") => {
                                let list = WorktreeService::new(primary)
                                    .list()
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                let items: Vec<Value> = list
                                    .into_iter()
                                    .map(|w| {
                                        json!({
                                            "path": w.path,
                                            "head": w.head,
                                            "branch": w.branch,
                                            "bare": w.bare,
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "worktrees": items }))
                            }
                            ("POST", "/worktrees") => {
                                let branch = body
                                    .get("branch")
                                    .and_then(Value::as_str)
                                    .unwrap_or("main");
                                let name = body
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .ok_or_else(|| {
                                        RuntimeError::Other("missing worktree name".into())
                                    })?;
                                let created = WorktreeService::new(primary)
                                    .create(branch, name)
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                Ok(json!({
                                    "path": created.path,
                                    "head": created.head,
                                    "branch": created.branch,
                                    "bare": created.bare,
                                }))
                            }
                            ("DELETE", "/worktrees") => {
                                let target = body
                                    .get("path")
                                    .and_then(Value::as_str)
                                    .ok_or_else(|| {
                                        RuntimeError::Other("missing worktree path".into())
                                    })?;
                                WorktreeService::new(primary)
                                    .remove(target)
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                Ok(json!({ "removed": true }))
                            }
                            ("GET", "/terminals") => {
                                let items: Vec<Value> = terminals
                                    .list()
                                    .into_iter()
                                    .map(|t| {
                                        json!({
                                            "terminal_id": t.terminal_id,
                                            "cwd": t.cwd,
                                            "shell": t.shell,
                                            "cols": t.cols,
                                            "rows": t.rows,
                                            "created_at_ms": t.created_at_ms,
                                            "alive": t.alive,
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "terminals": items }))
                            }
                            ("POST", "/terminals") => {
                                let cwd = body.get("cwd").and_then(Value::as_str);
                                let cols = body
                                    .get("cols")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(80) as u16;
                                let rows = body
                                    .get("rows")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(24) as u16;
                                let t = terminals
                                    .spawn(cwd, cols, rows)
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                Ok(json!({
                                    "terminal_id": t.terminal_id,
                                    "cwd": t.cwd,
                                    "shell": t.shell,
                                    "cols": t.cols,
                                    "rows": t.rows,
                                    "created_at_ms": t.created_at_ms,
                                    "alive": t.alive,
                                }))
                            }
                            ("DELETE", p) if p.starts_with("/terminals/") => {
                                let id = p.trim_start_matches("/terminals/");
                                let closed = terminals.close(id);
                                Ok(json!({ "closed": closed }))
                            }
                            _ => Err(RuntimeError::Other(format!(
                                "not found: {method} {path}"
                            ))),
                        }
                    }
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.dev_workspace.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
