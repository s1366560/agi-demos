//! A mount is resolved once when granted. Moving a directory and replacing
//! it with a symlink must not retarget Git operations or terminal launches.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

#[derive(Clone)]
pub(crate) struct MountedRoots(Arc<RwLock<Vec<PathBuf>>>);

impl MountedRoots {
    pub(crate) fn new(roots: Vec<PathBuf>) -> Self {
        let mounts = Self(Arc::default());
        mounts.replace(roots);
        mounts
    }

    pub(crate) fn replace(&self, roots: Vec<PathBuf>) {
        let mut mounted = Vec::new();
        for root in roots {
            let Ok(root) = root.canonicalize() else {
                mounted.clear();
                break;
            };
            if !root.is_dir() {
                mounted.clear();
                break;
            }
            if !mounted.contains(&root) {
                mounted.push(root);
            }
        }
        if let Ok(mut guard) = self.0.write() {
            *guard = mounted;
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<PathBuf> {
        let roots = self.0.read().map(|g| g.clone()).unwrap_or_default();
        if roots
            .iter()
            .all(|r| r.is_dir() && r.canonicalize().as_ref().ok() == Some(r))
        {
            roots
        } else {
            Vec::new()
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use crate::{TerminalManager, WorkspaceChangesService};
    use std::fs;

    #[test]
    fn redirected_mount_cannot_be_used_for_git_or_terminal() {
        let dir = tempfile::tempdir().unwrap();
        let mounted = dir.path().join("mounted");
        let other = dir.path().join("other");
        fs::create_dir(&mounted).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("notes"), "private").unwrap();
        let changes = WorkspaceChangesService::new(&mounted);
        let terminal = TerminalManager::new(&mounted);
        fs::remove_dir(&mounted).unwrap();
        std::os::unix::fs::symlink(&other, &mounted).unwrap();
        assert!(changes.list_changes().unwrap().is_empty());
        assert!(changes.revert_file("notes").is_err());
        assert!(terminal.workspace_roots().is_empty());
        assert_eq!(fs::read_to_string(other.join("notes")).unwrap(), "private");
    }
}
