//! State-machine and concurrency consistency regression tests for Stage 2B durable mode
//! transitions (addressing PR #295 Codex P1 `5052306087` and P2 `5052306094`):
//! 1. Unresolved durable create intents & writable-volume reservations block mode downgrades
//!    even when zero session leases exist, and only permit switching once reconciled.
//! 2. Concurrent session provisioning and `/configure` mode switches are serialized so a
//!    rejected transition never leaves persisted KV or live manager state partially updated.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use agistack_plugin_sdk::native::{PluginHttpBody, PluginHttpRequest};
use agistack_runtime::{
    HostKernel, PrincipalContext, SandboxExecRequest, SandboxExecResult, SandboxFsRequest,
    SandboxFsResult,
};
use agistack_sandbox_docker::DockerHardeningPolicy;
use agistack_sandbox_provider::{
    generate_scoped_volume_id, BoundCloudSandboxHandle, CloudSandboxProvider, ProviderHealth,
    SandboxCreateSpec, SandboxInstance, SandboxProviderCapabilities, SandboxProviderError,
    SandboxProviderResult, SandboxState, VolumeMountSpec, WorkspacePersistenceMode,
};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::sync::Notify;

use super::*;

fn body_json(resp: agistack_plugin_sdk::native::PluginHttpResponse) -> Value {
    let bytes = match resp.body {
        PluginHttpBody::Bytes(b) => b,
        PluginHttpBody::Stream(_) => panic!("expected buffered body"),
    };
    serde_json::from_slice(&bytes).expect("valid json body")
}

async fn call_route(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> agistack_plugin_sdk::native::PluginHttpResponse {
    let matched = kernel
        .routes()
        .match_route("agistack.cloud-sandbox", method, path)
        .unwrap_or_else(|| panic!("route {method} {path} must exist"));
    (matched.handler)(PluginHttpRequest {
        method: method.into(),
        plugin_id: "agistack.cloud-sandbox".into(),
        relative_path: path.into(),
        full_path: format!("/api/v1/p/agistack.cloud-sandbox{path}"),
        query: Default::default(),
        headers: Default::default(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        path_params: Default::default(),
        principal: PrincipalContext::system(),
        trace_id: String::new(),
    })
    .await
}

/// Synthetic provider double exercising pending durable intents and concurrent provisioning.
struct SyntheticDurableProvider {
    id: String,
    fail_create: AtomicBool,
    gate_entered: Option<Arc<Notify>>,
    gate_release: Option<Arc<Notify>>,
    durable_capable: bool,
}

#[async_trait]
impl CloudSandboxProvider for SyntheticDurableProvider {
    fn provider_id(&self) -> &str {
        &self.id
    }

    fn display_name(&self) -> &str {
        "Synthetic Provider"
    }

    fn capabilities(&self) -> SandboxProviderCapabilities {
        SandboxProviderCapabilities {
            hardware_isolated: self.durable_capable,
            supports_pause_resume: false,
            supports_snapshots: false,
            supports_remote_fs: true,
            supports_egress_policy: false,
            supports_persistent_session: true,
            supports_volumes: self.durable_capable,
            supports_volume_v2_private_data: self.durable_capable,
            supports_volume_hot_attach: false,
            supports_volume_content_read: false,
            supports_durable_workspace: self.durable_capable,
        }
    }

    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        Ok(ProviderHealth {
            provider_id: self.id.clone(),
            healthy: true,
            latency_ms: 1,
            message: "ok".into(),
        })
    }

    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        if let Some(entered) = &self.gate_entered {
            entered.notify_one();
        }
        if let Some(release) = &self.gate_release {
            release.notified().await;
        }
        if self.fail_create.load(Ordering::SeqCst) {
            return Err(SandboxProviderError::Unavailable(
                self.id.clone(),
                "synthetic create pending outcome".into(),
            ));
        }
        Ok(SandboxInstance {
            sandbox_id: format!("sbx-{}-{}", spec.tenant_id, spec.session_id),
            provider_id: self.id.clone(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: spec.template_id.unwrap_or_else(|| "base".into()),
            state: SandboxState::Running,
            endpoint: None,
            access_token: None,
            workdir: "/workspace".into(),
            created_at_ms: 1,
            last_used_at_ms: 1,
            volume_mounts: spec.volume_mounts,
            backend: Some("synthetic".into()),
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: spec.metadata,
        })
    }

    async fn get_sandbox(
        &self,
        _sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        Ok(None)
    }

    async fn list_sandboxes(
        &self,
        _tenant_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<SandboxInstance>> {
        Ok(Vec::new())
    }

    async fn list_remote_sandboxes(&self) -> SandboxProviderResult<Vec<SandboxInstance>> {
        Ok(Vec::new())
    }

    async fn exec(
        &self,
        _sandbox_id: &str,
        _req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        Ok(SandboxExecResult {
            exit_code: 0,
            stdout: "ok\n".into(),
            stderr: String::new(),
            stdout_truncated: false,
            stderr_truncated: false,
            timed_out: false,
            cancelled: false,
            duration_ms: 1,
            backend: Some("synthetic".into()),
            denial: None,
        })
    }

    async fn fs_op(
        &self,
        _sandbox_id: &str,
        _req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        Ok(SandboxFsResult {
            ok: true,
            exists: true,
            is_dir: false,
            size_bytes: 0,
            modified_ms: 0,
            entries: Vec::new(),
            content_base64: None,
            error: None,
        })
    }

    async fn destroy_sandbox(&self, _sandbox_id: &str) -> SandboxProviderResult<()> {
        Ok(())
    }
}

#[tokio::test]
async fn unresolved_durable_create_blocks_mode_downgrade_until_reconciled() {
    let kernel = HostKernel::new("cloud");
    let provider = Arc::new(SyntheticDurableProvider {
        id: "synth-durable".into(),
        fail_create: AtomicBool::new(true),
        gate_entered: None,
        gate_release: None,
        durable_capable: true,
    });
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
            .with_extra_provider(Arc::clone(&provider) as Arc<dyn CloudSandboxProvider>);
    kernel
        .mount_plugin(
            factory.build(),
            Some(json!({
                "active_provider": "synth-durable",
                "persistence_mode": "durable_volume",
                "fallback_enabled": false
            })),
            None,
        )
        .await
        .unwrap();

    // Persist initial durable config so KV reflects durable_volume cleanly.
    assert_eq!(
        call_route(
            &kernel,
            "POST",
            "/configure",
            Some(json!({
                "active_provider": "synth-durable",
                "persistence_mode": "durable_volume",
                "fallback_enabled": false
            })),
        )
        .await
        .status,
        200
    );

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let vol_id = generate_scoped_volume_id("t1", "p-pending-mode").unwrap();
    bound
        .0
        .bind_session_volume_mounts(
            "t1",
            "s-pending",
            vec![VolumeMountSpec {
                volume_id: vol_id,
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();

    // Ambiguous create failure leaves zero leases, one unresolved pending durable create,
    // and one held writable-volume reservation.
    let err = bound
        .0
        .ensure_session_sandbox("t1", "s-pending", None, None)
        .await
        .err()
        .expect("synthetic create unavailable must fail closed");
    assert!(matches!(err, SandboxProviderError::Unavailable(_, _)));
    assert!(bound.0.list_leases(None).is_empty());
    assert!(bound.0.has_pending_durable_create("t1", "s-pending"));
    assert_eq!(bound.0.pending_durable_create_count(), 1);
    assert_eq!(bound.0.writable_volume_owner_count(), 1);

    // Direct manager downgrade also fails closed while pending create & writer reservation exist.
    assert!(matches!(
        bound
            .0
            .set_persistence_mode(WorkspacePersistenceMode::EphemeralLocalDev),
        Err(SandboxProviderError::Conflict(_))
    ));

    // Downgrading to ephemeral_local_dev MUST be rejected with 409 while pending create exists.
    let downgrade = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "persistence_mode": "ephemeral_local_dev" })),
    )
    .await;
    assert_eq!(
        downgrade.status, 409,
        "unresolved durable create intent must block downgrade to ephemeral_local_dev"
    );
    assert_eq!(
        bound.0.persistence_mode(),
        WorkspacePersistenceMode::DurableVolume
    );
    let stored = kernel
        .storage_port()
        .unwrap()
        .get_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.get("persistence_mode").and_then(Value::as_str),
        Some("durable_volume"),
        "rejected downgrade must leave persisted persistence_mode unchanged"
    );

    // Once reconciled cleanly, downgrade succeeds and live + persisted state both switch.
    bound
        .0
        .reconcile_pending_durable_create("t1", "s-pending", true)
        .await
        .unwrap();
    assert!(!bound.0.has_pending_durable_create("t1", "s-pending"));

    let downgrade_ok = call_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({ "persistence_mode": "ephemeral_local_dev" })),
    )
    .await;
    assert_eq!(downgrade_ok.status, 200);
    assert_eq!(
        bound.0.persistence_mode(),
        WorkspacePersistenceMode::EphemeralLocalDev
    );
    let stored_after = kernel
        .storage_port()
        .unwrap()
        .get_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored_after.get("persistence_mode").and_then(Value::as_str),
        Some("ephemeral_local_dev")
    );
}

#[tokio::test]
async fn concurrent_provisioning_and_configure_keep_live_and_persisted_mode_atomic() {
    let kernel = Arc::new(HostKernel::new("cloud"));
    let gate_entered = Arc::new(Notify::new());
    let gate_release = Arc::new(Notify::new());
    let eph_provider = Arc::new(SyntheticDurableProvider {
        id: "synth-eph".into(),
        fail_create: AtomicBool::new(false),
        gate_entered: Some(Arc::clone(&gate_entered)),
        gate_release: Some(Arc::clone(&gate_release)),
        durable_capable: false,
    });
    let durable_provider = Arc::new(SyntheticDurableProvider {
        id: "synth-durable".into(),
        fail_create: AtomicBool::new(false),
        gate_entered: None,
        gate_release: None,
        durable_capable: true,
    });
    let factory =
        CloudSandboxFactory::new("agistack/execd:latest", DockerHardeningPolicy::default())
            .with_extra_provider(Arc::clone(&eph_provider) as Arc<dyn CloudSandboxProvider>)
            .with_extra_provider(Arc::clone(&durable_provider) as Arc<dyn CloudSandboxProvider>);
    kernel
        .mount_plugin(
            factory.build(),
            Some(json!({
                "active_provider": "synth-eph",
                "persistence_mode": "ephemeral_local_dev",
                "fallback_enabled": false
            })),
            None,
        )
        .await
        .unwrap();

    // Seed initial persisted state as ephemeral_local_dev + synth-eph.
    assert_eq!(
        call_route(
            &kernel,
            "POST",
            "/configure",
            Some(json!({
                "active_provider": "synth-eph",
                "persistence_mode": "ephemeral_local_dev",
                "fallback_enabled": false
            })),
        )
        .await
        .status,
        200
    );

    let (_meta, bound) = kernel
        .active_sandbox_provider_handle::<BoundCloudSandboxHandle>()
        .unwrap();
    let mgr_for_prov = Arc::clone(&bound.0);
    let prov_task = tokio::spawn(async move {
        mgr_for_prov
            .ensure_session_sandbox("t1", "s-race", None, None)
            .await
    });

    // Wait until provisioning is actively in flight inside create_sandbox (zero leases yet).
    gate_entered.notified().await;
    assert!(bound.0.list_leases(None).is_empty());

    // Concurrently attempt to switch to durable_volume + synth-durable while provisioning runs.
    let kernel_for_cfg = Arc::clone(&kernel);
    let cfg_task = tokio::spawn(async move {
        call_route(
            &kernel_for_cfg,
            "POST",
            "/configure",
            Some(json!({
                "active_provider": "synth-durable",
                "persistence_mode": "durable_volume",
                "fallback_enabled": false
            })),
        )
        .await
    });

    // Give /configure a brief turn so without synchronization it would race ahead of provisioning.
    tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    gate_release.notify_one();

    let prov_res = prov_task.await.unwrap();
    assert!(
        prov_res.is_ok(),
        "in-flight provisioning must complete cleanly"
    );

    let cfg_resp = cfg_task.await.unwrap();
    assert_eq!(
        cfg_resp.status, 409,
        "mode switch concurrent with active provisioning must serialize and reject with 409"
    );

    // Live state and persisted KV MUST remain 100% consistent (ephemeral_local_dev + synth-eph).
    assert_eq!(
        bound.0.persistence_mode(),
        WorkspacePersistenceMode::EphemeralLocalDev
    );
    assert_eq!(bound.0.active_provider_id(), "synth-eph");

    let status_dto = body_json(call_route(&kernel, "GET", "/status", None).await);
    assert_eq!(status_dto["persistence_mode"], "ephemeral_local_dev");
    assert_eq!(status_dto["active_provider"], "synth-eph");

    let stored = kernel
        .storage_port()
        .unwrap()
        .get_value(
            "default",
            "agistack.cloud-sandbox",
            STORAGE_KEY_RUNTIME_CONFIG,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.get("persistence_mode").and_then(Value::as_str),
        Some("ephemeral_local_dev"),
        "rejected concurrent mode switch MUST NOT leave durable_volume persisted in KV"
    );
    assert_eq!(
        stored.get("active_provider").and_then(Value::as_str),
        Some("synth-eph"),
        "rejected concurrent mode switch MUST NOT leave new active_provider persisted in KV"
    );
}
