use super::*;
use agistack_runtime::{HostKernel, PluginManifestV2, PluginRuntimeKind, ZeroPrivilegePlugin};

#[test]
fn activity_is_aggregated_without_tenant_ids_or_worker_payloads() {
    let stats = ProcessStats::default();
    assert_eq!(stats.snapshot().state, "dormant");
    stats.starting("first-tenant", "request");
    assert_eq!(stats.snapshot().state, "starting");
    stats.running("first-tenant");
    assert_eq!(
        stats.snapshot().last_start_reason.as_deref(),
        Some("request")
    );
    assert!(stats.snapshot().last_start_ms.is_some());

    stats.starting("second-tenant", "private request body");
    stats.failed("second-tenant", "stderr containing private settings");
    let view = stats.snapshot();
    assert_eq!(view.state, "running");
    assert_eq!(view.start_count, 2);
    assert_eq!(view.last_start_reason, None);
    assert_eq!(view.last_error.as_deref(), Some("worker_error"));
    let serialized = serde_json::to_string(&view).unwrap();
    assert!(!serialized.contains("tenant"));
    assert!(!serialized.contains("private"));

    stats.stopping("first-tenant");
    assert_eq!(stats.snapshot().state, "stopping");
    stats.dormant("first-tenant");
    assert_eq!(stats.snapshot().state, "failed");
    stats.starting("second-tenant", "restart");
    stats.running("second-tenant");
    stats.failed("second-tenant", "worker_exited");
    let view = stats.snapshot();
    assert_eq!(view.last_start_reason.as_deref(), Some("restart"));
    assert_eq!(view.last_error.as_deref(), Some("worker_exited"));
    assert_eq!(view.start_count, 3);
    stats.dormant("second-tenant");
    assert_eq!(stats.snapshot().state, "dormant");
}

#[test]
fn overlapping_starts_keep_the_latest_reason_and_duration_together() {
    let stats = ProcessStats::default();
    stats.starting("a", "request");
    stats.starting("b", "restart");
    stats.running("a");
    let view = stats.snapshot();
    assert_eq!(view.last_start_reason.as_deref(), Some("restart"));
    assert_eq!(view.last_start_ms, None);
    stats.failed("b", "timeout");
    assert!(stats.snapshot().last_start_ms.is_some());

    stats.running("a");
    stats.record_timeout();
    assert_eq!(stats.snapshot().state, "running");
    assert_eq!(stats.snapshot().last_error.as_deref(), Some("timeout"));
    assert_eq!(stats.native_promotions(), 0);
    stats.promoted();
    assert_eq!(stats.native_promotions(), 1);
}

const ROW: &str = "example.worker";

#[derive(Default)]
struct Probe {
    diagnostics: ProcessDiagnostics,
    mounts: Mutex<Vec<ProcessStats>>,
}

#[async_trait::async_trait]
impl ZeroPrivilegePlugin for Probe {
    fn manifest(&self) -> PluginManifestV2 {
        PluginManifestV2::new(ROW, "Worker", "1.0.0", PluginRuntimeKind::NativeModule)
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let stats = self.diagnostics.mount(host)?;
        self.mounts.lock().unwrap().push(stats);
        Ok(())
    }
}

#[tokio::test]
async fn only_the_current_published_mount_can_change_diagnostics() {
    let kernel = HostKernel::new("test");
    let probe = Arc::new(Probe::default());
    let mount = || kernel.mount_plugin(probe.clone(), None, None);
    let snapshot = || probe.diagnostics.snapshot(ROW);
    mount().await.unwrap();
    let original = probe.mounts.lock().unwrap()[0].clone();
    original.starting("tenant", "request");
    original.running("tenant");
    for commit in [false, true] {
        let batch = kernel.defer_lifecycle([ROW].into_iter()).unwrap();
        batch
            .view()
            .run(async {
                kernel.unload_plugin(ROW, false).await.unwrap();
                mount().await.unwrap();
            })
            .await;
        assert_eq!(snapshot().unwrap().state, "running");
        if commit {
            let publish = batch.commit();
            // Registry publication precedes asynchronous on_published callbacks.
            assert!(snapshot().is_none());
            publish.await;
        } else {
            batch.rollback().await;
            assert_eq!(snapshot().unwrap().state, "running");
        }
    }
    original.failed("tenant", "timeout");
    let current = snapshot().unwrap();
    assert_eq!(current.state, "dormant");
    assert_eq!(current.start_count, 0);
    assert_eq!(current.last_error, None);
    kernel.unload_plugin(ROW, false).await.unwrap();
    assert!(snapshot().is_none());
    assert!(probe.diagnostics.0.lock().unwrap().is_empty());
    kernel.dispose().await;
}
