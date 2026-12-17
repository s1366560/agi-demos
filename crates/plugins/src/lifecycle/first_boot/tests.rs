use super::*;
use std::fs;
fn manager(path: &Path) -> Arc<PluginManager> {
    PluginManager::new(
        "desktop",
        path,
        agistack_runtime::HostKernel::new("desktop"),
        Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()),
    )
}

#[test]
fn seeds_match_exact_id_and_semver() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(dir.join("agistack.bot-acp-1.0.0.agipkg"), []).unwrap();
    assert_eq!(find_seed_archive(dir, "agistack.bot"), None);
    for version in ["0.9.0", "0.10.0", "1.0.0-rc.1"] {
        fs::write(dir.join(format!("agistack.bot-{version}.agipkg")), []).unwrap();
    }
    assert_eq!(
        find_seed_archive(dir, "agistack.bot"),
        Some(dir.join("agistack.bot-0.10.0.agipkg"))
    );
}

#[tokio::test]
async fn skip_never_makes_retry_available() {
    let dir = tempfile::tempdir().unwrap();
    let pm = manager(dir.path());
    let id = "agistack.bot";
    fs::write(dir.path().join(format!("{id}.agipkg")), []).unwrap();
    assert!(
        pm.provision_default_plugins(&[id.into()], Some(dir.path()), true)
            .await
            .completed
    );
    assert!(pm.retry_first_boot().await.completed);
    assert!(!pm.marker_path().exists());
}

#[tokio::test]
async fn incomplete_marker_cannot_be_completed_by_an_orphan_directory() {
    let dir = tempfile::tempdir().unwrap();
    let pm = manager(dir.path());
    let id = "agistack.bot";
    let state = BootstrapState {
        status: BootstrapStatus::Running,
        requested_plugins: vec![id.into()],
        ..Default::default()
    };
    fs::write(pm.marker_path(), serde_json::to_vec(&state).unwrap()).unwrap();
    fs::create_dir(pm.installed_dir.join(id)).unwrap();
    let resumed = manager(dir.path())
        .provision_default_plugins(&[id.into()], None, false)
        .await;
    assert_eq!(resumed.status, BootstrapStatus::Failed);
    assert!(resumed.failed_plugins.contains_key(id));
}

#[tokio::test]
async fn unreadable_marker_blocks_automatic_changes() {
    let dir = tempfile::tempdir().unwrap();
    let pm = manager(dir.path());
    fs::write(pm.marker_path(), "{").unwrap();
    let state = pm.provision_default_plugins(&[], None, false).await;
    assert_eq!(state.status, BootstrapStatus::Failed);
    assert_eq!(fs::read_to_string(pm.marker_path()).unwrap(), "{");
}
