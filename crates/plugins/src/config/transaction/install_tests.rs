use super::*;
use crate::InstalledVersionRecord;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use std::sync::Arc;

const ID: &str = "test.install";

fn interrupt_install(root: &Path, save_ledger: bool) -> std::path::PathBuf {
    let manager = PluginManager::new(
        "desktop",
        root,
        HostKernel::new("desktop"),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let mut previous = manager.begin_patch(None).unwrap();
    previous.next.set_enabled(ID, false, true);
    manager.publish_patch(previous).unwrap();
    let mut tx = manager.begin_patch(None).unwrap();
    let defaults: Vec<String> = vec!["event:publish:demo".into(), "storage:journal:self".into()];
    let allowed = vec![defaults[0].clone()];
    tx.next
        .set_granted_permissions(ID, allowed.clone(), &defaults);
    let mut next = InstalledVersionsLedger::default();
    next.packages.insert(
        ID.into(),
        InstalledVersionRecord {
            plugin_id: ID.into(),
            version: "2.0.0".into(),
            previous_version: Some("1.0.0".into()),
            source: "local".into(),
            installed_at_ms: 1,
            updated_at_ms: 2,
            sha256: "digest".into(),
            package_trust: None,
        },
    );
    let crash = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        manager.publish(
            tx,
            Some(&mut || {
                if save_ledger {
                    next.save(&manager.ledger_path)?;
                }
                panic!("simulated interruption during installation")
            }),
            Some(&serde_json::to_vec_pretty(&next).unwrap()),
        )
    }));
    assert!(crash.is_err());

    manager.patch_path.clone()
}

#[test]
fn restart_after_install_ledger_write_retains_restricted_grants_and_disabled_row() {
    let root = tempfile::tempdir().unwrap();
    let path = interrupt_install(root.path(), true);
    // v1 did not need an explicit override. Reapplying that patch now
    // would silently grant the additional v2 capability.
    let defaults = vec!["event:publish:demo".into(), "storage:journal:self".into()];
    let restarted = ProfileState::try_load(&path).unwrap();
    assert!(!restarted.is_enabled(ID, true));
    assert_eq!(
        restarted.granted_permissions_for(ID, &defaults),
        ["event:publish:demo"]
    );
    assert_eq!(restarted.revision, 2);
    assert!(!path.with_extension("rollback").exists());
    assert_eq!(
        ProfileState::try_load(&path).unwrap().current,
        restarted.current
    );
}

#[test]
fn restart_before_ledger_write_restores_previous_revision_and_disabled_row() {
    let root = tempfile::tempdir().unwrap();
    let path = interrupt_install(root.path(), false);
    let restarted = ProfileState::try_load(&path).unwrap();
    assert!(!restarted.is_enabled(ID, true));
    assert_eq!(restarted.revision, 1);
    assert!(!path.with_extension("rollback").exists());
}

#[test]
fn inconsistent_install_files_fail_closed_without_overwriting_more_recent_settings() {
    for damaged in [
        "profile.patch.yaml",
        "installed-versions.json",
        "profile.patch.rollback",
    ] {
        let root = tempfile::tempdir().unwrap();
        let path = interrupt_install(root.path(), true);
        let file = path.with_file_name(damaged);
        if file == path {
            let mut newer = ProfilePatchFile::try_load(&path).unwrap();
            newer.revision += 1;
            newer.set_enabled(ID, true, true);
            newer.save(&path).unwrap();
        } else {
            fs::write(file, b"\0agistack-install-v1\0invalid").unwrap();
        }
        let bytes = fs::read(&path).unwrap();
        assert!(ProfileState::try_load(&path).is_err());
        assert_eq!(ProfileState::load(&path).version, 0);
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(path.with_extension("rollback").exists());
    }
}
