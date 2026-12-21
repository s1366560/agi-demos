//! The desktop registry supplies named, authorized checkouts without activating
//! a different workspace. A global revision is an observation, not an identity.
use super::*;
use agistack_contracts::{SessionWorkspaceBindingDto, SessionWorkspaceFolderDto};
use agistack_workspace_policy::git::{self, Worktree};
use sha2::{Digest, Sha256};

fn identity(path: &Path) -> Option<Value> {
    let meta = path.metadata().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(json!([meta.dev(), meta.ino()]))
    }
    #[cfg(not(unix))]
    {
        Some(json!(meta.created().ok()?))
    }
}

/// Stable across unrelated profile edits and commits advancing a branch.
/// A replaced directory, branch switch or moved detached HEAD invalidates it.
pub(crate) fn checkout_id(binding: &SessionWorkspaceBindingDto) -> Option<String> {
    let [folder] = binding.folders.as_slice() else {
        return None;
    };
    let source = identity(Path::new(&folder.source_root))?;
    let target = identity(Path::new(&folder.path))?;
    let data = json!([
        binding.workspace_id,
        folder.source_root,
        source,
        folder.path,
        target,
        folder.branch,
        folder.head.as_deref().filter(|_| folder.branch.is_none())
    ]);
    Some(format!("{:x}", Sha256::digest(data.to_string())))
}

impl<P: WorkspaceFolderPort> WorkspaceRegistryState<P> {
    pub(crate) fn bot_choices(&self) -> Value {
        let mut candidates = Vec::new();
        for (primary, roots) in &self.workspaces {
            let Some(id) = self.workspace_ids.get(primary) else {
                continue;
            };
            let name = self
                .workspace_names
                .get(id)
                .map(String::as_str)
                .or_else(|| Path::new(primary).file_name()?.to_str())
                .unwrap_or("workspace");
            for root in roots {
                if P::mounted(root).is_err() {
                    continue;
                }
                let Ok(mut trees) = git::worktrees(root) else {
                    continue;
                };
                if trees.is_empty() {
                    trees.push(Worktree {
                        path: root.clone(),
                        checkout: Default::default(),
                    });
                }
                for tree in trees {
                    if P::mounted(&tree.path).is_err() {
                        continue;
                    }
                    let (Some(path), Some(source_root)) = (tree.path.to_str(), root.to_str())
                    else {
                        continue;
                    };
                    let binding = SessionWorkspaceBindingDto {
                        workspace_id: id.clone(),
                        revision: self.revision,
                        folders: vec![SessionWorkspaceFolderDto {
                            source_root: source_root.into(),
                            path: path.into(),
                            branch: tree.checkout.branch,
                            head: tree.checkout.head,
                        }],
                    };
                    if let Some(key) = checkout_id(&binding) {
                        candidates.push(json!({"id":key,"binding":binding,"name":name,
                            "current":self.current_root == Path::new(primary) && self.current_root == tree.path}));
                    }
                }
            }
        }
        json!({"candidates":candidates})
    }
}
