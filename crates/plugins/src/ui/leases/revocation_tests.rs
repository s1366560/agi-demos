//! Exercise real signed UI graphs and late publication failures. The path
//! itself and its lock fit NAME_MAX. The atomic writer's UUID suffix does not.
use super::test_support::*;
use super::*;
use std::fs;

async fn windows(root: &Path) -> (Arc<PluginManager>, UiLeaseOwner, [String; 2]) {
    let pm = manager(root, "cloud");
    trust_publisher(root, &pm);
    let owner = UiLeaseOwner::new("project", &PrincipalContext::local_desktop(), "login");
    install(root, &pm, "1.0.0").await;
    let old = acquire(&pm, &owner, "old").await.unwrap();
    install(root, &pm, "2.0.0").await;
    let current = acquire(&pm, &owner, "current").await.unwrap();
    drop(pm);
    let mut pm = Arc::try_unwrap(manager(root, "cloud")).ok().unwrap();
    let blocked = pm.profile_dir.join(format!("{}.yaml", "a".repeat(230)));
    fs::copy(&pm.patch_path, &blocked).unwrap();
    pm.patch_path = blocked;
    let pm = Arc::new(pm);
    pm.bootstrap_all(&[]).await;
    assert_eq!(pm.list_ui_leases(&owner).await.unwrap().len(), 2);
    (pm, owner, [old.lease_id, current.lease_id])
}

#[tokio::test]
async fn late_save_failure_keeps_both_window_bindings() {
    let dir = tempfile::tempdir().unwrap();
    let (pm, owner, keys) = windows(dir.path()).await;
    let revision = pm.patch_revision().unwrap();
    for action in ["toggle", "batch", "uninstall"] {
        let error = match action {
            "toggle" => pm.toggle_plugin(ID, false, false).await.unwrap_err(),
            "batch" => pm
                .toggle_plugins_at_revision(vec![(ID.into(), false)], revision)
                .await
                .unwrap_err(),
            _ => {
                let job = pm.enqueue_uninstall(ID).unwrap();
                pm.tasks()
                    .wait_for(&job.id, 10_000)
                    .await
                    .unwrap()
                    .error
                    .unwrap()
            }
        };
        assert!(error.contains("CONFIG_SAVE_FAILED"), "{error}");
        assert_eq!(pm.patch_revision().unwrap(), revision);
        assert!(pm.runtime().plugin_registry().is_active(ID));
        for (i, key) in keys.iter().enumerate() {
            let row = pm
                .ui_lease(&owner, key, Some(&PrincipalContext::local_desktop()))
                .await
                .unwrap_or_else(|e| panic!("{action}: {e:?}"));
            let rev = &row.modules[0].1.revision;
            let (_, bytes) = pm
                .ui_lease_asset(&owner, key, ID, rev, "ui/main.mjs")
                .await
                .unwrap();
            assert!(String::from_utf8(bytes)
                .unwrap()
                .contains(&format!("{}.0.0", i + 1)));
        }
    }
}

#[tokio::test]
async fn uninstall_restores_leases_after_ledger_write_fails_and_patch_is_undone() {
    let root = tempfile::tempdir().unwrap();
    let (first, owner, _) = windows(root.path()).await;
    drop(first);
    let mut pm = Arc::try_unwrap(manager(root.path(), "cloud")).ok().unwrap();
    let blocked = pm.profile_dir.join(format!("{}.json", "b".repeat(230)));
    fs::copy(&pm.ledger_path, &blocked).unwrap();
    pm.ledger_path = blocked;
    let pm = Arc::new(pm);
    pm.bootstrap_all(&[]).await;
    let patch = fs::read(&pm.patch_path).unwrap();
    let leases = fs::read(&pm.ui_leases.path).unwrap();
    let job = pm.enqueue_uninstall(ID).unwrap();
    let result = pm.tasks().wait_for(&job.id, 10_000).await.unwrap();
    assert!(result.error.unwrap().contains("agipkg: "));
    assert_eq!(fs::read(&pm.patch_path).unwrap(), patch);
    assert_eq!(fs::read(&pm.ui_leases.path).unwrap(), leases);
    assert_eq!(pm.list_ui_leases(&owner).await.unwrap().len(), 2);
}

#[tokio::test]
async fn failed_permission_change_does_not_restore_windows() {
    let dir = tempfile::tempdir().unwrap();
    let (pm, owner, _) = windows(dir.path()).await;
    let error = pm
        .apply_profile_patch_at_revision(
            vec![crate::manager::PluginRowChange {
                row_id: ID.into(),
                enabled: Some(false),
                granted_permissions: Some(vec![]),
                ..Default::default()
            }],
            pm.patch_revision().unwrap(),
        )
        .await
        .unwrap_err();
    assert!(error.contains("CONFIG_SAVE_FAILED"), "{error}");
    assert!(pm.list_ui_leases(&owner).await.unwrap().is_empty());
}

#[tokio::test]
async fn no_lease_returns_on_uncertain_recovery_or_lost_authority() {
    for fault in [
        "recovery",
        "marker",
        "ledger",
        "publisher",
        "leases",
        "revision",
    ] {
        let root = tempfile::tempdir().unwrap();
        let (pm, _, _) = windows(root.path()).await;
        let _profile = pm.lock_profile().await.unwrap();
        let undo = pm.stage_ui_revocation([ID]).unwrap();
        assert!(pm.ui_leases.read().unwrap().is_empty());
        let mut error = "CONFIG_SAVE_FAILED";
        match fault {
            "recovery" => error = crate::config::commit::RECOVERY_PENDING,
            "marker" => fs::write(pm.patch_path.with_extension("rollback"), b"pending").unwrap(),
            "ledger" => fs::write(&pm.ledger_path, b"{}").unwrap(),
            "publisher" => {
                fs::write(pm.profile_dir.join("trusted_publishers.json"), b"[]").unwrap()
            }
            "leases" => fs::write(&pm.ui_leases.path, b"{ }").unwrap(),
            "revision" => fs::write(&pm.patch_path, b"version: 2\nrevision: 100\n").unwrap(),
            _ => unreachable!(),
        }
        pm.restore_ui_revocation(undo, error).unwrap();
        assert!(pm.ui_leases.read().unwrap().is_empty(), "{fault}");
    }
}

#[tokio::test]
async fn concurrent_close_runs_after_compensation_and_cannot_be_undone() {
    let root = tempfile::tempdir().unwrap();
    let (pm, owner, keys) = windows(root.path()).await;
    let profile = pm.lock_profile().await.unwrap();
    let undo = pm.stage_ui_revocation([ID]).unwrap();
    let close = pm.release_ui_leases(&owner, Some(&keys[0]));
    tokio::pin!(close);
    assert!(futures::poll!(&mut close).is_pending());
    pm.restore_ui_revocation(undo, "CONFIG_SAVE_FAILED")
        .unwrap();
    drop(profile);
    close.await.unwrap();
    let remaining = pm.list_ui_leases(&owner).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].lease_id, keys[1]);
}
