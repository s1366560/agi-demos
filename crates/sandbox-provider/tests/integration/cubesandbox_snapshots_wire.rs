//! Loopback wire-protocol verification suite for RFC 0002 Stage 2 (WS-V3):
//! - VM Snapshot vs external Volume semantic separation (`covers_external_volume == false`,
//!   rollback leaves external Volume files untouched, `fs-only` + RW volume `409 Conflict`,
//!   hot-attach invalidating VM rollback `409 Conflict`)
//! - Honest cross-node remote persistence gating (`remoteStatus` / `pauseRemoteStatus`:
//!   `pending -> inprogress -> ready`, immediate fail-closed on `xfs`/`LocalOnly`/`failed`/timeout)

use crate::common;

use std::time::Duration;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_sandbox_provider::{
    generate_scoped_volume_id, CloudSandboxProvider, RemotePersistenceStatus, SandboxCreateSpec,
    SandboxProviderError, VmSnapshotCreateSpec, VmSnapshotMode, VolumeAttachSpec, VolumeCreateSpec,
    VolumeMountSpec,
};
use base64::Engine;

use common::{fs_read_req, fs_write_req, make_cube_provider, spawn_cube_wire_server};

#[tokio::test]
async fn ws_v3_vm_snapshot_separates_external_volume_and_gates_remote_status() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_cube_wire_server().await;
        let provider = make_cube_provider(api_url, port);

        let vol_id = generate_scoped_volume_id("t1", "p1").unwrap();
        provider
            .create_volume(VolumeCreateSpec {
                name: vol_id.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();
        let sbx = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                workdir: Some("/workspace/custom-app".into()),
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
        assert_eq!(sbx.workdir, "/workspace/custom-app");

        // Reject forbidden upstream snapshot name prefixes before network I/O.
        assert!(provider
            .create_vm_snapshot(
                &sbx.sandbox_id,
                VmSnapshotCreateSpec {
                    name: Some("tpl-reserved".into()),
                    ..Default::default()
                },
            )
            .await
            .is_err());

        // fs-only with writable plugin volume returns 409 Conflict.
        let fs_only_err = provider
            .create_vm_snapshot(
                &sbx.sandbox_id,
                VmSnapshotCreateSpec {
                    name: Some("ckpt-fs-only".into()),
                    mode: VmSnapshotMode::FsOnly,
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(
            fs_only_err,
            SandboxProviderError::Conflict(ref m)
                if m.contains("snapshot_filesystem_only_shared_volume_unsupported")
        ));

        let v1_b64 = base64::engine::general_purpose::STANDARD.encode(b"v1-before-snap");
        provider
            .fs_op(&sbx.sandbox_id, fs_write_req("/workspace/data.txt", v1_b64))
            .await
            .unwrap();

        let snap = provider
            .create_vm_snapshot(
                &sbx.sandbox_id,
                VmSnapshotCreateSpec {
                    name: Some("ckpt-full".into()),
                    ttl_seconds: Some(3600),
                    mode: VmSnapshotMode::Full,
                },
            )
            .await
            .unwrap();
        assert!(!snap.covers_external_volume);
        assert_eq!(snap.remote_status, RemotePersistenceStatus::Pending);
        assert!(!snap.is_cross_node_ready());
        assert_eq!(
            provider
                .list_vm_snapshots(Some(&sbx.sandbox_id))
                .await
                .unwrap()
                .len(),
            1
        );

        // Poll until remoteStatus reaches ready.
        let ready_snap = provider
            .wait_vm_snapshot_remote_ready(
                "ckpt-full",
                Duration::from_secs(2),
                Duration::from_millis(10),
            )
            .await
            .unwrap();
        assert!(ready_snap.is_cross_node_ready());
        assert!(!ready_snap.covers_external_volume);

        // Overwrite external volume file AFTER snapshot, then rollback VM: volume file stays v2!
        let v2_b64 = base64::engine::general_purpose::STANDARD.encode(b"v2-after-snap");
        provider
            .fs_op(
                &sbx.sandbox_id,
                fs_write_req("/workspace/data.txt", v2_b64.clone()),
            )
            .await
            .unwrap();
        provider
            .rollback_vm_snapshot(&sbx.sandbox_id, &snap.snapshot_id)
            .await
            .unwrap();
        let after_rb = provider
            .fs_op(&sbx.sandbox_id, fs_read_req("/workspace/data.txt"))
            .await
            .unwrap();
        assert_eq!(after_rb.content_base64.as_deref(), Some(v2_b64.as_str()));

        // Hot-attach a second read-only volume -> rollback now fails with 409 Conflict.
        let ro_vol = generate_scoped_volume_id("t1", "p1").unwrap();
        provider
            .create_volume(VolumeCreateSpec {
                name: ro_vol.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();
        provider
            .attach_volume(
                &sbx.sandbox_id,
                VolumeAttachSpec {
                    volume_id: ro_vol,
                    mount_path: "/datasets".into(),
                    read_only: true,
                },
            )
            .await
            .unwrap();
        let rb_changed = provider
            .rollback_vm_snapshot(&sbx.sandbox_id, &snap.snapshot_id)
            .await
            .unwrap_err();
        assert!(matches!(
            rb_changed,
            SandboxProviderError::Conflict(ref m)
                if m.contains("snapshot_rollback_volume_mounts_changed")
        ));

        // Pause and wait for pauseRemoteStatus == ready on cubestor.
        provider.pause_sandbox(&sbx.sandbox_id).await.unwrap();
        let paused = provider
            .wait_pause_remote_ready(
                &sbx.sandbox_id,
                Duration::from_secs(2),
                Duration::from_millis(10),
            )
            .await
            .unwrap();
        assert_eq!(
            paused.pause_remote_status,
            Some(RemotePersistenceStatus::Ready)
        );
        assert_eq!(
            paused.workdir, "/workspace/custom-app",
            "wait_pause_remote_ready must preserve custom sandbox workdir"
        );
        assert_eq!(
            provider
                .get_sandbox(&sbx.sandbox_id)
                .await
                .unwrap()
                .unwrap()
                .workdir,
            "/workspace/custom-app"
        );

        provider
            .delete_vm_snapshot(&snap.snapshot_id)
            .await
            .unwrap();
        assert!(provider
            .get_vm_snapshot(&snap.snapshot_id)
            .await
            .unwrap()
            .is_none());

        // Node-local xfs backend (empty remoteStatus) MUST fail closed immediately!
        state.lock().await.default_backend = "xfs".into();
        let xfs_sbx = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s-xfs".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let xfs_snap = provider
            .create_vm_snapshot(&xfs_sbx.sandbox_id, VmSnapshotCreateSpec::default())
            .await
            .unwrap();
        assert_eq!(xfs_snap.remote_status, RemotePersistenceStatus::LocalOnly);
        assert!(!xfs_snap.is_cross_node_ready());
        assert!(matches!(
            provider
                .wait_vm_snapshot_remote_ready(
                    &xfs_snap.snapshot_id,
                    Duration::from_secs(1),
                    Duration::from_millis(10),
                )
                .await
                .unwrap_err(),
            SandboxProviderError::DurabilityViolation(_)
        ));
        provider.pause_sandbox(&xfs_sbx.sandbox_id).await.unwrap();
        assert!(matches!(
            provider
                .wait_pause_remote_ready(
                    &xfs_sbx.sandbox_id,
                    Duration::from_secs(1),
                    Duration::from_millis(10),
                )
                .await
                .unwrap_err(),
            SandboxProviderError::DurabilityViolation(_)
        ));

        // Remote persistence `failed` and polling timeout BOTH fail closed with DurabilityViolation.
        {
            let mut g = state.lock().await;
            g.default_backend = "cubestor".into();
            g.default_snap_status_seq = Some(vec!["inprogress".into(), "failed".into()]);
            g.default_pause_status_seq = Some(vec!["inprogress".into()]);
        }
        let fail_sbx = provider
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s-fail".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let fail_snap = provider
            .create_vm_snapshot(&fail_sbx.sandbox_id, VmSnapshotCreateSpec::default())
            .await
            .unwrap();
        assert!(matches!(
            provider
                .wait_vm_snapshot_remote_ready(
                    &fail_snap.snapshot_id,
                    Duration::from_secs(1),
                    Duration::from_millis(10),
                )
                .await
                .unwrap_err(),
            SandboxProviderError::DurabilityViolation(_)
        ));
        provider.pause_sandbox(&fail_sbx.sandbox_id).await.unwrap();
        assert!(matches!(
            provider
                .wait_pause_remote_ready(
                    &fail_sbx.sandbox_id,
                    Duration::from_millis(40),
                    Duration::from_millis(10),
                )
                .await
                .unwrap_err(),
            SandboxProviderError::DurabilityViolation(_)
        ));
    })
    .await;
}
