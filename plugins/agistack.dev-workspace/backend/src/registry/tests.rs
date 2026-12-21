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

#[test]
fn bot_offers_saved_profiles_folders_and_only_live_worktrees() {
    let (_dir, [a, b, c]) = directories();
    let linked = a.with_file_name("linked");
    let git = |args: &[&str]| {
        let status = agistack_workspace_policy::git::command(&a)
            .args(args)
            .output()
            .unwrap();
        assert!(status.status.success(), "{:?}", args);
    };
    git(&["init", "-b", "main"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "test",
    ]);
    git(&["worktree", "add", "-b", "other", linked.to_str().unwrap()]);
    let mut state = WorkspaceRegistryState::<Local>::new(a.clone(), vec![], BTreeMap::new());
    let original_id = state.snapshot().workspace_id;
    state.add_folder(None, b.clone(), false).unwrap();
    state.switch_workspace(c.clone(), None);
    let choices = state.bot_choices();
    let rows = choices["candidates"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows
        .iter()
        .any(|r| r["current"] == true && r["binding"]["folders"][0]["path"] == json!(c)));
    assert!(rows
        .iter()
        .any(|r| r["binding"]["workspace_id"] == original_id
            && r["binding"]["folders"][0]["path"] == json!(b)));
    let tree = rows
        .iter()
        .find(|r| r["binding"]["folders"][0]["path"] == json!(linked))
        .unwrap();
    assert_eq!(tree["binding"]["folders"][0]["source_root"], json!(a));
    assert_eq!(tree["binding"]["folders"][0]["branch"], "other");
    fs::remove_dir(&b).unwrap();
    symlink(&c, &b).unwrap();
    git(&["worktree", "remove", linked.to_str().unwrap()]);
    let refreshed = state.bot_choices();
    let current = refreshed["candidates"].as_array().unwrap();
    assert_eq!(current.len(), 2);
    assert_eq!(state.current_root(), c);
}

#[tokio::test]
async fn bot_rechecks_membership_and_the_pinned_checkout_across_ui_switches() {
    use crate::routes::selection::bot_snapshot;
    use std::sync::{Arc, RwLock};
    let (_dir, [a, b, c]) = directories();
    let mut state = WorkspaceRegistryState::<Local>::new(a.clone(), vec![], BTreeMap::new());
    state.add_folder(None, b.clone(), false).unwrap();
    let registry = Arc::new(RwLock::new(state));
    let choices = bot_snapshot(&registry, None).await.unwrap();
    let row = choices["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["binding"]["folders"][0]["path"] == json!(b))
        .unwrap();
    let selected = Some(&row["binding"]);
    {
        let mut state = registry.write().unwrap();
        state.switch_workspace(c.clone(), None);
        state.revision += 1;
    }
    let checked = bot_snapshot(&registry, selected).await.unwrap();
    assert_eq!(checked["id"], row["id"]);
    assert_ne!(checked["binding"]["revision"], row["binding"]["revision"]);
    assert_eq!(registry.read().unwrap().current_root(), c);
    fs::rename(&b, b.with_file_name("old-b")).unwrap();
    fs::create_dir(&b).unwrap();
    assert_ne!(
        bot_snapshot(&registry, selected).await.unwrap()["id"],
        row["id"]
    );
    {
        let mut state = registry.write().unwrap();
        state
            .remove_folder(a.to_str(), b.to_str().unwrap())
            .unwrap();
        state.revision += 1;
    }
    assert!(bot_snapshot(&registry, selected).await.is_err());
}
