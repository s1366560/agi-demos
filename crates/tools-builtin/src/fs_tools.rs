//! Real workspace-confined filesystem, search, and in-process unified-diff patch tools:
//! `read`, `write`, `edit`, `list`, `glob`, `grep`, `patch`.

use std::fs;
use std::path::{Path, PathBuf};

use agistack_core::fs_port::{FileSystemPort, FsEditRequest, FsVersion, FsWriteIntent};
use agistack_core::ports::{CoreError, CoreResult};
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::path_guard::{
    atomic_write_in_roots, canonicalize_workspace_roots, resolve_existing_in_roots,
};

pub(crate) const MAX_READ_BYTES: usize = 512 * 1024;
pub(crate) const MAX_SEARCH_HITS: usize = 200;
pub(crate) const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".venv", "__pycache__"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    #[serde(default = "default_one")]
    offset_line: usize,
    #[serde(default = "default_read_lines")]
    limit_lines: usize,
}

fn default_one() -> usize {
    1
}
fn default_read_lines() -> usize {
    400
}

pub fn tool_read(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_read_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_read_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: ReadArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid read args: {e}")))?;
    let canon = resolve_existing_in_roots(roots, &args.path)?;
    let meta = fs::metadata(&canon).map_err(|e| CoreError::Tool(e.to_string()))?;
    if !meta.is_file() {
        return Err(CoreError::Tool(format!("not a file: {}", args.path)));
    }
    let bytes = fs::read(&canon).map_err(|e| CoreError::Tool(e.to_string()))?;
    let bounded = if bytes.len() > MAX_READ_BYTES {
        &bytes[..MAX_READ_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(bounded);
    let all_lines: Vec<&str> = text.lines().collect();
    let total_lines = all_lines.len();
    let start = args.offset_line.saturating_sub(1).min(total_lines);
    let end = start
        .saturating_add(args.limit_lines.max(1))
        .min(total_lines);
    let numbered: Vec<String> = all_lines[start..end]
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}: {}", start + i + 1, line))
        .collect();
    Ok(json!({
        "path": args.path,
        "total_lines": total_lines,
        "offset_line": start + 1,
        "returned_lines": numbered.len(),
        "truncated_bytes": bytes.len() > MAX_READ_BYTES,
        "content": numbered.join("\n"),
    })
    .to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    content: String,
}

pub fn tool_write(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_write_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_write_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: WriteArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid write args: {e}")))?;
    let dest = atomic_write_in_roots(roots, &args.path, args.content.as_bytes())?;
    Ok(json!({
        "path": args.path,
        "resolved": dest.display().to_string(),
        "bytes_written": args.content.len(),
        "lines_written": args.content.lines().count(),
    })
    .to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    old_text: String,
    new_text: String,
    #[serde(default)]
    replace_all: bool,
}

pub fn tool_edit(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_edit_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_edit_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: EditArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid edit args: {e}")))?;
    if args.old_text.is_empty() {
        return Err(CoreError::ToolRejected("old_text must not be empty".into()));
    }
    let canon = resolve_existing_in_roots(roots, &args.path)?;
    let original = fs::read_to_string(&canon).map_err(|e| CoreError::Tool(e.to_string()))?;
    let count = original.matches(&args.old_text).count();
    if count == 0 {
        return Err(CoreError::Tool("old_text not found in file".into()));
    }
    if count > 1 && !args.replace_all {
        return Err(CoreError::Tool(format!(
            "old_text matched {count} times; provide more context or set replace_all=true"
        )));
    }
    let updated = if args.replace_all {
        original.replace(&args.old_text, &args.new_text)
    } else {
        original.replacen(&args.old_text, &args.new_text, 1)
    };
    atomic_write_in_roots(roots, &args.path, updated.as_bytes())?;
    Ok(json!({
        "path": args.path,
        "replacements": if args.replace_all { count } else { 1 },
        "added_lines": args.new_text.lines().count(),
        "removed_lines": args.old_text.lines().count(),
    })
    .to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    #[serde(default = "default_dot")]
    path: String,
    #[serde(default = "default_depth")]
    max_depth: usize,
}

fn default_dot() -> String {
    ".".to_string()
}
fn default_depth() -> usize {
    2
}

fn format_display_path(
    labeled: &[(String, PathBuf)],
    root_idx: usize,
    entry_path: &Path,
) -> String {
    let (label, root) = &labeled[root_idx];
    let rel = entry_path
        .strip_prefix(root)
        .unwrap_or(entry_path)
        .to_string_lossy()
        .replace('\\', "/");
    if labeled.len() > 1 && root_idx > 0 {
        format!("{label}/{rel}")
    } else {
        rel
    }
}

pub fn tool_list(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_list_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_list_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: ListArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid list args: {e}")))?;
    let labeled = canonicalize_workspace_roots(roots)?;
    let max_depth = args.max_depth.clamp(1, 6);
    let mut entries = Vec::new();

    if args.path.trim() == "." && labeled.len() > 1 {
        for (idx, (label, root)) in labeled.iter().enumerate() {
            if entries.len() >= MAX_SEARCH_HITS {
                break;
            }
            for entry in WalkDir::new(root)
                .min_depth(1)
                .max_depth(max_depth)
                .into_iter()
                .filter_entry(|e| {
                    e.file_name()
                        .to_str()
                        .is_none_or(|name| !SKIP_DIRS.contains(&name))
                })
                .flatten()
            {
                if entries.len() >= MAX_SEARCH_HITS {
                    break;
                }
                let rel = format_display_path(&labeled, idx, entry.path());
                entries.push(json!({
                    "path": rel,
                    "is_dir": entry.file_type().is_dir(),
                    "folder": label,
                }));
            }
        }
        return Ok(json!({ "entries": entries, "count": entries.len() }).to_string());
    }

    let target = resolve_existing_in_roots(roots, &args.path)?;
    let matched_idx = labeled
        .iter()
        .enumerate()
        .filter(|(_, (_, r))| target.starts_with(r))
        .max_by_key(|(_, (_, r))| r.as_os_str().len())
        .map(|(i, _)| i)
        .unwrap_or(0);

    for entry in WalkDir::new(&target)
        .min_depth(1)
        .max_depth(max_depth)
        .into_iter()
        .filter_entry(|e| {
            e.file_name()
                .to_str()
                .is_none_or(|name| !SKIP_DIRS.contains(&name))
        })
        .flatten()
    {
        if entries.len() >= MAX_SEARCH_HITS {
            break;
        }
        let rel = format_display_path(&labeled, matched_idx, entry.path());
        entries.push(json!({
            "path": rel,
            "is_dir": entry.file_type().is_dir(),
        }));
    }
    Ok(json!({ "entries": entries, "count": entries.len() }).to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GlobArgs {
    pattern: String,
}

pub fn tool_glob(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_glob_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_glob_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: GlobArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid glob args: {e}")))?;
    if args.pattern.contains("..") || Path::new(&args.pattern).is_absolute() {
        return Err(CoreError::Tool(
            "PATH_ESCAPE_DENIED: glob pattern must stay relative inside workspace".into(),
        ));
    }
    let labeled = canonicalize_workspace_roots(roots)?;
    let matcher = glob::Pattern::new(&args.pattern)
        .map_err(|e| CoreError::Tool(format!("invalid glob pattern: {e}")))?;
    let mut matches = Vec::new();
    for (idx, (label, root)) in labeled.iter().enumerate() {
        if matches.len() >= MAX_SEARCH_HITS {
            break;
        }
        for entry in WalkDir::new(root)
            .into_iter()
            .filter_entry(|e| {
                e.file_name()
                    .to_str()
                    .is_none_or(|name| !SKIP_DIRS.contains(&name))
            })
            .flatten()
        {
            if matches.len() >= MAX_SEARCH_HITS {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(rel) = entry.path().strip_prefix(root) else {
                continue;
            };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            let prefixed = format!("{label}/{rel_str}");
            if matcher.matches(&rel_str) || (labeled.len() > 1 && matcher.matches(&prefixed)) {
                matches.push(if labeled.len() > 1 && idx > 0 {
                    prefixed
                } else {
                    rel_str
                });
            }
        }
    }
    matches.sort();
    matches.dedup();
    Ok(json!({ "pattern": args.pattern, "matches": matches, "count": matches.len() }).to_string())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    pattern: String,
    #[serde(default = "default_dot")]
    path: String,
    #[serde(default = "default_grep_limit")]
    max_matches: usize,
}

fn default_grep_limit() -> usize {
    100
}

pub fn tool_grep(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_grep_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_grep_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: GrepArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid grep args: {e}")))?;
    let regex = Regex::new(&args.pattern)
        .map_err(|e| CoreError::Tool(format!("invalid regex pattern: {e}")))?;
    let labeled = canonicalize_workspace_roots(roots)?;
    let cap = args.max_matches.clamp(1, MAX_SEARCH_HITS);
    let mut hits: Vec<Value> = Vec::new();

    let search_targets: Vec<(usize, PathBuf)> = if args.path.trim() == "." && labeled.len() > 1 {
        labeled
            .iter()
            .enumerate()
            .map(|(i, (_, r))| (i, r.clone()))
            .collect()
    } else {
        let search_root = resolve_existing_in_roots(roots, &args.path)?;
        let idx = labeled
            .iter()
            .enumerate()
            .filter(|(_, (_, r))| search_root.starts_with(r))
            .max_by_key(|(_, (_, r))| r.as_os_str().len())
            .map(|(i, _)| i)
            .unwrap_or(0);
        vec![(idx, search_root)]
    };

    for (root_idx, search_root) in search_targets {
        if hits.len() >= cap {
            break;
        }
        for entry in WalkDir::new(&search_root)
            .into_iter()
            .filter_entry(|e| {
                e.file_name()
                    .to_str()
                    .is_none_or(|name| !SKIP_DIRS.contains(&name))
            })
            .flatten()
        {
            if hits.len() >= cap {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.len() > MAX_READ_BYTES as u64 {
                continue;
            }
            let Ok(text) = fs::read_to_string(entry.path()) else {
                continue;
            };
            let rel = format_display_path(&labeled, root_idx, entry.path());
            for (idx, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    hits.push(json!({
                        "path": rel,
                        "line": idx + 1,
                        "text": line.chars().take(300).collect::<String>(),
                    }));
                    if hits.len() >= cap {
                        break;
                    }
                }
            }
        }
    }

    Ok(json!({ "pattern": args.pattern, "hits": hits, "count": hits.len() }).to_string())
}

/// Pure Rust in-process unified-diff applier (ZERO `/usr/bin/patch` shell-out).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchArgs {
    path: String,
    unified_diff: String,
}

pub fn tool_patch(workspace: &Path, input_json: &str) -> CoreResult<String> {
    tool_patch_in_roots(&[workspace.to_path_buf()], input_json)
}

pub fn tool_patch_in_roots(roots: &[PathBuf], input_json: &str) -> CoreResult<String> {
    let args: PatchArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid patch args: {e}")))?;
    let canon = resolve_existing_in_roots(roots, &args.path)?;
    let original = fs::read_to_string(&canon).map_err(|e| CoreError::Tool(e.to_string()))?;
    let trailing_newline = original.ends_with('\n');
    let orig_lines: Vec<&str> = original.lines().collect();

    let (patched_lines, added, removed) = apply_unified_hunks(&orig_lines, &args.unified_diff)?;
    let mut rendered = patched_lines.join("\n");
    if trailing_newline && !rendered.is_empty() {
        rendered.push('\n');
    }
    atomic_write_in_roots(roots, &args.path, rendered.as_bytes())?;
    Ok(json!({
        "path": args.path,
        "added_lines": added,
        "removed_lines": removed,
        "total_lines": patched_lines.len(),
    })
    .to_string())
}

pub async fn tool_read_with_fs(fs: &dyn FileSystemPort, input_json: &str) -> CoreResult<String> {
    let args: ReadArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid read args: {e}")))?;
    let target = fs.resolve(&args.path, None).await?;
    let (bytes, version) = fs.read(&target).await?;
    let bounded = if bytes.len() > MAX_READ_BYTES {
        &bytes[..MAX_READ_BYTES]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(bounded);
    let all_lines: Vec<&str> = text.lines().collect();
    let total_lines = all_lines.len();
    let start = args.offset_line.saturating_sub(1).min(total_lines);
    let end = start
        .saturating_add(args.limit_lines.max(1))
        .min(total_lines);
    let numbered: Vec<String> = all_lines[start..end]
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}: {}", start + i + 1, line))
        .collect();
    Ok(json!({
        "path": args.path,
        "resolved": target.target_key,
        "fs_version": version.as_str(),
        "total_lines": total_lines,
        "offset_line": start + 1,
        "returned_lines": numbered.len(),
        "truncated_bytes": bytes.len() > MAX_READ_BYTES,
        "content": numbered.join("\n"),
    })
    .to_string())
}

pub async fn tool_write_with_fs(
    fs: &dyn FileSystemPort,
    input_json: &str,
    intent: FsWriteIntent,
) -> CoreResult<String> {
    let args: WriteArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid write args: {e}")))?;
    let target = fs.resolve(&args.path, None).await?;
    let outcome = fs
        .write_atomic(&target, args.content.as_bytes(), intent)
        .await?;
    Ok(json!({
        "path": args.path,
        "resolved": outcome.target.target_key,
        "fs_version": outcome.version.as_str(),
        "created": outcome.created,
        "bytes_written": outcome.bytes_written,
        "lines_written": outcome.lines_written,
    })
    .to_string())
}

pub async fn tool_edit_with_fs(
    fs: &dyn FileSystemPort,
    input_json: &str,
    expected_version: Option<&FsVersion>,
) -> CoreResult<String> {
    let args: EditArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid edit args: {e}")))?;
    if args.old_text.is_empty() {
        return Err(CoreError::ToolRejected("old_text must not be empty".into()));
    }
    let target = fs.resolve(&args.path, None).await?;
    let outcome = fs
        .edit(
            &target,
            &FsEditRequest {
                old_text: args.old_text,
                new_text: args.new_text,
                replace_all: args.replace_all,
            },
            expected_version,
        )
        .await?;
    Ok(json!({
        "path": args.path,
        "resolved": outcome.target.target_key,
        "fs_version": outcome.version.as_str(),
        "replacements": outcome.replacements,
        "added_lines": outcome.added_lines,
        "removed_lines": outcome.removed_lines,
    })
    .to_string())
}

pub async fn tool_patch_with_fs(
    fs: &dyn FileSystemPort,
    input_json: &str,
    expected_version: Option<&FsVersion>,
) -> CoreResult<String> {
    let args: PatchArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::ToolRejected(format!("invalid patch args: {e}")))?;
    let target = fs.resolve(&args.path, None).await?;
    let outcome = fs
        .patch(&target, &args.unified_diff, expected_version)
        .await?;
    Ok(json!({
        "path": args.path,
        "resolved": outcome.target.target_key,
        "fs_version": outcome.version.as_str(),
        "added_lines": outcome.added_lines,
        "removed_lines": outcome.removed_lines,
        "total_lines": outcome.total_lines,
    })
    .to_string())
}

pub async fn tool_list_with_fs(fs: &dyn FileSystemPort, input_json: &str) -> CoreResult<String> {
    let args: ListArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid list args: {e}")))?;
    let target = fs.resolve(&args.path, None).await?;
    let entries = fs.list(&target, args.max_depth).await?;
    let items: Vec<Value> = entries
        .into_iter()
        .map(|e| json!({ "path": e.path, "is_dir": e.is_dir }))
        .collect();
    Ok(json!({ "entries": items, "count": items.len() }).to_string())
}

pub async fn tool_glob_with_fs(fs: &dyn FileSystemPort, input_json: &str) -> CoreResult<String> {
    let args: GlobArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid glob args: {e}")))?;
    let matches = fs.glob(&args.pattern, None).await?;
    Ok(json!({ "pattern": args.pattern, "matches": matches, "count": matches.len() }).to_string())
}

pub async fn tool_grep_with_fs(fs: &dyn FileSystemPort, input_json: &str) -> CoreResult<String> {
    let args: GrepArgs = serde_json::from_str(input_json)
        .map_err(|e| CoreError::Tool(format!("invalid grep args: {e}")))?;
    let target = fs.resolve(&args.path, None).await?;
    let hits = fs.grep(&args.pattern, &target, args.max_matches).await?;
    let items: Vec<Value> = hits
        .into_iter()
        .map(|h| json!({ "path": h.path, "line": h.line, "text": h.text }))
        .collect();
    Ok(json!({ "pattern": args.pattern, "hits": items, "count": items.len() }).to_string())
}

pub(crate) fn apply_unified_hunks(
    orig: &[&str],
    diff: &str,
) -> CoreResult<(Vec<String>, usize, usize)> {
    let mut out: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    let lines: Vec<&str> = diff.lines().collect();
    let mut i = 0usize;
    let mut saw_hunk = false;

    while i < lines.len() {
        let line = lines[i];
        if line.starts_with("--- ") || line.starts_with("+++ ") {
            i += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ -") {
            saw_hunk = true;
            let old_start = rest
                .split([',', ' '])
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| CoreError::Tool(format!("malformed hunk header: {line}")))?;
            let target_idx = old_start.saturating_sub(1);
            if target_idx < cursor || target_idx > orig.len() {
                return Err(CoreError::Tool(format!(
                    "hunk start {old_start} out of bounds (cursor={cursor}, len={})",
                    orig.len()
                )));
            }
            while cursor < target_idx {
                out.push(orig[cursor].to_string());
                cursor += 1;
            }
            i += 1;
            while i < lines.len() && !lines[i].starts_with("@@ ") {
                let hline = lines[i];
                if let Some(ctx) = hline.strip_prefix(' ') {
                    if cursor >= orig.len() || orig[cursor] != ctx {
                        return Err(CoreError::Tool(format!(
                            "patch context mismatch at line {}",
                            cursor + 1
                        )));
                    }
                    out.push(orig[cursor].to_string());
                    cursor += 1;
                } else if let Some(del) = hline.strip_prefix('-') {
                    if cursor >= orig.len() || orig[cursor] != del {
                        return Err(CoreError::Tool(format!(
                            "patch deletion mismatch at line {}",
                            cursor + 1
                        )));
                    }
                    cursor += 1;
                    removed += 1;
                } else if let Some(ins) = hline.strip_prefix('+') {
                    out.push(ins.to_string());
                    added += 1;
                } else if hline.starts_with("\\ No newline") {
                    // Valid unified diff trailer.
                } else {
                    break;
                }
                i += 1;
            }
            continue;
        }
        i += 1;
    }

    if !saw_hunk {
        return Err(CoreError::Tool("unified_diff contains no @@ hunks".into()));
    }
    while cursor < orig.len() {
        out.push(orig[cursor].to_string());
        cursor += 1;
    }
    Ok((out, added, removed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_process_patch_and_search_work_confined_to_workspace() {
        let ws = tempfile::tempdir().unwrap();
        tool_write(
            ws.path(),
            &json!({"path":"src/app.rs","content":"fn main() {\n    println!(\"old\");\n}\n"})
                .to_string(),
        )
        .unwrap();

        let patch_res = tool_patch(
            ws.path(),
            &json!({
                "path": "src/app.rs",
                "unified_diff": "@@ -1,3 +1,3 @@\n fn main() {\n-    println!(\"old\");\n+    println!(\"new\");\n }\n"
            })
            .to_string(),
        )
        .unwrap();
        assert!(patch_res.contains("\"added_lines\":1"));

        let grep_res = tool_grep(ws.path(), &json!({"pattern":"new"}).to_string()).unwrap();
        assert!(grep_res.contains("src/app.rs"));

        let glob_res = tool_glob(ws.path(), &json!({"pattern":"**/*.rs"}).to_string()).unwrap();
        assert!(glob_res.contains("src/app.rs"));
    }

    #[test]
    fn multi_root_fs_tools_span_multiple_folders_safely() {
        let container = tempfile::tempdir().unwrap();
        let web_dir = container.path().join("web");
        let api_dir = container.path().join("api");
        fs::create_dir_all(&web_dir).unwrap();
        fs::create_dir_all(&api_dir).unwrap();
        let roots = vec![web_dir.clone(), api_dir.clone()];

        tool_write_in_roots(
            &roots,
            &json!({"path":"src/index.ts","content":"export const greeting = 'hello';\n"})
                .to_string(),
        )
        .unwrap();
        tool_write_in_roots(
            &roots,
            &json!({"path":"api/src/lib.rs","content":"pub fn greeting() -> &'static str { \"hello\" }\n"})
                .to_string(),
        )
        .unwrap();

        let listed =
            tool_list_in_roots(&roots, &json!({"path":".","max_depth":3}).to_string()).unwrap();
        assert!(listed.contains("src/index.ts"));
        assert!(listed.contains("api/src/lib.rs"));

        let globbed =
            tool_glob_in_roots(&roots, &json!({"pattern":"**/*.rs"}).to_string()).unwrap();
        assert!(globbed.contains("api/src/lib.rs"));

        let grepped =
            tool_grep_in_roots(&roots, &json!({"pattern":"greeting"}).to_string()).unwrap();
        assert!(grepped.contains("src/index.ts"));
        assert!(grepped.contains("api/src/lib.rs"));

        let read_extra =
            tool_read_in_roots(&roots, &json!({"path":"api/src/lib.rs"}).to_string()).unwrap();
        assert!(read_extra.contains("pub fn greeting"));
    }

    #[test]
    fn write_edit_patch_invalid_args_return_tool_rejected_while_path_escape_stays_tool_error() {
        let ws = tempfile::tempdir().unwrap();
        let roots = vec![ws.path().to_path_buf()];

        assert!(matches!(
            tool_write_in_roots(&roots, "{}").unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_edit_in_roots(&roots, "{}").unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_edit_in_roots(
                &roots,
                &json!({"path":"a.txt","old_text":"","new_text":"x"}).to_string()
            )
            .unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_patch_in_roots(&roots, "{}").unwrap_err(),
            CoreError::ToolRejected(_)
        ));
        assert!(matches!(
            tool_write_in_roots(
                &roots,
                &json!({"path":"../escape.txt","content":"x"}).to_string()
            )
            .unwrap_err(),
            CoreError::Tool(_)
        ));
    }
}
