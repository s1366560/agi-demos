//! Exercise the signed, installed plugin via the same scoped handler as the HTTP host.
use super::{
    fixture::{request, Agent, Observer, ID},
    PROCESS_TEST,
};
use agistack_plugins::{PluginManager, PluginTaskStatus};
use agistack_ptc_wasm::process::MAX_IN_FLIGHT;
use agistack_runtime::*;
use async_trait::async_trait;
use futures::future::BoxFuture;
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::sync::Notify;

async fn snapshot(manager: &PluginManager, step: &str) -> Value {
    let row = manager
        .list_plugins()
        .await
        .into_iter()
        .find(|r| r.id == ID)
        .unwrap();
    assert!(row.enabled);
    let execution = row.execution.unwrap();
    if execution.state == "running" {
        assert!(execution.last_start_ms.is_some());
        assert!(execution.last_start_reason.is_some());
    }
    json!({"step": step, "state": execution.state, "starts": execution.start_count})
}

async fn install(observer: &Observer, kernel: &HostKernel) -> Arc<PluginManager> {
    let manager = observer.manager(kernel);
    let task = observer.install(&manager, &observer.manifest, true).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    manager
}

// Reuse the warm, signed guest from the provider cutover. A Wasm custom
// section changes the artifact digest while keeping the version and ABI
// identical. A version string alone must never select a worker or rollback.
pub(super) async fn replace_and_rollback(
    observer: &mut Observer,
    kernel: &HostKernel,
    manager: &Arc<PluginManager>,
) {
    let handler = || {
        kernel
            .routes()
            .match_route(ID, "GET", "/audit")
            .unwrap()
            .handler
    };
    let req = || request("/audit", "tenant-a");
    let binding = kernel
        .events()
        .bind_execution(&ScopePath::Global, &req().principal)
        .unwrap();
    let old = handler();
    let (original, revision) = manager.parallel_entry(ID).unwrap();
    observer.bytes.extend_from_slice(b"\x00\x09\x08build-v2");
    let installed = observer.install(manager, &observer.manifest, true).await;
    assert_eq!(installed.status, PluginTaskStatus::Done, "{installed:?}");
    let (replacement, next) = manager.parallel_entry(ID).unwrap();
    assert_ne!(replacement, original);
    assert!(next > revision);
    assert!(kernel.has_retired_executions(ID));
    assert_eq!(old(req()).await.status, 403);
    assert_eq!(binding.run(old(req())).await.status, 200);
    assert_eq!(snapshot(manager, "new_build").await["starts"], 0);
    let current = handler();
    assert_eq!(current(req()).await.status, 200);
    assert_eq!(snapshot(manager, "new_build_active").await["starts"], 1);
    #[cfg(target_os = "linux")]
    linux::expect_workers(2).await;
    drop(binding);
    assert!(!kernel.has_retired_executions(ID));
    #[cfg(target_os = "linux")]
    linux::expect_workers(1).await;

    assert!(manager.enqueue_rollback(ID, revision).is_err());
    let task = manager.enqueue_rollback(ID, next).unwrap();
    let restored = manager.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(restored.status, PluginTaskStatus::Done, "{restored:?}");
    let (digest, restored_revision) = manager.parallel_entry(ID).unwrap();
    assert_eq!(digest, original);
    assert!(restored_revision > next);
    assert_eq!(current(req()).await.status, 403);
    assert_eq!(old(req()).await.status, 403);
    assert_eq!(snapshot(manager, "rolled_back").await["starts"], 0);
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;
}

#[tokio::test]
#[ignore = "requires the signed process guest and Plugin Host built by make wasm"]
async fn recorded_process_lifecycle_and_concurrent_cold_start() {
    let _exclusive = PROCESS_TEST.lock().await;
    let observer = Observer::new();
    let mut record = Vec::new();
    {
        let first = HostKernel::new("cloud");
        first
            .mount_plugin(Arc::new(Agent), None, None)
            .await
            .unwrap();
        let manager = install(&observer, &first).await;
        record.push(snapshot(&manager, "installed").await);
        first.dispose().await;
    }

    let kernel = HostKernel::new("cloud");
    kernel
        .mount_plugin(Arc::new(Agent), None, None)
        .await
        .unwrap();
    let manager = observer.manager(&kernel);
    manager.bootstrap_installed_plugins().await;
    let assembly = manager.ui_assembly().await;
    assert!(assembly
        .views
        .iter()
        .any(|v| v.plugin_id == ID && v.module_url.is_some()));
    assert_eq!(assembly.on_demand_views, [format!("{ID}:observability")]);
    assert!(assembly.commands.iter().any(|c| c.plugin_id == ID));
    record.push(snapshot(&manager, "restarted_with_visible_contributions").await);

    let audit = kernel
        .routes()
        .match_route(ID, "GET", "/audit")
        .unwrap()
        .handler;
    let mut oversized = request("/audit", "tenant-a");
    oversized.body.resize(2 * 1024 * 1024, 0);
    assert_eq!(audit(oversized).await.status, 413);
    assert_eq!(snapshot(&manager, "oversized").await["starts"], 0);
    let grants = kernel.permissions().plugin_grants(ID);
    kernel.permissions().revoke_plugin_grants(ID);
    assert_eq!(audit(request("/audit", "tenant-a")).await.status, 403);
    record.push(snapshot(&manager, "denied").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;
    kernel.permissions().set_plugin_grants(ID, grants);

    // Different subjects and payloads detect accidentally shared results and
    // misrouted callbacks when many clients wait on a single process launch.
    futures::future::join_all((0..100).map(|i| {
        let audit = &audit;
        async move {
            let mut req = request("/audit", "tenant-a");
            let user = format!("member-{i}");
            let kind = format!("type-{i}");
            req.principal.user_id.clone_from(&user);
            req.query.insert("kind".into(), kind.clone());
            let response = audit(req).await;
            assert_eq!(response.status, 200, "request {i}");
            let body: Value = serde_json::from_slice(response.body.as_bytes().unwrap()).unwrap();
            assert_eq!(body["tenant"], "tenant-a");
            assert_eq!(body["user"], user);
            assert_eq!(body["payload"]["kind"], kind);
        }
    }))
    .await;
    record.push(snapshot(&manager, "100_simultaneous_calls").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(1).await;

    let second = audit(request("/audit", "tenant-b")).await;
    assert_eq!(second.status, 200);
    let body: Value = serde_json::from_slice(second.body.as_bytes().unwrap()).unwrap();
    assert_eq!(body["tenant"], "tenant-b");
    record.push(snapshot(&manager, "second_tenant").await);
    #[cfg(target_os = "linux")]
    linux::expect_workers(2).await;

    manager.toggle_plugin(ID, false, false).await.unwrap();
    assert!(kernel.routes().match_route(ID, "GET", "/audit").is_none());
    assert_eq!(audit(request("/audit", "tenant-a")).await.status, 403);
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;
    manager.toggle_plugin(ID, true, false).await.unwrap();
    record.push(snapshot(&manager, "re_enabled").await);
    // A cached handler cannot start a new generation.
    assert_eq!(audit(request("/audit", "tenant-a")).await.status, 403);
    let current = kernel
        .routes()
        .match_route(ID, "GET", "/audit")
        .unwrap()
        .handler;
    assert_eq!(current(request("/audit", "tenant-a")).await.status, 200);
    record.push(snapshot(&manager, "fresh_generation").await);

    // This runtime has one executor thread. Yield exactly once during cold
    // startup, then revoke the route while leaving the event capability live.
    let mut pending = current(request("/audit", "tenant-revoked"));
    assert!(futures::poll!(pending.as_mut()).is_pending());
    let grants = kernel.permissions().plugin_grants(ID);
    kernel.permissions().set_plugin_grants(
        ID,
        grants
            .iter()
            .filter(|g| *g != "route:register:/audit")
            .cloned(),
    );
    assert_eq!(pending.await.status, 403);
    assert!(!kernel
        .events()
        .recent_events(Some("tenant-revoked"), 10)
        .iter()
        .any(|e| e.source_plugin == ID && e.topic == "agent.audit.list"));
    kernel.permissions().set_plugin_grants(ID, grants);

    let task = manager.enqueue_uninstall(ID).unwrap();
    let done = manager.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    assert!(!manager.list_plugins().await.iter().any(|r| r.id == ID));
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;
    kernel.dispose().await;

    let recorded: Vec<Value> =
        serde_json::from_str(include_str!("process_lifecycle.json")).unwrap();
    assert_eq!(record, recorded);
}

#[derive(Default)]
struct Blocked {
    calls: AtomicUsize,
    cancelled: AtomicUsize,
    entered: Notify,
    resume: Notify,
}

impl Blocked {
    async fn wait_for_callback(&self, pending: &mut BoxFuture<'static, PluginHttpResponse>) {
        tokio::select! {
            _ = self.entered.notified() => (),
            reply = pending => panic!("expected blocked callback, got {}", reply.status),
        }
    }
}

// An interrupted HTTP request must drop its pending host callback, even when
// the provider would wait forever. Never release it from the test itself.
struct InProgress<'a>(&'a AtomicUsize);

impl Drop for InProgress<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct BlockingAgent(Arc<Blocked>);

#[async_trait]
impl ZeroPrivilegePlugin for BlockingAgent {
    fn manifest(&self) -> PluginManifestV2 {
        Agent.manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let blocked = self.0.clone();
        host.events_handle(
            "agent.audit.list",
            Arc::new(move |event| {
                let blocked = blocked.clone();
                Box::pin(async move {
                    blocked.calls.fetch_add(1, Ordering::SeqCst);
                    if event.payload["kind"] == "hold" {
                        let _guard = InProgress(&blocked.cancelled);
                        blocked.entered.notify_one();
                        std::future::pending::<()>().await;
                    }
                    if event.payload["kind"] == "pause" {
                        blocked.entered.notify_one();
                        blocked.resume.notified().await;
                    }
                    Ok(json!({"handled": true}))
                })
            }),
        )
    }
}

#[tokio::test]
#[ignore = "requires the signed process guest and Plugin Host built by make wasm"]
async fn dropped_http_requests_cancel_callbacks_and_worker_crashes_are_rate_limited() {
    let _exclusive = PROCESS_TEST.lock().await;
    let observer = Observer::new();
    let kernel = HostKernel::new("cloud");
    let blocked = Arc::new(Blocked::default());
    kernel
        .mount_plugin(Arc::new(BlockingAgent(blocked.clone())), None, None)
        .await
        .unwrap();
    let manager = install(&observer, &kernel).await;
    #[cfg(target_os = "linux")]
    linux::expect_workers(0).await;
    let audit = kernel
        .routes()
        .match_route(ID, "GET", "/audit")
        .unwrap()
        .handler;
    let call = |kind: &str| {
        let mut req = request("/audit", "tenant-a");
        req.query.insert("kind".into(), kind.into());
        audit(req)
    };

    // More cancellations than slots also detect leaks on the worker side.
    let mut first = call("hold");
    blocked.wait_for_callback(&mut first).await;
    #[cfg(target_os = "linux")]
    let original = super::fixture::workers();
    drop(first);
    for _ in 0..MAX_IN_FLIGHT {
        let mut pending = call("hold");
        blocked.wait_for_callback(&mut pending).await;
        drop(pending);
    }
    assert_eq!(blocked.cancelled.load(Ordering::SeqCst), MAX_IN_FLIGHT + 1);
    // Even a successful provider response cannot be delivered if its
    // consumer lost the corresponding grant while the request was running.
    let mut pending = call("pause");
    blocked.wait_for_callback(&mut pending).await;
    let grants = kernel.permissions().plugin_grants(ID);
    kernel.permissions().set_plugin_grants(
        ID,
        grants
            .iter()
            .filter(|grant| *grant != "event:request:agent.audit.list")
            .cloned(),
    );
    blocked.resume.notify_one();
    assert_eq!(pending.await.status, 403);
    kernel.permissions().set_plugin_grants(ID, grants);
    assert_eq!(call("normal").await.status, 200);
    assert_eq!(blocked.calls.load(Ordering::SeqCst), MAX_IN_FLIGHT + 3);
    assert_eq!(snapshot(&manager, "still_running").await["starts"], 1);

    #[cfg(target_os = "linux")]
    {
        assert_eq!(super::fixture::workers(), original);
        // Each crash fails the in-flight call. Only a new HTTP request is
        // allowed to launch its replacement, at most three times per window.
        for crash in 1..=4 {
            let before = blocked.calls.load(Ordering::SeqCst);
            let mut pending = call("hold");
            blocked.wait_for_callback(&mut pending).await;
            linux::kill_worker();
            assert_eq!(pending.await.status, 503);
            linux::expect_workers(0).await;
            assert_eq!(
                blocked.cancelled.load(Ordering::SeqCst),
                MAX_IN_FLIGHT + 1 + crash
            );
            assert_eq!(blocked.calls.load(Ordering::SeqCst), before + 1);
            let next = call("normal").await;
            if crash <= 3 {
                assert_eq!(next.status, 200);
                linux::expect_workers(1).await;
                assert_eq!(blocked.calls.load(Ordering::SeqCst), before + 2);
                assert_eq!(snapshot(&manager, "recovered").await["starts"], crash + 1);
            } else {
                assert_eq!(next.status, 503);
                linux::expect_workers(0).await;
                assert_eq!(blocked.calls.load(Ordering::SeqCst), before + 1);
            }
        }
        let row = manager
            .list_plugins()
            .await
            .into_iter()
            .find(|r| r.id == ID)
            .unwrap();
        let execution = row.execution.unwrap();
        assert_eq!(execution.state, "failed");
        assert_eq!(execution.last_error.as_deref(), Some("restart_limit"));
        assert_eq!(execution.start_count, 4);
    }
    kernel.dispose().await;
}

#[cfg(target_os = "linux")]
mod linux {
    use super::super::fixture::workers;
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
