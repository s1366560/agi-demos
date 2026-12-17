use super::*;
use std::fs;
use std::os::unix::fs::symlink;

#[derive(Clone)]
struct Local;

impl WorkspaceFolderPort for Local {
    fn canonicalize_or_keep(path: &Path) -> PathBuf {
        path.canonicalize().unwrap_or_else(|_| path.to_owned())
    }

    fn mounted(path: &Path) -> Result<(), String> {
        if path.is_dir() && Self::canonicalize_or_keep(path) == path {
            Ok(())
        } else {
            Err("mount changed".into())
        }
    }

    fn resolve(raw: &str) -> Result<PathBuf, (u16, String)> {
        Path::new(raw)
            .canonicalize()
            .map_err(|e| (400, e.to_string()))
    }

    fn branch(_: &Path) -> Option<String> {
        None
    }
}

fn directories() -> (tempfile::TempDir, [PathBuf; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().canonicalize().unwrap();
    let paths = ["a", "b", "c"].map(|name| base.join(name));
    for path in &paths {
        fs::create_dir(path).unwrap();
    }
    (dir, paths)
}

#[test]
fn redirected_primary_cannot_rename_or_replace_another_profile() {
    let (_dir, [a, b, c]) = directories();
    let mut state = WorkspaceRegistryState::<Local>::new(a.clone(), vec![], BTreeMap::new());
    let id = state.snapshot().workspace_id;
    state.switch_workspace(b.clone(), Some(vec![c.clone()]));
    state.set_name(None, "Original").unwrap();
    let before = state.persist_json();
    fs::remove_dir(&a).unwrap();
    symlink(&b, &a).unwrap();

    assert_eq!(
        state.resolve_folder(a.to_str().unwrap()).unwrap_err().0,
        403
    );
    assert!(state.set_name(a.to_str(), "Renamed").is_err());
    assert!(state
        .edit_folders(a.to_str(), vec![b.clone()], Some("Renamed"))
        .is_err());
    assert!(state.add_folder(a.to_str(), c.clone(), true).is_err());
    assert!(state
        .remove_folder(a.to_str(), c.to_str().unwrap())
        .is_err());
    assert_eq!(state.persist_json(), before);
    assert_eq!(state.profile_roots(&id).unwrap(), [a]);
}

#[test]
fn redirected_secondary_cannot_be_regranted_or_remove_its_destination() {
    let (_dir, [a, b, c]) = directories();
    let mut state = WorkspaceRegistryState::<Local>::new(a.clone(), vec![], BTreeMap::new());
    state.add_folder(None, b.clone(), false).unwrap();
    state.add_folder(None, c.clone(), false).unwrap();
    let before = state.persist_json();
    fs::remove_dir(&b).unwrap();
    symlink(&c, &b).unwrap();
    let raw = [path_to_string(&a), path_to_string(&c), path_to_string(&b)];
    assert_eq!(state.resolve_folders(&raw).unwrap_err().0, 403);
    assert_eq!(state.persist_json(), before);
    state.remove_folder(None, b.to_str().unwrap()).unwrap();
    assert_eq!(state.active_roots(), [a, c]);
}

#[test]
fn authorized_aliases_preserve_identity_and_failed_edits_are_atomic() {
    let (_dir, [a, b, c]) = directories();
    let alias = a.with_file_name("alias");
    symlink(&a, &alias).unwrap();
    let mut state =
        WorkspaceRegistryState::<Local>::new(a.clone(), vec![path_to_string(&c)], BTreeMap::new());
    let before = state.persist_json();
    let id = state.snapshot().workspace_id;
    assert!(state
        .edit_folders(alias.to_str(), vec![c], Some("Renamed"))
        .is_err());
    assert_eq!(state.persist_json(), before);
    let raw = [
        path_to_string(&b),
        path_to_string(&alias),
        path_to_string(&a),
    ];
    let roots = state.resolve_folders(&raw).unwrap();
    assert!(state
        .edit_folders(alias.to_str(), roots, Some("Renamed"))
        .unwrap());
    assert_eq!(state.snapshot().workspace_id, id);
    assert_eq!(state.snapshot_dto().workspaces[0].name, "Renamed");
    assert_eq!(state.active_roots(), [b.clone(), a]);
    state.remove_folder(None, alias.to_str().unwrap()).unwrap();
    assert_eq!(state.active_roots(), [b]);
}
