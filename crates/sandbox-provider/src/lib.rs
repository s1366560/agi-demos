//! Pluggable cloud sandbox infrastructure SPI and drivers for AGI Stack.
//!
//! Provides:
//! - [`CloudSandboxProvider`] SPI & [`SandboxProviderRegistry`]
//! - [`CubeSandboxProvider`]: TencentCloud/CubeSandbox (E2B-compatible MicroVM + `envd`) driver
//! - [`DockerCloudSandboxProvider`]: Hardened per-session Docker container driver
//! - [`SessionSandboxManager`] & [`BoundCloudSandboxHandle`]: per-session lifecycle + hot-switching
//! - [`MockCloudSandboxProvider`]: deterministic isolated tempdir provider for tests

pub mod cubesandbox;
mod cubesandbox_config;
mod cubesandbox_http;
mod cubesandbox_parse;
pub mod docker_provider;
pub mod mock_provider;
pub mod provider;
pub mod provider_workspace;
mod session_durable;
mod session_fallback;
mod session_lifecycle;
pub mod session_manager;
mod session_transition;
pub mod workspace_reconcile;

pub use cubesandbox::{CubeSandboxConfig, CubeSandboxProvider};
pub use docker_provider::{DockerCloudSandboxConfig, DockerCloudSandboxProvider};
pub use mock_provider::MockCloudSandboxProvider;
pub use provider::{
    CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderRegistry,
    SandboxProviderResult, SandboxState,
};
pub use provider_workspace::{
    ensure_durable_workdir_mount, generate_scoped_volume_id, validate_vm_snapshot_name,
    validate_volume_id, validate_volume_mount_path, validate_volume_mounts,
    validate_volume_private_data, verify_durable_volume_mounts_contract, volume_id_matches_scope,
    RemotePersistenceStatus, VmSnapshotCreateSpec, VmSnapshotInfo, VmSnapshotMode,
    VolumeAttachSpec, VolumeContentUrl, VolumeContentUrlSpec, VolumeCreateSpec, VolumeInfo,
    VolumeMountSpec, WorkspacePersistenceMode, MAX_VM_SNAPSHOT_NAME_LEN, MAX_VOLUME_ID_LEN,
    MAX_VOLUME_PRIVATE_DATA_BYTES,
};
pub use session_manager::{
    BoundCloudSandboxHandle, DegradationCallback, DegradationEvent, SandboxFallbackStatus,
    SandboxLifecycleMode, SessionSandboxConfig, SessionSandboxLease, SessionSandboxManager,
    DEFAULT_FALLBACK_COOLDOWN_MS,
};
pub use session_transition::{RuntimeManagerSnapshot, RuntimeTransitionGuard};
pub use workspace_reconcile::{
    apply_workspace_create_metadata, reconcile_readonly_create_intent_stateful,
    reconcile_workspace_attachments, reconcile_workspace_attachments_stateful, PendingCreateIntent,
    ReadOnlyIntentReconcileRequest, ReconcileClearReason, ReconcileProgress,
    WorkspaceReconcileOutcome, WorkspaceReconcileRequest, META_ACCESS_MODE, META_CREATE_INTENT_ID,
    META_LEASE_EPOCH, META_PROJECT_ID, META_TENANT_ID, META_VOLUME_ID, META_WORKSPACE_ID,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use agistack_runtime::{SandboxExecRequest, SandboxFsOp, SandboxFsRequest};
    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use base64::Engine;
    use serde_json::{json, Value};
    use tokio::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct MockCubeState {
        sandboxes: HashMap<String, Value>,
        files: HashMap<String, Vec<u8>>,
        last_host_header: Option<String>,
        paused: Vec<String>,
    }

    async fn spawn_mock_cubesandbox() -> (String, u16, Arc<Mutex<MockCubeState>>) {
        let state = Arc::new(Mutex::new(MockCubeState::default()));
        let app = Router::new()
            .route(
                "/sandboxes",
                get(|State(st): State<Arc<Mutex<MockCubeState>>>| async move {
                    let g = st.lock().await;
                    Json(g.sandboxes.values().cloned().collect::<Vec<_>>())
                })
                .post(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, Json(body): Json<Value>| async move {
                        let id = format!("cube-{}", uuid::Uuid::new_v4().simple());
                        let tpl = body
                            .get("templateID")
                            .and_then(Value::as_str)
                            .unwrap_or("base")
                            .to_string();
                        let resp = json!({
                            "sandboxID": id,
                            "templateID": tpl,
                            "envdAccessToken": "tok-cube-secret",
                            "domain": "cube.local"
                        });
                        st.lock().await.sandboxes.insert(id, resp.clone());
                        (StatusCode::CREATED, Json(resp))
                    },
                ),
            )
            .route(
                "/sandboxes/{id}",
                get(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, Path(id): Path<String>| async move {
                        let g = st.lock().await;
                        let Some(sbx) = g.sandboxes.get(&id) else {
                            return (
                                StatusCode::NOT_FOUND,
                                Json(json!({ "message": "not found" })),
                            );
                        };
                        let state = if g.paused.contains(&id) {
                            "paused"
                        } else {
                            "running"
                        };
                        (
                            StatusCode::OK,
                            Json(json!({
                                "sandboxID": id,
                                "templateID": sbx.get("templateID").and_then(Value::as_str).unwrap_or("base"),
                                "state": state,
                            })),
                        )
                    },
                )
                .delete(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, Path(id): Path<String>| async move {
                        st.lock().await.sandboxes.remove(&id);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                "/sandboxes/{id}/pause",
                post(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, Path(id): Path<String>| async move {
                        st.lock().await.paused.push(id);
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                "/sandboxes/{id}/resume",
                post(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, Path(id): Path<String>| async move {
                        st.lock().await.paused.retain(|p| p != &id);
                        StatusCode::OK
                    },
                ),
            )
            .route(
                "/health",
                get(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, headers: HeaderMap| async move {
                        if let Some(h) = headers.get("host").and_then(|v| v.to_str().ok()) {
                            st.lock().await.last_host_header = Some(h.to_string());
                        }
                        if headers
                            .get("x-access-token")
                            .and_then(|v| v.to_str().ok())
                            != Some("tok-cube-secret")
                        {
                            return StatusCode::UNAUTHORIZED;
                        }
                        StatusCode::NO_CONTENT
                    },
                ),
            )
            .route(
                "/process.Process/Start",
                post(|Json(body): Json<Value>| async move {
                    let cmd = body["process"]["args"][2]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    Json(json!({
                        "exitCode": 0,
                        "stdout": format!("ran: {cmd}"),
                        "stderr": ""
                    }))
                }),
            )
            .route(
                "/files",
                get(
                    |State(st): State<Arc<Mutex<MockCubeState>>>,
                     Query(q): Query<HashMap<String, String>>| async move {
                        let path = q.get("path").cloned().unwrap_or_default();
                        match st.lock().await.files.get(&path).cloned() {
                            Some(bytes) => (StatusCode::OK, bytes),
                            None => (StatusCode::NOT_FOUND, Vec::new()),
                        }
                    },
                )
                .post(
                    |State(st): State<Arc<Mutex<MockCubeState>>>,
                     Query(q): Query<HashMap<String, String>>,
                     body: axum::body::Bytes| async move {
                        let path = q.get("path").cloned().unwrap_or_default();
                        st.lock().await.files.insert(path, body.to_vec());
                        StatusCode::OK
                    },
                ),
            )
            .route(
                "/filesystem.Filesystem/ListDir",
                post(
                    |State(st): State<Arc<Mutex<MockCubeState>>>, Json(_body): Json<Value>| async move {
                        let entries: Vec<Value> = st
                            .lock()
                            .await
                            .files
                            .iter()
                            .map(|(p, b)| {
                                json!({
                                    "name": p.rsplit('/').next().unwrap_or(p),
                                    "path": p,
                                    "type": "file",
                                    "size": b.len()
                                })
                            })
                            .collect();
                        Json(json!({ "entries": entries }))
                    },
                ),
            )
            .with_state(Arc::clone(&state));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (
            format!("http://127.0.0.1:{}", addr.port()),
            addr.port(),
            state,
        )
    }

    #[tokio::test]
    async fn cubesandbox_provider_lifecycle_exec_and_fs_over_proxy() {
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::unrestricted(),
            || async {
                let (api_url, port, state) = spawn_mock_cubesandbox().await;
                let cfg = CubeSandboxConfig {
                    api_url,
                    api_key: Some("cube-test-key".into()),
                    domain: "cube.local".into(),
                    proxy_node_ip: Some("127.0.0.1".into()),
                    proxy_port: port,
                    proxy_scheme: Some("http".into()),
                    default_template_id: "agistack-dev".into(),
                    ..Default::default()
                };
                let provider = CubeSandboxProvider::new(cfg).unwrap();
                let health = provider.health_check().await.unwrap();
                assert!(health.healthy);

                let inst = provider
                    .create_sandbox(SandboxCreateSpec {
                        tenant_id: "t1".into(),
                        session_id: "s1".into(),
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                assert_eq!(inst.provider_id, "cubesandbox");
                assert_eq!(inst.state, SandboxState::Running);

                // Verify virtual host header routing via proxy_node_ip.
                let expected_host = format!("49983-{}.cube.local", inst.sandbox_id);
                assert_eq!(
                    state.lock().await.last_host_header.as_deref(),
                    Some(expected_host.as_str())
                );

                let exec_res = provider
                    .exec(
                        &inst.sandbox_id,
                        SandboxExecRequest {
                            command: "echo".into(),
                            args: vec!["hello-cube".into()],
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap();
                assert_eq!(exec_res.exit_code, 0);
                assert!(exec_res.stdout.contains("hello-cube"));

                let b64 = base64::engine::general_purpose::STANDARD.encode(b"cube file content");
                provider
                    .fs_op(
                        &inst.sandbox_id,
                        SandboxFsRequest {
                            op: SandboxFsOp::WriteFile,
                            path: "notes.txt".into(),
                            session_id: Some("s1".into()),
                            sandbox_id: None,
                            provider: None,
                            content_base64: Some(b64.clone()),
                            recursive: false,
                        },
                    )
                    .await
                    .unwrap();

                let read_res = provider
                    .fs_op(
                        &inst.sandbox_id,
                        SandboxFsRequest {
                            op: SandboxFsOp::ReadFile,
                            path: "notes.txt".into(),
                            session_id: Some("s1".into()),
                            sandbox_id: None,
                            provider: None,
                            content_base64: None,
                            recursive: false,
                        },
                    )
                    .await
                    .unwrap();
                assert!(read_res.ok);
                assert_eq!(read_res.content_base64.as_deref(), Some(b64.as_str()));

                provider.pause_sandbox(&inst.sandbox_id).await.unwrap();
                assert!(state.lock().await.paused.contains(&inst.sandbox_id));
                let resumed = provider.resume_sandbox(&inst.sandbox_id).await.unwrap();
                assert_eq!(resumed.state, SandboxState::Running);

                provider.destroy_sandbox(&inst.sandbox_id).await.unwrap();
                assert!(state.lock().await.sandboxes.is_empty());
            },
        )
        .await;
    }

    #[tokio::test]
    async fn session_manager_reuses_sandbox_and_hot_switches_provider() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let provider_a = Arc::new(MockCloudSandboxProvider::with_id(
            "provider-a",
            "Provider A",
            dir_a.path().to_path_buf(),
        ));
        let provider_b = Arc::new(MockCloudSandboxProvider::with_id(
            "provider-b",
            "Provider B",
            dir_b.path().to_path_buf(),
        ));
        let registry = SandboxProviderRegistry::new();
        let manager =
            SessionSandboxManager::new(registry, provider_a, SessionSandboxConfig::default());

        let b64 = base64::engine::general_purpose::STANDARD.encode(b"persisted across turns");
        manager
            .fs_op_for_session(
                "tenant-1",
                Some("sess-1"),
                SandboxFsRequest {
                    op: SandboxFsOp::WriteFile,
                    path: "hello.txt".into(),
                    session_id: Some("sess-1".into()),
                    sandbox_id: None,
                    provider: None,
                    content_base64: Some(b64),
                    recursive: false,
                },
            )
            .await
            .unwrap();

        let out = manager
            .exec_for_session(
                "tenant-1",
                Some("sess-1"),
                SandboxExecRequest {
                    command: "cat".into(),
                    args: vec!["hello.txt".into()],
                    session_id: Some("sess-1".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout, "persisted across turns");
        assert_eq!(manager.list_leases(Some("tenant-1")).len(), 1);
        assert_eq!(manager.list_leases(Some("tenant-2")).len(), 0);

        // Hot-switch to provider-b.
        manager.switch_provider(provider_b, None);
        assert_eq!(manager.active_provider_id(), "provider-b");
        let out_b = manager
            .exec_for_session(
                "tenant-1",
                Some("sess-2"),
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["from-b".into()],
                    session_id: Some("sess-2".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(out_b.backend.as_deref(), Some("provider-b"));
        assert_eq!(out_b.stdout.trim(), "from-b");
    }
}
