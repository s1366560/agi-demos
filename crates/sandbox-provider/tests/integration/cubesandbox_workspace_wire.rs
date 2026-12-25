//! Loopback wire-protocol verification suite for RFC 0002 Stage 2:
//! - WS-V1: Volume CRUD, `volumeMounts`, `409 VolumeInUse`, sandbox destroy & recreate persistence
//! - WS-V4: Anti-DinD auto-downgrade in Cloud durable mode and `<0.6`/`<0.8`/`<0.9`/JuiceFS fail-closed
//! - WS-V5: Tenant+project scoped opaque volume IDs, secret redaction, `private_data` & mount path validation

use crate::common;

use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_runtime::{SandboxExecRequest, SandboxFsOp, SandboxFsRequest};
use agistack_sandbox_provider::{
    ensure_durable_workdir_mount, generate_scoped_volume_id, validate_vm_snapshot_name,
    validate_volume_id, validate_volume_mount_path, validate_volume_private_data,
    volume_id_matches_scope, CloudSandboxProvider, CubeSandboxConfig, DockerCloudSandboxConfig,
    DockerCloudSandboxProvider, MockCloudSandboxProvider, SandboxCreateSpec, SandboxLifecycleMode,
    SandboxProviderError, SandboxProviderRegistry, SessionSandboxConfig, SessionSandboxManager,
    VolumeAttachSpec, VolumeContentUrlSpec, VolumeCreateSpec, VolumeMountSpec,
    WorkspacePersistenceMode,
};
use base64::Engine;

use common::{fs_read_req, fs_write_req, make_cube_provider, spawn_cube_wire_server, ApiLevel};

#[tokio::test]
async fn ws_v1_volume_crud_mount_and_sandbox_recreate_persists_files() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, _state) = spawn_cube_wire_server().await;
        let provider = make_cube_provider(api_url, port);

        let caps = provider.capabilities();
        assert!(caps.supports_volumes);
        assert!(caps.supports_durable_workspace);
        assert!(caps.supports_volume_v2_private_data);
        assert!(caps.supports_volume_hot_attach);
        assert!(!caps.supports_volume_content_read);

        let vol_id = generate_scoped_volume_id("tenant-alpha", "proj-1").unwrap();
        let created_vol = provider
            .create_volume(VolumeCreateSpec {
                name: vol_id.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();
        assert_eq!(created_vol.volume_id, vol_id);
        assert!(created_vol.token.is_some());
        assert!(!format!("{created_vol:?}").contains("vol-secret-tok-"));
        assert!(!format!("{created_vol}").contains("vol-secret-tok-"));

        assert!(provider.get_volume(&vol_id).await.unwrap().is_some());
        assert_eq!(provider.list_volumes().await.unwrap().len(), 1);

        // Reject duplicate volume_id or duplicate mount_path before hitting CubeAPI.
        let dup_vol_err = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "tenant-alpha".into(),
                session_id: "sess-dup".into(),
                volume_mounts: vec![
                    VolumeMountSpec {
                        volume_id: vol_id.clone(),
                        mount_path: "/workspace".into(),
                        read_only: false,
                    },
                    VolumeMountSpec {
                        volume_id: vol_id.clone(),
                        mount_path: "/other".into(),
                        read_only: true,
                    },
                ],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(
            dup_vol_err,
            SandboxProviderError::InvalidConfig(_)
        ));

        // Durable specs without a persistent volume mount covering workdir MUST fail closed
        // before creating any rootfs-only MicroVM!
        let missing_vol_err = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "tenant-alpha".into(),
                session_id: "sess-no-vol".into(),
                require_durable_volume: true,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(
            missing_vol_err,
            SandboxProviderError::DurabilityViolation(_)
        ));
        let wrong_path_err = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "tenant-alpha".into(),
                session_id: "sess-wrong-mount".into(),
                workdir: Some("/workspace".into()),
                volume_mounts: vec![VolumeMountSpec {
                    volume_id: vol_id.clone(),
                    mount_path: "/datasets".into(),
                    read_only: true,
                }],
                require_durable_volume: true,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(
            wrong_path_err,
            SandboxProviderError::DurabilityViolation(_)
        ));

        let sbx_a = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "tenant-alpha".into(),
                session_id: "sess-1".into(),
                volume_mounts: vec![VolumeMountSpec {
                    volume_id: vol_id.clone(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
                require_durable_volume: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(sbx_a.volume_mounts.len(), 1);
        assert_eq!(sbx_a.volume_mounts[0].volume_id, vol_id);

        let payload = base64::engine::general_purpose::STANDARD.encode(b"print('v1-persisted')");
        provider
            .fs_op(
                &sbx_a.sandbox_id,
                fs_write_req("/workspace/app.py", payload.clone()),
            )
            .await
            .unwrap();

        // Deleting a mounted volume MUST fail with 409 VolumeInUse.
        let in_use = provider.delete_volume(&vol_id).await.unwrap_err();
        assert!(matches!(in_use, SandboxProviderError::VolumeInUse(_)));

        // Destroy sbx-A and recreate sbx-B mounting the same volume: file MUST survive.
        provider.destroy_sandbox(&sbx_a.sandbox_id).await.unwrap();
        let sbx_b = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "tenant-alpha".into(),
                session_id: "sess-2".into(),
                volume_mounts: vec![VolumeMountSpec {
                    volume_id: vol_id.clone(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
                require_durable_volume: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let read_back = provider
            .fs_op(&sbx_b.sandbox_id, fs_read_req("/workspace/app.py"))
            .await
            .unwrap();
        assert!(read_back.ok);
        assert_eq!(read_back.content_base64.as_deref(), Some(payload.as_str()));

        // Destroy sbx-B, then delete volume cleanly; second delete yields VolumeNotFound.
        provider.destroy_sandbox(&sbx_b.sandbox_id).await.unwrap();
        provider.delete_volume(&vol_id).await.unwrap();
        let not_found = provider.delete_volume(&vol_id).await.unwrap_err();
        assert!(matches!(not_found, SandboxProviderError::VolumeNotFound(_)));
    })
    .await;
}

#[tokio::test]
async fn ws_v4_anti_dind_downgrade_and_legacy_cubeapi_fail_closed() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        // 1. Docker/DinD directly rejects durable requests & volume mounts BEFORE touching socket.
        let docker = Arc::new(
            DockerCloudSandboxProvider::new(DockerCloudSandboxConfig::default())
                .with_socket_path("/nonexistent/agistack-test-docker.sock"),
        );
        assert!(!docker.capabilities().supports_durable_workspace);
        assert!(!docker.capabilities().supports_volumes);
        let dur_err = docker
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                require_durable_volume: true,
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(
            dur_err,
            SandboxProviderError::DurabilityViolation(_)
        ));
        let vol_err = docker
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                volume_mounts: vec![VolumeMountSpec {
                    volume_id: "ws-test-vol".into(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert!(matches!(vol_err, SandboxProviderError::Unsupported(_, _)));

        let reg = SandboxProviderRegistry::new();
        assert!(matches!(
            SessionSandboxManager::new_durable(
                reg.clone(),
                Arc::clone(&docker) as Arc<dyn CloudSandboxProvider>,
                SessionSandboxConfig::cloud_durable_cubesandbox(),
            ),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));

        // 2. Durable manager backed by CubeSandbox NEVER downgrades to Docker/Mock on 503 outage!
        let (api_url, port, state) = spawn_cube_wire_server().await;
        let cube = Arc::new(make_cube_provider(api_url, port));
        let mock_dir = tempfile::tempdir().unwrap();
        let fallback_mock = Arc::new(MockCloudSandboxProvider::with_id(
            "docker",
            "Mock DinD",
            mock_dir.path().to_path_buf(),
        ));
        reg.register(Arc::clone(&fallback_mock) as Arc<dyn CloudSandboxProvider>);
        let manager = SessionSandboxManager::new_durable(
            reg.clone(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig {
                fallback_provider: Some("docker".into()),
                fallback_enabled: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            manager.persistence_mode(),
            WorkspacePersistenceMode::DurableVolume
        );
        assert!(!manager.fallback_status().fallback_enabled);

        assert!(matches!(
            manager.try_switch_provider(
                Arc::clone(&fallback_mock) as Arc<dyn CloudSandboxProvider>,
                None
            ),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));

        // Explicit provider override to non-durable Docker MUST also fail closed in DurableVolume mode.
        let override_exec = manager
            .exec_for_session(
                "t1",
                Some("s-ov"),
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["no".into()],
                    provider: Some("docker".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(
            override_exec,
            SandboxProviderError::DurabilityViolation(_)
        ));
        let override_fs = manager
            .fs_op_for_session(
                "t1",
                Some("s-ov"),
                SandboxFsRequest {
                    op: SandboxFsOp::Exists,
                    path: "/workspace".into(),
                    session_id: Some("s-ov".into()),
                    sandbox_id: None,
                    provider: Some("docker".into()),
                    content_base64: None,
                    recursive: false,
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(
            override_fs,
            SandboxProviderError::DurabilityViolation(_)
        ));

        // Outage 503 with bound durable volume returns Unavailable directly (never touches Docker).
        // Unbound anonymous ephemeral exec in DurableVolume mode fails closed with DurabilityViolation.
        let s1_vol = generate_scoped_volume_id("t1", "p-outage").unwrap();
        manager
            .bind_session_volume_mounts(
                "t1",
                "s1",
                vec![VolumeMountSpec {
                    volume_id: s1_vol,
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
            )
            .unwrap();
        state.lock().await.outage_503 = true;
        let exec_err = manager
            .exec_for_session(
                "t1",
                Some("s1"),
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["hi".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(exec_err, SandboxProviderError::Unavailable(_, _)));
        let eph_err = manager
            .exec_for_session(
                "t1",
                None,
                SandboxExecRequest {
                    command: "echo".into(),
                    args: vec!["ephemeral".into()],
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(
            eph_err,
            SandboxProviderError::DurabilityViolation(_)
        ));
        assert!(!manager.fallback_status().degraded);
        assert!(fallback_mock.list_sandboxes(None).await.unwrap().is_empty());

        // Defense-in-depth: even if legacy switch_provider swaps to non-durable, next call fails closed.
        let non_durable_mgr = SessionSandboxManager::new(
            SandboxProviderRegistry::new(),
            Arc::clone(&fallback_mock) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::default(),
        );
        assert!(matches!(
            non_durable_mgr.set_persistence_mode(WorkspacePersistenceMode::DurableVolume),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));

        // 3. Legacy CubeAPI < 0.6.0, < 0.8.0 (never fallback /v2/volumes -> /volumes), < 0.9.0, & JuiceFS presign.
        state.lock().await.outage_503 = false;
        let vol_name = generate_scoped_volume_id("t1", "p1").unwrap();

        state.lock().await.api_level = ApiLevel::LegacyPre06;
        assert!(matches!(
            cube.create_volume(VolumeCreateSpec {
                name: vol_name.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap_err(),
            SandboxProviderError::Unsupported(_, _)
        ));
        assert!(matches!(
            cube.list_volumes().await.unwrap_err(),
            SandboxProviderError::Unsupported(_, _)
        ));

        state.lock().await.api_level = ApiLevel::LegacyPre08;
        let v2_err = cube
            .create_volume(VolumeCreateSpec {
                name: vol_name.clone(),
                driver: Some("s3".into()),
                private_data: Some(r#"{"bucket":"b","prefix":"p","cred_ref":"ref-1"}"#.into()),
            })
            .await
            .unwrap_err();
        assert!(matches!(v2_err, SandboxProviderError::Unsupported(_, _)));
        assert_eq!(
            state.lock().await.v1_volume_creates,
            0,
            "POST /v2/volumes MUST NEVER fall back to POST /volumes"
        );

        state.lock().await.api_level = ApiLevel::LegacyPre09;
        let sbx = cube
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s-pre09".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(matches!(
            cube.attach_volume(
                &sbx.sandbox_id,
                VolumeAttachSpec {
                    volume_id: vol_name.clone(),
                    mount_path: "/extra".into(),
                    read_only: true,
                },
            )
            .await
            .unwrap_err(),
            SandboxProviderError::Unsupported(_, _)
        ));

        state.lock().await.api_level = ApiLevel::V09;
        cube.create_volume(VolumeCreateSpec {
            name: vol_name.clone(),
            driver: Some("juicefs".into()),
            private_data: None,
        })
        .await
        .unwrap();
        assert!(matches!(
            cube.get_volume_content_url(
                &vol_name,
                VolumeContentUrlSpec {
                    path: Some("app.py".into()),
                    prefix: None,
                },
            )
            .await
            .unwrap_err(),
            SandboxProviderError::Unsupported(_, _)
        ));

        let s3_vol = generate_scoped_volume_id("t1", "p1").unwrap();
        cube.create_volume(VolumeCreateSpec {
            name: s3_vol.clone(),
            driver: Some("s3".into()),
            private_data: Some(r#"{"bucket":"b","prefix":"p","cred_ref":"vault-1"}"#.into()),
        })
        .await
        .unwrap();
        assert_eq!(state.lock().await.v2_volume_creates, 1);
        let content = cube
            .get_volume_content_url(
                &s3_vol,
                VolumeContentUrlSpec {
                    path: Some("file".into()),
                    prefix: None,
                },
            )
            .await
            .unwrap();
        assert!(!format!("{content:?}").contains("supersecret"));

        // 4. Enabling DurableVolume with active rootfs-only leases MUST fail closed, and
        //    reusing/resuming a lease in DurableVolume mode MUST validate actual volume mounts.
        let transitional_mgr = SessionSandboxManager::new(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::cloud_durable_cubesandbox(),
        );
        let (_p, eph_lease) = transitional_mgr
            .ensure_session_sandbox("t1", "s-trans", None, None)
            .await
            .unwrap();
        transitional_mgr
            .bind_session_volume_mounts(
                "t1",
                "s-trans",
                vec![VolumeMountSpec {
                    volume_id: vol_name.clone(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
            )
            .unwrap();
        assert!(matches!(
            transitional_mgr.set_persistence_mode(WorkspacePersistenceMode::DurableVolume),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));

        // Once the ephemeral lease is destroyed, enabling DurableVolume succeeds and provisions
        // with the bound volume. Rebinding to a new volume MUST NOT reuse or resume the old sandbox.
        transitional_mgr
            .destroy_sandbox_by_id("t1", &eph_lease.sandbox_id)
            .await
            .unwrap();
        transitional_mgr
            .set_persistence_mode(WorkspacePersistenceMode::DurableVolume)
            .unwrap();
        let (_p, dur_a) = transitional_mgr
            .ensure_session_sandbox("t1", "s-trans", None, None)
            .await
            .unwrap();
        assert_eq!(
            cube.get_sandbox(&dur_a.sandbox_id)
                .await
                .unwrap()
                .unwrap()
                .volume_mounts[0]
                .volume_id,
            vol_name
        );

        // Pause dur_a, rebind session to s3_vol, and verify ensure_session_sandbox supersedes dur_a
        // rather than resuming a sandbox mounted on the wrong volume.
        transitional_mgr
            .pause_sandbox_by_id("t1", &dur_a.sandbox_id)
            .await
            .unwrap();
        transitional_mgr
            .bind_session_volume_mounts(
                "t1",
                "s-trans",
                vec![VolumeMountSpec {
                    volume_id: s3_vol.clone(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
            )
            .unwrap();
        // Direct resume_sandbox_by_id MUST also reject resuming the mismatched paused sandbox!
        assert!(matches!(
            transitional_mgr
                .resume_sandbox_by_id("t1", &dur_a.sandbox_id)
                .await,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));

        // Rebinding a running/paused durable session MUST terminate and verify the old writer
        // BEFORE creating a replacement VM: if DELETE fails (503) or old VM remains visible,
        // provisioning MUST fail closed without issuing POST /sandboxes!
        let creates_before = state.lock().await.create_sbx_calls;
        state.lock().await.fail_delete_503 = true;
        assert!(matches!(
            transitional_mgr
                .ensure_session_sandbox("t1", "s-trans", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert_eq!(
            state.lock().await.create_sbx_calls,
            creates_before,
            "replacement POST /sandboxes must NOT run when old writer DELETE fails"
        );
        state.lock().await.fail_delete_503 = false;

        state
            .lock()
            .await
            .stuck_sandbox_ids
            .insert(dur_a.sandbox_id.clone());
        assert!(matches!(
            transitional_mgr
                .ensure_session_sandbox("t1", "s-trans", None, None)
                .await,
            Err(SandboxProviderError::Conflict(_))
        ));
        assert_eq!(
            state.lock().await.create_sbx_calls,
            creates_before,
            "replacement POST /sandboxes must NOT run while old writer remains visible on GET /sandboxes"
        );
        state
            .lock()
            .await
            .stuck_sandbox_ids
            .remove(&dur_a.sandbox_id);

        let (_p, dur_b) = transitional_mgr
            .ensure_session_sandbox("t1", "s-trans", None, None)
            .await
            .unwrap();
        assert_ne!(dur_b.sandbox_id, dur_a.sandbox_id);
        assert_eq!(
            cube.get_sandbox(&dur_b.sandbox_id)
                .await
                .unwrap()
                .unwrap()
                .volume_mounts[0]
                .volume_id,
            s3_vol
        );

        // 5. DurableVolume MUST reject SandboxLifecycleMode::Ephemeral at construction, mode switch,
        //    provider switch, and execution (even with a bound durable volume), and reject empty session_id.
        let eph_cfg = SessionSandboxConfig {
            lifecycle: SandboxLifecycleMode::Ephemeral,
            ..SessionSandboxConfig::cloud_durable_cubesandbox()
        };
        assert!(matches!(
            SessionSandboxManager::new_durable(
                SandboxProviderRegistry::new(),
                Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
                eph_cfg.clone(),
            ),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        let eph_mgr = SessionSandboxManager::new(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            eph_cfg.clone(),
        );
        assert!(matches!(
            eph_mgr.set_persistence_mode(WorkspacePersistenceMode::DurableVolume),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert!(matches!(
            transitional_mgr.try_switch_provider(
                Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
                Some(eph_cfg.clone()),
            ),
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert!(matches!(
            transitional_mgr
                .fs_op_for_session("t1", None, fs_read_req("/workspace/a"))
                .await,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        // Defense-in-depth: even if legacy switch_provider sets Ephemeral, exec/fs fail closed.
        let creates_before_eph = state.lock().await.create_sbx_calls;
        transitional_mgr.switch_provider(
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            Some(eph_cfg),
        );
        assert!(matches!(
            transitional_mgr
                .exec_for_session(
                    "t1",
                    Some("s-trans"),
                    SandboxExecRequest {
                        command: "echo".into(),
                        args: vec!["blocked".into()],
                        ..Default::default()
                    },
                )
                .await,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert_eq!(state.lock().await.create_sbx_calls, creates_before_eph);
    })
    .await;
}

#[test]
fn ws_v5_tenant_scoped_volume_ids_redaction_and_private_data_validation() {
    let a1 = generate_scoped_volume_id("tenant-a", "proj-1").unwrap();
    let a2 = generate_scoped_volume_id("tenant-a", "proj-1").unwrap();
    let b1 = generate_scoped_volume_id("tenant-b", "proj-1").unwrap();
    assert_eq!(a1.len(), 48);
    assert_ne!(a1, a2);
    assert!(validate_volume_id(&a1).is_ok());
    assert!(volume_id_matches_scope(&a1, "tenant-a", "proj-1"));
    assert!(!volume_id_matches_scope(&a1, "tenant-b", "proj-1"));
    assert!(!volume_id_matches_scope(&a1, "tenant-a", "proj-2"));
    assert!(volume_id_matches_scope(&b1, "tenant-b", "proj-1"));

    let cfg = CubeSandboxConfig {
        api_key: Some("super-secret-cube-api-key".into()),
        ..Default::default()
    };
    assert!(!format!("{cfg:?}").contains("super-secret-cube-api-key"));

    assert!(validate_volume_id("").is_err());
    assert!(validate_volume_id("bad/slash").is_err());
    assert!(validate_volume_id(&"a".repeat(129)).is_err());

    assert_eq!(
        validate_volume_mount_path("/workspace/").unwrap(),
        "/workspace"
    );
    let ws_mount = vec![VolumeMountSpec {
        volume_id: a1.clone(),
        mount_path: "/workspace".into(),
        read_only: false,
    }];
    assert!(ensure_durable_workdir_mount(&ws_mount, "/workspace").is_ok());
    assert!(ensure_durable_workdir_mount(&ws_mount, "/workspace/repo").is_ok());
    assert!(matches!(
        ensure_durable_workdir_mount(&ws_mount, "/workspace2"),
        Err(SandboxProviderError::DurabilityViolation(_))
    ));
    for bad in [
        "/",
        "workspace",
        "/workspace/../etc",
        "/workspace/./a",
        "/ws//a",
        "/ws\0a",
    ] {
        assert!(
            validate_volume_mount_path(bad).is_err(),
            "expected {bad:?} invalid"
        );
    }

    assert!(validate_vm_snapshot_name("checkpoint-01").is_ok());
    for bad in ["", "tpl-1", "TPL-1", "snap-1", "SNAP-2", "bad/name"] {
        assert!(
            validate_vm_snapshot_name(bad).is_err(),
            "expected {bad:?} invalid"
        );
    }

    assert!(
        validate_volume_private_data(r#"{"bucket":"b","prefix":"p","cred_ref":"vault-1"}"#).is_ok()
    );
    assert!(validate_volume_private_data(&"x".repeat(1025)).is_err());
    assert!(validate_volume_private_data("has\0nul").is_err());
    assert!(validate_volume_private_data("non-bmp-\u{1F600}").is_err());
    for leak in [
        r#"{"secret_key":"sk-raw"}"#,
        r#"{"aws_secret_access_key":"raw"}"#,
        r#"{"password":"pw"}"#,
        r#"{"api_key":"ak"}"#,
        r#"{"private_key":"-----BEGIN"}"#,
    ] {
        assert!(
            validate_volume_private_data(leak).is_err(),
            "expected plaintext credential {leak} rejected"
        );
    }
}
