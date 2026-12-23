//! Signed Rightbar process isolation, UI-lease independence, crash recovery and lease drain tests.
use super::{fixture::SignedPackage, PROCESS_TEST};
use agistack_plugins::{
    ui::{UiLeaseOwner, UiLeaseRequest},
    PluginManager, PluginTaskStatus,
};
use agistack_runtime::*;
use serde_json::{json, Value};

const RIGHTBAR_ID: &str = "agistack.rightbar";

fn layout_request(tenant: &str, width: &str) -> PluginHttpRequest {
    PluginHttpRequest {
        method: "GET".into(),
        plugin_id: RIGHTBAR_ID.into(),
        relative_path: "/layout".into(),
        full_path: format!("/api/v1/p/{RIGHTBAR_ID}/layout"),
        path_params: Default::default(),
        query: [("width".into(), width.into())].into(),
        headers: Default::default(),
        body: vec![],
        principal: PrincipalContext::anonymous(tenant),
        trace_id: String::new(),
    }
}

fn rightbar_fixture() -> SignedPackage {
    let pkg = SignedPackage::from_env(
        "AGISTACK_TEST_RIGHTBAR",
        include_str!("../../../../plugins/agistack.rightbar/agistack-plugin.toml"),
        &[(
            "ui/client.mjs",
            "export const Rightbar = () => null; export const Bottom = () => null;",
        )],
    );
    assert!(pkg.manifest.runtime.is_process());
    pkg
}

async fn snapshot(manager: &PluginManager, step: &str) -> Value {
    let row = manager
        .list_plugins()
        .await
        .into_iter()
        .find(|r| r.id == RIGHTBAR_ID)
        .unwrap();
    assert!(row.enabled);
    let execution = row.execution.unwrap();
    if execution.state == "running" {
        assert!(execution.last_start_ms.is_some());
        assert!(execution.last_start_reason.is_some());
    }
    json!({"step": step, "state": execution.state, "starts": execution.start_count})
}

#[tokio::test]
#[ignore = "requires the signed Rightbar guest and Plugin Host built by make wasm"]
async fn rightbar_process_lifecycle_crash_recovery_and_lease_drain() {
    let _exclusive = PROCESS_TEST.lock().await;
    let mut pkg = rightbar_fixture();
    let mut record = Vec::new();
    {
        let first = HostKernel::new("cloud");
        let manager = pkg.manager(&first);
        let task = pkg.install(&manager, &pkg.manifest, true).await;
        assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
        record.push(snapshot(&manager, "installed").await);
        #[cfg(target_os = "linux")]
        linux::expect_workers(0).await;
        first.dispose().await;
    }

    let kernel = HostKernel::new("cloud");
    let manager = pkg.manager(&kernel);
    manager.bootstrap_installed_plugins().await;
    let assembly = manager.ui_assembly().await;
    let slot = assembly
        .slots
        .iter()
        .find(|s| s.plugin_id == RIGHTBAR_ID && s.slot.slot == "workspace.rightbar")
        .expect("rightbar slot visible after restore");
    let entry_url = slot.module_url.clone().expect("rightbar module_url");
    assert!(assembly
        .slots
        .iter()
        .any(|s| s.plugin_id == RIGHTBAR_ID && s.slot.slot == "workspace.bottom"));
    record.push(snapshot(&manager, "restarted_with_visible_slots").await);

    // Acquiring the UI lease and reading its client bundle must NOT start a backend worker.
    let principal = PrincipalContext::anonymous("tenant-a");
    let owner = UiLeaseOwner::new("default", &principal, "browser-session-1");
    let lease = manager
        .acquire_ui_lease(
            &owner,
            &principal,
            UiLeaseRequest {
                plugin_id: RIGHTBAR_ID,
                scope: "root",
                entry: &entry_url,
                expected_lease_id: None,
                session_id: None,
            },
        )
        .await
        .unwrap();
    let rev = lease
        .modules
        .iter()
        .find(|(id, _)| id == RIGHTBAR_ID)
        .unwrap()
        .1
        .revision
        .clone();
    let (_mime, asset_bytes) = manager
        .ui_lease_asset(&owner, &lease.lease_id, RIGHTBAR_ID, &rev, "ui/client.mjs")
        .await
        .unwrap();
    assert!(!asset_bytes.is_empty());
    record.push(snapshot(&manager, "ui_mounted_without_backend").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;

    let layout = kernel
        .routes()
        .match_route(RIGHTBAR_ID, "GET", "/layout")
        .unwrap()
        .handler;

    // Revoking route permission denies calls without starting any worker.
    let grants = kernel.permissions().plugin_grants(RIGHTBAR_ID);
    kernel.permissions().revoke_plugin_grants(RIGHTBAR_ID);
    assert_eq!(layout(layout_request("tenant-a", "768")).await.status, 403);
    record.push(snapshot(&manager, "denied").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;
    kernel.permissions().set_plugin_grants(RIGHTBAR_ID, grants);

    // 100 concurrent calls share one tenant worker and isolate per-request outputs.
    futures::future::join_all((0..100).map(|i| {
        let layout = &layout;
        async move {
            let (width, expected_status, expected_body) = match i % 4 {
                0 => ("200", 200, "1"),
                1 => ("512", 200, "2"),
                2 => ("900", 200, "3"),
                _ => ("invalid", 400, "null"),
            };
            let response = layout(layout_request("tenant-a", width)).await;
            assert_eq!(response.status, expected_status, "request {i}");
            assert_eq!(
                std::str::from_utf8(response.body.as_bytes().unwrap()).unwrap(),
                expected_body
            );
        }
    }))
    .await;
    record.push(snapshot(&manager, "100_simultaneous_calls").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(1).await;

    // A second tenant gets its own isolated worker process.
    let second = layout(layout_request("tenant-b", "768")).await;
    assert_eq!(second.status, 200);
    assert_eq!(second.body.as_bytes().unwrap(), b"3");
    record.push(snapshot(&manager, "second_tenant").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(2).await;

    // Upgrade while an older execution binding and UI lease remain active,
    // verify old and new workers coexist and old worker drains when released.
    let binding = kernel
        .events()
        .bind_execution(&ScopePath::Global, &principal)
        .unwrap();
    let (original, revision) = manager.parallel_entry(RIGHTBAR_ID).unwrap();
    pkg.bytes.extend_from_slice(b"\x00\x09\x08build-v2");
    let upgraded = pkg.install(&manager, &pkg.manifest, true).await;
    assert_eq!(upgraded.status, PluginTaskStatus::Done, "{upgraded:?}");
    let (replacement, next) = manager.parallel_entry(RIGHTBAR_ID).unwrap();
    assert_ne!(replacement, original);
    assert!(next > revision);
    assert!(kernel.has_retired_executions(RIGHTBAR_ID));
    assert_eq!(layout(layout_request("tenant-a", "768")).await.status, 403);
    assert_eq!(
        binding
            .run(layout(layout_request("tenant-a", "768")))
            .await
            .status,
        200
    );
    record.push(snapshot(&manager, "upgraded_dormant").await);

    let current = kernel
        .routes()
        .match_route(RIGHTBAR_ID, "GET", "/layout")
        .unwrap()
        .handler;
    assert_eq!(current(layout_request("tenant-a", "512")).await.status, 200);
    record.push(snapshot(&manager, "upgraded_active").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(3).await;

    // Releasing the old UI lease and dropping the old binding reclaims both old tenant workers.
    manager
        .release_ui_leases(&owner, Some(&lease.lease_id))
        .await
        .unwrap();
    drop(binding);
    assert!(!kernel.has_retired_executions(RIGHTBAR_ID));
    #[cfg(target_os = "linux")]
    linux::expect_workers(1).await;

    // Roll back to the original digest and confirm the replaced worker is reaped.
    let rollback = manager.enqueue_rollback(RIGHTBAR_ID, next).unwrap();
    let restored = manager
        .tasks()
        .wait_for(&rollback.id, 90_000)
        .await
        .unwrap();
    assert_eq!(restored.status, PluginTaskStatus::Done, "{restored:?}");
    assert_eq!(manager.parallel_entry(RIGHTBAR_ID).unwrap().0, original);
    assert_eq!(current(layout_request("tenant-a", "512")).await.status, 403);
    record.push(snapshot(&manager, "rolled_back").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;

    // Crash recovery & sliding restart limit on the restored generation.
    #[cfg(target_os = "linux")]
    {
        let active = kernel
            .routes()
            .match_route(RIGHTBAR_ID, "GET", "/layout")
            .unwrap()
            .handler;
        assert_eq!(active(layout_request("tenant-a", "768")).await.status, 200);
        linux::expect_workers(1).await;
        for crash in 1..=4 {
            linux::kill_worker();
            linux::expect_workers(0).await;
            linux::expect_failed(&manager).await;
            let reply = active(layout_request("tenant-a", "768")).await;
            if crash <= 3 {
                assert_eq!(reply.status, 200, "crash recovery {crash}");
                linux::expect_workers(1).await;
                assert_eq!(snapshot(&manager, "recovered").await["starts"], crash + 1);
            } else {
                assert_eq!(reply.status, 503, "restart limit exceeded");
                linux::expect_workers(0).await;
            }
        }
        let row = manager
            .list_plugins()
            .await
            .into_iter()
            .find(|r| r.id == RIGHTBAR_ID)
            .unwrap();
        let execution = row.execution.unwrap();
        assert_eq!(execution.state, "failed");
        assert_eq!(execution.last_error.as_deref(), Some("restart_limit"));
        assert_eq!(execution.start_count, 4);
    }

    kernel.dispose().await;
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;

    let recorded: Vec<Value> =
        serde_json::from_str(include_str!("rightbar_lifecycle.json")).unwrap();
    assert_eq!(record, recorded);
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::fixture::workers;
    use super::RIGHTBAR_ID;
    use agistack_plugins::PluginManager;
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    pub(super) async fn expect_workers(count: usize) {
        timeout(Duration::from_secs(5), async {
            while workers().len() != count {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("expected {count} workers, found {:?}", workers()));
    }

    pub(super) async fn expect_failed(manager: &PluginManager) {
        timeout(Duration::from_secs(5), async {
            loop {
                let row = manager
                    .list_plugins()
                    .await
                    .into_iter()
                    .find(|r| r.id == RIGHTBAR_ID)
                    .unwrap();
                if row.execution.is_some_and(|e| {
                    e.state == "failed" && e.last_error.as_deref() == Some("worker_exited")
                }) {
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("supervisor did not observe worker exit");
    }

    pub(super) fn kill_worker() {
        let children = workers();
        assert_eq!(children.len(), 1);
        let pid = children.first().unwrap();
        let status = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .status()
            .unwrap();
        assert!(status.success());
    }
}
