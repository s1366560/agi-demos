use agistack_dev_workspace::{WorkspaceFolderPort, WorkspaceRegistryState};
use serde_json::json;
use std::path::{Path, PathBuf};

#[derive(Clone)]
struct Folders;
impl WorkspaceFolderPort for Folders {
    fn canonicalize_or_keep(path: &Path) -> PathBuf {
        path.to_path_buf()
    }
    fn mounted(path: &Path) -> Result<(), String> {
        if matches!(
            path.to_str(),
            Some("/allowed/a" | "/allowed/b" | "/allowed/c")
        ) {
            Ok(())
        } else {
            Err("outside allowed roots".into())
        }
    }
    fn resolve(raw: &str) -> Result<PathBuf, (u16, String)> {
        let path = PathBuf::from(raw);
        Self::mounted(&path).map_err(|error| (403, error))?;
        Ok(path)
    }
    fn branch(path: &Path) -> Option<String> {
        Self::mounted(path).unwrap();
        Some("main".into())
    }
}
type Registry = WorkspaceRegistryState<Folders>;

#[test]
fn primary_promotion_preserves_identity_and_conflict_does_not_mutate() {
    let a = PathBuf::from("/allowed/a");
    let b = PathBuf::from("/allowed/b");
    let c = PathBuf::from("/allowed/c");
    let mut state = Registry::new(a.clone(), vec![c.display().to_string()], Default::default());
    let original = state.event_payload()["workspace_id"].clone();
    assert!(state.add_folder(None, b.clone(), true).unwrap());
    assert_eq!(state.active_roots(), vec![b.clone(), a]);
    assert_eq!(state.event_payload()["workspace_id"], original);
    let before = state.persist_json();
    assert!(state.replace_folders(None, vec![c]).is_err());
    assert_eq!(state.persist_json(), before);
    let restored = state.restore(before).unwrap();
    assert_eq!(restored.active_roots(), state.active_roots());
    assert_eq!(restored.snapshot_dto().revision, Some(2));
    assert_eq!(
        restored.snapshot_dto().folders[0].git_branch.as_deref(),
        Some("main")
    );
}

#[test]
fn migration_cannot_reauthorize_removed_mounts_or_roll_over_revision() {
    let registry = Registry::new("/allowed/a".into(), vec![], Default::default());
    assert!(registry
        .restore(json!({"current_root":"/blocked"}))
        .is_err());
    let legacy = json!({"current_root":"/allowed/b","recent":["/blocked"],
        "workspaces":{"/allowed/b":["/allowed/b","/blocked","/allowed/c"]}});
    let restored = registry.restore(legacy).unwrap();
    assert_eq!(restored.active_root_strings(), ["/allowed/b", "/allowed/c"]);
    let mut exhausted = restored.persist_json();
    exhausted["revision"] = json!(u32::MAX);
    assert!(registry.restore(exhausted).is_err());
}
