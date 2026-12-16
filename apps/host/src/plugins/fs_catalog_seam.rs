//! Thin read-only confined filesystem seam (`host.fs.catalog`) exposing
//! path-validated workspace/plugin directory listing and file reads to
//! portable `wasm_module` catalog plugins (`agistack.skills-rules`,
//! `agistack.workflows`).

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_FS_CATALOG: &str = "host.fs.catalog";
const MAX_LIST_FILES: usize = 500;
const MAX_READ_BYTES: usize = 256 * 1024;
const SKIP_DIRS: &[&str] = &[".git", "node_modules", "target", ".next", "dist"];

fn canonical_root(raw: &str) -> Result<PathBuf, RuntimeError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(RuntimeError::Other("root path must not be empty".into()));
    }
    let p = Path::new(trimmed);
    std::fs::canonicalize(p)
        .map_err(|e| RuntimeError::Other(format!("invalid catalog root '{trimmed}': {e}")))
}

fn collect_files(
    root: &Path,
    dir: &Path,
    depth: usize,
    max_depth: usize,
    extensions: &[String],
    out: &mut Vec<Value>,
) {
    if depth > max_depth || out.len() >= MAX_LIST_FILES {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_LIST_FILES {
            break;
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if meta.is_dir() {
            if SKIP_DIRS.contains(&name_str.as_ref()) {
                continue;
            }
            collect_files(root, &path, depth + 1, max_depth, extensions, out);
        } else if meta.is_file() {
            if !extensions.is_empty() {
                let matches = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| extensions.iter().any(|x| x.eq_ignore_ascii_case(ext)));
                if !matches {
                    continue;
                }
            }
            if let Ok(rel) = path.strip_prefix(root) {
                out.push(json!({
                    "root": root.to_string_lossy(),
                    "rel_path": rel.to_string_lossy().replace('\\', "/"),
                    "size_bytes": meta.len(),
                }));
            }
        }
    }
}

fn read_confined_file(
    root_raw: &str,
    rel_raw: &str,
    max_bytes: usize,
) -> Result<String, RuntimeError> {
    let root = canonical_root(root_raw)?;
    let rel = Path::new(rel_raw);
    if rel.is_absolute()
        || rel.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(RuntimeError::PermissionDenied {
            plugin: "host".into(),
            capability: TOPIC_HOST_FS_CATALOG.into(),
            reason: format!("path traversal denied: '{rel_raw}'"),
        });
    }
    let candidate = root.join(rel);
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|e| RuntimeError::Other(format!("file not found '{rel_raw}': {e}")))?;
    if !canonical.starts_with(&root) {
        return Err(RuntimeError::PermissionDenied {
            plugin: "host".into(),
            capability: TOPIC_HOST_FS_CATALOG.into(),
            reason: format!("symlink escape denied: '{rel_raw}'"),
        });
    }
    let bytes = std::fs::read(&canonical)
        .map_err(|e| RuntimeError::Other(format!("failed to read '{rel_raw}': {e}")))?;
    let limit = max_bytes.clamp(1, MAX_READ_BYTES);
    let slice = if bytes.len() > limit {
        &bytes[..limit]
    } else {
        &bytes[..]
    };
    Ok(String::from_utf8_lossy(slice).into_owned())
}

pub(crate) fn register_host_fs_catalog_seam(
    manager: &Arc<PluginManager>,
    default_workspace_root: PathBuf,
) {
    let default_root = default_workspace_root
        .canonicalize()
        .unwrap_or_else(|_| default_workspace_root.clone());
    let effects = manager.kernel().context().effects();

    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_FS_CATALOG,
        Arc::new(move |env| {
            let root_fallback = default_root.clone();
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "default_root" => Ok(json!({
                        "root": root_fallback.to_string_lossy(),
                    })),
                    "list_files" => {
                        let roots: Vec<String> = env
                            .payload
                            .get("roots")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect()
                            })
                            .unwrap_or_else(|| vec![root_fallback.to_string_lossy().into_owned()]);
                        let max_depth = env
                            .payload
                            .get("max_depth")
                            .and_then(Value::as_u64)
                            .map(|v| v as usize)
                            .unwrap_or(4)
                            .clamp(1, 6);
                        let extensions: Vec<String> = env
                            .payload
                            .get("extensions")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let mut out = Vec::new();
                        for r in roots {
                            if let Ok(canon) = canonical_root(&r) {
                                collect_files(&canon, &canon, 0, max_depth, &extensions, &mut out);
                            }
                        }
                        Ok(json!({ "files": out }))
                    }
                    "read_file" => {
                        let root_str = env
                            .payload
                            .get("root")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let rel_str = env
                            .payload
                            .get("rel_path")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let max_bytes = env
                            .payload
                            .get("max_bytes")
                            .and_then(Value::as_u64)
                            .map(|v| v as usize)
                            .unwrap_or(MAX_READ_BYTES);
                        let content = read_confined_file(root_str, rel_str, max_bytes)?;
                        Ok(json!({ "content": content }))
                    }
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.fs.catalog action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
