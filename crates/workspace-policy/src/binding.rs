//! Revalidate a resolved desktop selection without consulting the current
//! project. A missing or replaced folder invalidates the entire ordered set.
use agistack_core::agent::session::SessionWorkspaceBinding;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::dev_workspace_fs::validate_mounted_root;

pub fn bound_workspace_roots(binding: &SessionWorkspaceBinding) -> Result<Vec<PathBuf>, String> {
    if binding.workspace_id.trim().is_empty() || binding.revision == 0 || binding.folders.is_empty()
    {
        return Err("invalid workspace binding".into());
    }
    let mut sources = BTreeSet::new();
    let mut targets = BTreeSet::new();
    let mut roots = Vec::with_capacity(binding.folders.len());
    for folder in &binding.folders {
        let source = Path::new(&folder.source_root);
        let path = Path::new(&folder.path);
        if !sources.insert(source) || !targets.insert(path) {
            return Err("duplicate folder in workspace binding".into());
        }
        let branch = folder.branch.as_deref();
        let head = folder.head.as_deref();
        if branch.is_some() || head.is_some() {
            // A named branch may advance. A detached checkout must still
            // refer to precisely the commit selected when the session began.
            let expected_head = if branch.is_none() { head } else { None };
            let current = crate::git::verify_checkout(source, path, branch, expected_head)?;
            if current.branch != folder.branch || (branch.is_none() && current.head != folder.head)
            {
                return Err("session checkout changed".into());
            }
        } else if source != path {
            return Err("workspace worktree is missing its Git reference".into());
        } else {
            validate_mounted_root(source)?;
        }
        roots.push(path.to_path_buf());
    }
    Ok(roots)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::session::SessionWorkspaceFolder;

    #[test]
    fn rejects_duplicates_missing_folders_and_unverified_checkouts() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let second = path.join("second");
        std::fs::create_dir(&second).unwrap();
        let first = SessionWorkspaceFolder {
            source_root: path.display().to_string(),
            path: path.display().to_string(),
            branch: None,
            head: None,
        };
        let mut binding = SessionWorkspaceBinding {
            workspace_id: "example".into(),
            revision: 1,
            folders: vec![first.clone()],
        };
        assert_eq!(bound_workspace_roots(&binding).unwrap(), [path]);
        binding.folders.push(first);
        assert!(bound_workspace_roots(&binding).is_err());
        binding.folders[1].source_root = second.display().to_string();
        binding.folders[1].path = second.display().to_string();
        assert_eq!(bound_workspace_roots(&binding).unwrap().len(), 2);
        std::fs::remove_dir(&second).unwrap();
        assert!(bound_workspace_roots(&binding).is_err());
        binding.folders.truncate(1);
        binding.folders[0].source_root = root.path().parent().unwrap().display().to_string();
        assert!(bound_workspace_roots(&binding).is_err());
    }

    #[test]
    fn workspace_binding_allows_commits_but_rejects_branch_or_detached_head_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let result = crate::git::command(&path)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "-c",
                    "commit.gpgSign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            String::from_utf8(result.stdout).unwrap().trim().to_owned()
        };
        git(&["init", "-b", "main"]);
        git(&["commit", "--allow-empty", "-m", "initial"]);
        let initial = git(&["rev-parse", "HEAD"]);
        let mut binding = SessionWorkspaceBinding {
            workspace_id: "project".into(),
            revision: 1,
            folders: vec![SessionWorkspaceFolder {
                source_root: path.display().to_string(),
                path: path.display().to_string(),
                branch: Some("main".into()),
                head: Some(initial.clone()),
            }],
        };
        git(&["commit", "--allow-empty", "-m", "next"]);
        assert!(bound_workspace_roots(&binding).is_ok());
        git(&["switch", "-c", "other"]);
        assert!(bound_workspace_roots(&binding).is_err());
        git(&["switch", "--detach", &initial]);
        binding.folders[0].branch = None;
        assert!(bound_workspace_roots(&binding).is_ok());
        git(&["switch", "--detach", "main"]);
        assert!(bound_workspace_roots(&binding).is_err());
    }
}
