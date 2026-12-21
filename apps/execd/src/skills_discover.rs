//! Single-RPC batched remote skill discovery & fresh load for `agistack-execd`.
//!
//! Enforces strict symlink rejection, `.git`-bounded ancestor walks, and a hard
//! byte budget with per-root atomic rollback (`complete = false` on overflow).

use std::io::Read;
use std::path::{Path, PathBuf};

use agistack_skill_core::{
    is_valid_skill_name, parse_skill_markdown_with_fallback, ranks, SkillCandidate,
    SkillResourceBase, SkillSummary,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const MAX_SKILL_FILE_BYTES: usize = 256 * 1024;
const DEFAULT_MAX_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const MAX_ANCESTOR_DEPTH: usize = 16;

#[derive(Debug, Default, Deserialize)]
pub struct DiscoverSkillsParams {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub include_home: bool,
    #[serde(default)]
    pub max_total_bytes: Option<usize>,
}

#[derive(Debug, Serialize)]
pub struct DiscoverSkillsResponse {
    pub complete: bool,
    pub roots_scanned: usize,
    pub total_bytes: usize,
    pub candidates: Vec<SkillCandidate>,
}

#[derive(Debug, Deserialize)]
pub struct LoadSkillParams {
    pub path: String,
    pub expected_name: String,
    #[serde(default)]
    pub host: Option<String>,
}

/// Discover skills across `.git`-bounded ancestor roots (and optional home roots)
/// in a single batched pass with per-root atomic byte-budget rollback.
pub fn discover_skills_batched(
    workspace: &Path,
    params: &DiscoverSkillsParams,
) -> DiscoverSkillsResponse {
    let budget = params
        .max_total_bytes
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_TOTAL_BYTES);
    let start_dir = params
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .unwrap_or_else(|| workspace.to_path_buf());
    let scan_roots = collect_scan_roots(workspace, &start_dir, params.include_home);

    let mut candidates = Vec::new();
    let mut total_bytes = 0usize;
    let mut complete = true;
    let mut roots_scanned = 0usize;

    for (root_dir, scope, rank, skip_system) in scan_roots {
        roots_scanned += 1;
        let remaining = budget.saturating_sub(total_bytes);
        match scan_single_root(
            &root_dir,
            &scope,
            rank,
            skip_system,
            params.host.as_deref(),
            remaining,
        ) {
            RootScanOutcome::Ok { items, bytes } => {
                total_bytes += bytes;
                candidates.extend(items);
            }
            RootScanOutcome::BudgetExceeded => {
                // Atomic per-root rollback: drop partial root items and mark incomplete.
                complete = false;
            }
        }
    }

    DiscoverSkillsResponse {
        complete,
        roots_scanned,
        total_bytes,
        candidates,
    }
}

/// Fresh TOCTOU-safe read of a discovered remote skill file.
pub fn load_remote_skill(workspace: &Path, params: &LoadSkillParams) -> Result<Value, String> {
    let target = PathBuf::from(&params.path);
    if target.is_symlink() {
        return Err("SKILL_SYMLINK_REJECTED: skill file cannot be a symlink".into());
    }
    let canon = target
        .canonicalize()
        .map_err(|e| format!("SKILL_READ_FAILED: {e}"))?;
    let ws_canon = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .and_then(|p| p.canonicalize().ok());
    let allowed = canon.starts_with(&ws_canon)
        || home_dir.as_ref().is_some_and(|h| {
            canon.starts_with(h.join(".agistack")) || canon.starts_with(h.join(".agents"))
        });
    if !allowed {
        return Err("SKILL_PATH_DENIED: skill path outside allowed workspace or home roots".into());
    }

    let raw = read_bounded(&canon, MAX_SKILL_FILE_BYTES)
        .map_err(|e| format!("SKILL_READ_FAILED: {e}"))?;
    let is_bundle = canon
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n == "SKILL.md");
    let fallback = if is_bundle {
        canon.parent().and_then(|p| p.file_name())
    } else {
        canon.file_stem()
    }
    .and_then(|s| s.to_str());

    let parsed = parse_skill_markdown_with_fallback(&raw, fallback)
        .map_err(|e| format!("SKILL_INVALID_DEFINITION: {e}"))?;
    if parsed.name != params.expected_name {
        return Err(format!(
            "SKILL_NAME_MISMATCH: expected '{}', got '{}'",
            params.expected_name, parsed.name
        ));
    }
    let resource_base = is_bundle.then(|| SkillResourceBase::Directory {
        path: canon
            .parent()
            .unwrap_or(&canon)
            .to_string_lossy()
            .into_owned(),
        host: params.host.clone(),
    });
    Ok(json!({
        "summary": SkillSummary {
            name: parsed.name,
            description: parsed.description,
            when_to_use: parsed.when_to_use,
            invocation: parsed.invocation,
            source: "sandbox".to_string(),
            provider: "execd".to_string(),
            enabled: true,
            path: Some(canon.to_string_lossy().into_owned()),
            resource_base,
            allowed_tools: parsed.allowed_tools,
            resources: parsed.resources,
            version: parsed.version,
        },
        "content": parsed.content,
        "metadata": parsed.metadata,
    }))
}

fn collect_scan_roots(
    workspace: &Path,
    start_dir: &Path,
    include_home: bool,
) -> Vec<(PathBuf, String, i32, bool)> {
    let ws_canon = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    let start_canon = start_dir
        .canonicalize()
        .unwrap_or_else(|_| start_dir.to_path_buf());
    let mut dirs = Vec::new();
    let mut cur = if start_canon.starts_with(&ws_canon) {
        start_canon
    } else {
        ws_canon.clone()
    };
    for depth in 0..MAX_ANCESTOR_DEPTH {
        dirs.push((cur.clone(), depth as i32));
        if cur == ws_canon || cur.join(".git").exists() {
            break;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        if !parent.starts_with(&ws_canon) {
            break;
        }
        cur = parent.to_path_buf();
    }

    let mut roots = Vec::new();
    for (dir, depth_offset) in dirs {
        for (sub, base_rank, label) in [
            (
                [".agistack", "skills"],
                ranks::PROJECT_AGISTACK,
                "project-agistack",
            ),
            ([".dsh", "skills"], ranks::PROJECT_DSH, "project-dsh"),
            (
                [".agents", "skills"],
                ranks::PROJECT_AGENTS,
                "project-agents",
            ),
        ] {
            roots.push((
                dir.join(sub[0]).join(sub[1]),
                label.to_string(),
                base_rank + depth_offset,
                false,
            ));
        }
    }
    if include_home {
        if let Some(home) = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
        {
            roots.push((
                home.join(".agistack").join("skills"),
                "user".to_string(),
                ranks::USER_AGISTACK,
                true,
            ));
            roots.push((
                home.join(".agents").join("skills"),
                "user-agents".to_string(),
                ranks::USER_AGENTS,
                false,
            ));
        }
    }
    roots
}

enum RootScanOutcome {
    Ok {
        items: Vec<SkillCandidate>,
        bytes: usize,
    },
    BudgetExceeded,
}

fn scan_single_root(
    root: &Path,
    scope: &str,
    rank: i32,
    skip_system: bool,
    host: Option<&str>,
    byte_budget: usize,
) -> RootScanOutcome {
    if root.is_symlink() {
        return RootScanOutcome::Ok {
            items: vec![],
            bytes: 0,
        };
    }
    let Ok(canon) = root.canonicalize() else {
        return RootScanOutcome::Ok {
            items: vec![],
            bytes: 0,
        };
    };
    let Ok(rd) = std::fs::read_dir(&canon) else {
        return RootScanOutcome::Ok {
            items: vec![],
            bytes: 0,
        };
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();

    let mut items = Vec::new();
    let mut used = 0usize;
    for path in entries {
        if path.is_symlink() {
            continue;
        }
        let (file, fallback, is_bundle) = if path.is_dir() {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if skip_system && name == ".system" {
                continue;
            }
            let skill_md = path.join("SKILL.md");
            if !skill_md.is_file() || skill_md.is_symlink() {
                continue;
            }
            (skill_md, name.to_string(), true)
        } else if path.is_file()
            && path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("md"))
        {
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if stem.eq_ignore_ascii_case("readme")
                || stem.eq_ignore_ascii_case("skill")
                || !is_valid_skill_name(stem)
            {
                continue;
            }
            let stem = stem.to_string();
            (path, stem, false)
        } else {
            continue;
        };

        let Ok(raw) = read_bounded(&file, MAX_SKILL_FILE_BYTES) else {
            continue;
        };
        if used + raw.len() > byte_budget {
            return RootScanOutcome::BudgetExceeded;
        }
        used += raw.len();

        let Ok(parsed) = parse_skill_markdown_with_fallback(&raw, Some(&fallback)) else {
            continue;
        };
        let resource_base = is_bundle.then(|| SkillResourceBase::Directory {
            path: file
                .parent()
                .unwrap_or(&file)
                .to_string_lossy()
                .into_owned(),
            host: host.map(str::to_string),
        });
        items.push(SkillCandidate {
            summary: SkillSummary {
                name: parsed.name,
                description: parsed.description,
                when_to_use: parsed.when_to_use,
                invocation: parsed.invocation,
                source: scope.to_string(),
                provider: "execd".to_string(),
                enabled: true,
                path: Some(file.to_string_lossy().into_owned()),
                resource_base,
                allowed_tools: parsed.allowed_tools,
                resources: parsed.resources,
                version: parsed.version,
            },
            rank,
            locator: json!({ "path": file.to_string_lossy() }),
            metadata: parsed.metadata,
        });
    }
    RootScanOutcome::Ok { items, bytes: used }
}

fn read_bounded(path: &Path, limit: usize) -> std::io::Result<String> {
    let f = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    f.take((limit + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            "skill exceeds max bytes",
        ));
    }
    String::from_utf8(bytes).map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_discovery_walks_git_bounded_ancestors_and_rolls_back_over_budget_root() {
        let base =
            std::env::temp_dir().join(format!("agistack-execd-skills-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("packages/app");
        std::fs::create_dir_all(base.join(".git")).unwrap();
        std::fs::create_dir_all(base.join(".agents/skills/root-skill")).unwrap();
        std::fs::create_dir_all(sub.join(".agistack/skills/sub-skill")).unwrap();
        std::fs::write(
            base.join(".agents/skills/root-skill/SKILL.md"),
            "---\nname: root-skill\ndescription: Root skill\n---\nRoot body",
        )
        .unwrap();
        std::fs::write(
            sub.join(".agistack/skills/sub-skill/SKILL.md"),
            "---\nname: sub-skill\ndescription: Sub skill\n---\nSub body",
        )
        .unwrap();

        let resp = discover_skills_batched(
            &base,
            &DiscoverSkillsParams {
                cwd: Some(sub.to_string_lossy().into_owned()),
                host: Some("sandbox-1".into()),
                include_home: false,
                max_total_bytes: None,
            },
        );
        assert!(resp.complete);
        assert_eq!(resp.candidates.len(), 2);
        let sub_cand = resp
            .candidates
            .iter()
            .find(|c| c.summary.name == "sub-skill")
            .unwrap();
        assert!(matches!(
            &sub_cand.summary.resource_base,
            Some(SkillResourceBase::Directory { host: Some(h), .. }) if h == "sandbox-1"
        ));

        // Tiny budget triggers per-root rollback and marks `complete = false`.
        let tight = discover_skills_batched(
            &base,
            &DiscoverSkillsParams {
                cwd: Some(sub.to_string_lossy().into_owned()),
                host: None,
                include_home: false,
                max_total_bytes: Some(20),
            },
        );
        assert!(!tight.complete);
        assert!(tight.candidates.is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }
}
