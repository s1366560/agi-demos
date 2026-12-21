//! Stop the test subprocess without running destructors. Reopen the actual
//! profile in a new kernel and check both the active guest and the grant patch.
use super::*;
use crate::{agipkg, PluginInstallRequest, PluginTaskStatus};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PluginManifestV2, PluginRuntimeKind};
use std::{process::Command, sync::Arc};

const ID: &str = "demo.restart";
const ROOT: &str = "AGISTACK_TEST_PARALLEL_ROOT";
const POINT: &str = "AGISTACK_TEST_PARALLEL_POINT";

pub(crate) fn interrupt(profile: &Path, point: &str) {
    if std::env::var(POINT).as_deref() == Ok(point)
        && std::env::var_os(ROOT)
            .is_some_and(|root| Path::new(&root).join("profiles/cloud") == profile)
    {
        std::process::exit(86);
    }
}

fn manager(root: &Path) -> Arc<PluginManager> {
    PluginManager::new(
        "cloud",
        root,
        HostKernel::new("cloud"),
        Arc::new(WasmtimePtcRuntime::new()),
    )
}

async fn install(pm: &Arc<PluginManager>, root: &Path, version: &str) {
    let stage = root.join("stage");
    fs::create_dir_all(&stage).unwrap();
    let mut manifest =
        PluginManifestV2::new(ID, "Restart", version, PluginRuntimeKind::Declarative);
    manifest.schema_version = "2.1".into();
    manifest.runtime.parallel = true;
    manifest.permissions.required = vec!["event:publish:demo.*".into()];
    if version == "2.0.0" {
        // Narrowing the grant also changes the persisted patch.
        manifest.permissions.optional = std::mem::take(&mut manifest.permissions.required);
    }
    fs::write(
        stage.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let pkg = root.join("restart.agipkg");
    agipkg::pack(&stage, &pkg).unwrap();
    agipkg::sign(&pkg, &root.join("publisher.key")).unwrap();
    let job = pm
        .enqueue_install(PluginInstallRequest {
            spec: pkg.display().to_string(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let done = pm.tasks().wait_for(&job.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
}

fn trusted_manager(root: &Path) -> Arc<PluginManager> {
    let pm = manager(root);
    let key = root.join("publisher.key");
    agipkg::keygen(&key).unwrap();
    fs::write(
        pm.profile_dir.join("trusted_publishers.json"),
        serde_json::json!([fs::read_to_string(key.with_extension("pub"))
            .unwrap()
            .trim()])
        .to_string(),
    )
    .unwrap();
    pm
}

// Match disk_package_for: the UI holds a patch read guard before looking
// up the installed package. Never block on the inner locks on regression.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pending_upgrade_allows_ui_reader_to_finish() {
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pm = trusted_manager(root);
    install(&pm, root, "1.0.0").await;
    let reader = pm.clone();
    let (ready, held) = tokio::sync::oneshot::channel();
    let ui = tokio::task::spawn_blocking(move || {
        let patch = reader.patch.read().unwrap();
        ready.send(()).unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while reader.patch.try_read().is_ok() {
            assert!(
                Instant::now() < until,
                "upgrade did not queue for publication"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        let packages = reader.packages.try_read().expect("UI blocked by upgrade");
        let ledger = reader
            .ledger
            .try_read()
            .expect("release blocked by upgrade");
        assert_eq!(packages[ID].manifest.version, "1.0.0");
        assert_eq!(ledger.packages[ID].version, "1.0.0");
        assert_eq!(ledger.parallel[ID].revision, patch.revision);
    });
    held.await.unwrap();
    install(&pm, root, "2.0.0").await;
    ui.await.unwrap();
    assert_eq!(pm.disk_package_for(ID).unwrap().manifest.version, "2.0.0");
    assert_eq!(
        pm.parallel_entry(ID).unwrap().1,
        pm.patch_revision().unwrap()
    );
}

#[tokio::test]
async fn parallel_publication_survives_process_exit() {
    if let Some(root) = std::env::var_os(ROOT) {
        let root = Path::new(&root);
        let pm = manager(root);
        pm.bootstrap_all(&[]).await;
        install(&pm, root, "2.0.0").await;
        panic!("crash point not reached");
    }
    for point in ["artifact", "patch", "ledger"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let pm = trusted_manager(root);
        install(&pm, root, "1.0.0").await;
        let first = pm.parallel_entry(ID).unwrap();
        pm.kernel().dispose().await;
        drop(pm);
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["parallel_publication_survives_process_exit", "--nocapture"])
            .env(ROOT, root)
            .env(POINT, point)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(86), "{point}");
        let reopened = manager(root);
        reopened.bootstrap_all(&[]).await;
        let committed = point == "ledger";
        let (digest, revision) = reopened.parallel_entry(ID).unwrap();
        assert_eq!(revision, reopened.patch_revision().unwrap());
        assert_eq!(revision, first.1 + u64::from(committed));
        assert_eq!(digest == first.0, !committed);
        let active = reopened.kernel().active_manifest(ID).unwrap();
        assert_eq!(active.version, if committed { "2.0.0" } else { "1.0.0" });
        assert_eq!(
            reopened.kernel().permissions().plugin_grants(ID),
            ["event:publish:demo.*"]
        );
        assert!(!reopened.patch_path.with_extension("rollback").exists());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overview_bursts_do_not_wait_for_a_staged_upgrade() {
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let pm = trusted_manager(dir.path());
    install(&pm, dir.path(), "1.0.0").await;
    let before = pm.list_plugins_versioned().await.unwrap();
    assert_eq!(before.0[0].version, "1.0.0");

    // Keep the same exclusive profile guard as a real upgrade. The renderer
    // must be able to release every HTTP connection before verification ends.
    // Model a reader arriving after the installer queues for the profile,
    // but before it has captured the read view.
    let occupied = pm.lock_profile().await.unwrap();
    let mut install_lock = std::pin::pin!(pm.lock_install_profile(true));
    let mut racing_reader = std::pin::pin!(pm.list_plugins_versioned());
    assert!(futures::poll!(&mut install_lock).is_pending());
    assert!(futures::poll!(&mut racing_reader).is_pending());
    drop(occupied);
    let updating = install_lock.await.unwrap();
    let mut requests = tokio::task::JoinSet::new();
    for _ in 0..32 {
        let manager = pm.clone();
        requests.spawn(async move { manager.list_plugins_versioned().await.unwrap() });
    }
    tokio::time::timeout(Duration::from_secs(3), async {
        assert_eq!(racing_reader.await.unwrap(), before);
        while let Some(result) = requests.join_next().await {
            assert_eq!(result.unwrap(), before);
        }
    })
    .await
    .expect("overview requests occupied all renderer connections");
    // A failed or cancelled install never leaves a snapshot behind.
    drop(updating);
    let mut tx = pm.begin_patch(None).unwrap();
    tx.next.set_enabled(ID, false, true);
    pm.publish_patch(tx).unwrap();
    assert_eq!(pm.list_plugins_versioned().await.unwrap().1, before.1 + 1);
    // At publication the view must be gone, even before the profile
    // unlocks. A new reader must observe the committed revision.
    let updating = pm.lock_install_profile(true).await.unwrap();
    let tx = pm.begin_patch(Some(before.1 + 1)).unwrap();
    {
        let mut publication = pm.lock_install_publication().unwrap();
        let next = publication.ledger.clone();
        publication.publish(tx, next).unwrap();
    }
    let mut at_commit = std::pin::pin!(pm.list_plugins_versioned());
    assert!(futures::poll!(&mut at_commit).is_pending());
    drop(updating);
    assert_eq!(at_commit.await.unwrap().1, before.1 + 2);
    install(&pm, dir.path(), "2.0.0").await;
    let (views, revision) = pm.list_plugins_versioned().await.unwrap();
    assert_eq!(views[0].version, "2.0.0");
    assert_eq!(revision, before.1 + 3);
}
