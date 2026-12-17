//! Verify local Git checkout identity at selection time and again at execution.
use crate::dev_workspace_fs::validate_mounted_root;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Default)]
pub struct Checkout {
    pub branch: Option<String>,
    pub head: Option<String>,
}

#[derive(Debug)]
pub struct Worktree {
    pub path: PathBuf,
    pub checkout: Checkout,
}

/// Never let a parent process' Git environment redirect operations to a
/// different checkout. All arguments are passed directly to the executable.
pub fn command(root: &Path) -> Command {
    let mut git = Command::new("git");
    git.current_dir(root)
        .args(agistack_core::HARDENED_GIT_ARGS)
        .args(["-c", "core.fsmonitor=false"])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        git.env_remove(key);
    }
    git
}

fn repository(root: &Path) -> Result<Option<PathBuf>, String> {
    validate_mounted_root(root)?;
    // A directory inside a repository remains just that directory. Git must
    // never discover an unselected parent checkout on its behalf.
    match root.join(".git").symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Ok(meta) if meta.is_dir() || meta.is_file() => {}
        _ => return Err("invalid Git metadata".into()),
    }
    let info = command(root)
        .args([
            "rev-parse",
            "--show-toplevel",
            "--path-format=absolute",
            "--git-common-dir",
            "--absolute-git-dir",
        ])
        .output()
        .map_err(|e| format!("cannot inspect Git checkout: {e}"))?;
    let invalid = "Git repository root unavailable or changed";
    if !info.status.success() {
        return Err(invalid.into());
    }
    let output = std::str::from_utf8(&info.stdout).map_err(|_| invalid)?;
    let mut lines = output.lines();
    if lines.next() != root.to_str() {
        return Err(invalid.into());
    }
    let common = Path::new(lines.next().ok_or(invalid)?)
        .canonicalize()
        .map_err(|_| invalid)?;
    let git_dir = Path::new(lines.next().ok_or(invalid)?)
        .canonicalize()
        .map_err(|_| invalid)?;
    if lines.next().is_some() {
        return Err(invalid.into());
    }
    if git_dir != common {
        // Git's worktree list is built from the common repository. Also
        // verify the checkout's pointer back, since two linked trees share
        // that repository but may have entirely different HEADs.
        let backlink = std::fs::read_to_string(git_dir.join("gitdir")).map_err(|_| invalid)?;
        let actual = git_dir
            .join(backlink.trim_end_matches(['\r', '\n']))
            .canonicalize()
            .map_err(|_| invalid)?;
        if actual != root.join(".git") {
            return Err(invalid.into());
        }
    }
    Ok(Some(common))
}

fn registered(source: &Path) -> Result<Vec<Worktree>, String> {
    let out = command(source)
        .args(["worktree", "list", "--porcelain", "-z"])
        .output()
        .map_err(|e| format!("cannot list worktrees: {e}"))?;
    if !out.status.success() {
        return Err("cannot list Git worktrees".into());
    }
    let text = std::str::from_utf8(&out.stdout).map_err(|_| "invalid Git worktree encoding")?;
    let mut result = Vec::new();
    for record in text.split("\0\0") {
        let mut fields = record.split('\0');
        let Some(path) = fields.next().and_then(|s| s.strip_prefix("worktree ")) else {
            continue;
        };
        let path = PathBuf::from(path);
        let mut checkout = Checkout::default();
        let mut unavailable = false;
        for field in fields {
            if let Some(name) = field.strip_prefix("branch refs/heads/") {
                checkout.branch = Some(name.to_owned());
            } else if let Some(head) = field.strip_prefix("HEAD ") {
                if !head.bytes().all(|c| c == b'0') {
                    checkout.head = Some(head.to_owned());
                }
            } else if field == "bare" || field.starts_with("prunable") {
                unavailable = true;
            }
        }
        if !unavailable {
            result.push(Worktree { path, checkout });
        }
    }
    if !result.iter().any(|w| w.path == source) {
        return Err("source is not a registered Git checkout".into());
    }
    Ok(result)
}

/// Only disclose existing, authorized working directories from this repository.
pub fn worktrees(source: &Path) -> Result<Vec<Worktree>, String> {
    let Some(common) = repository(source)? else {
        return Ok(vec![]);
    };
    let mut trees = registered(source)?;
    trees.retain(|tree| {
        tree.path == source
            || repository(&tree.path).is_ok_and(|repo| repo.as_ref() == Some(&common))
    });
    Ok(trees)
}

/// A local branch may advance. A detached checkout must still point at the
/// selected commit. The returned values always come from Git, never the client.
pub fn verify_checkout(
    source: &Path,
    path: &Path,
    expected_branch: Option<&str>,
    expected_head: Option<&str>,
) -> Result<Checkout, String> {
    let Some(common) = repository(source)? else {
        return if source == path && expected_branch.is_none() && expected_head.is_none() {
            Ok(Checkout::default())
        } else {
            Err("folder is not a Git checkout".into())
        };
    };
    let actual = registered(source)?
        .into_iter()
        .find(|tree| tree.path == path)
        .ok_or("worktree is no longer registered")?
        .checkout;
    if source != path && repository(path)?.as_ref() != Some(&common) {
        return Err("worktree belongs to a different repository".into());
    }
    if expected_branch.is_some() {
        if expected_branch != actual.branch.as_deref() {
            return Err("Git branch changed".into());
        }
    } else if let Some(sha) = expected_head {
        if actual.branch.is_some()
            || sha.len() < 7
            || !actual.head.as_ref().is_some_and(|h| h.starts_with(sha))
        {
            return Err("detached Git HEAD changed".into());
        }
    }
    Ok(actual)
}
