//! Loopback wire-protocol verification suite for `SessionSandboxManager` durable mode:
//! - WS-V2f: Ambiguous create tracking (`503`, post-201 `wait_envd_ready` failure) & reconciliation before retry
//! - WS-V2g: Atomic writable-volume writer reservation across sequential & concurrent sessions while allowing RO viewers
//! - WS-V2h: Retained confirmed-deletion evidence across transient follow-up `GET /sandboxes` failures
//! - WS-V2i: Read-only viewer pending-create reconciliation restricted to its own intent (never touches active writer)
//! - WS-V2j: Durable destroy (`destroy_sandbox_by_id` / `destroy_all_sandboxes`) verifies remote absence before releasing writer ownership

use crate::common;

use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_sandbox_provider::{
    generate_scoped_volume_id, CloudSandboxProvider, ReconcileClearReason, SandboxProviderError,
    SandboxProviderRegistry, SessionSandboxConfig, SessionSandboxManager, VolumeCreateSpec,
    VolumeMountSpec, WorkspaceReconcileOutcome,
};
use common::make_cube_provider as make_provider;
use common::reconcile_server::spawn_reconcile_server;

#[tokio::test]
async fn ws_v2_f_durable_manager_blocks_ambiguous_create_retries_until_reconciled() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let cube = Arc::new(make_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-ambig").unwrap();
        cube.create_volume(VolumeCreateSpec {
            name: vol_id.clone(),
            driver: Some("juicefs".into()),
            private_data: None,
        })
        .await
        .unwrap();

        let mgr = SessionSandboxManager::new_durable(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::cloud_durable_cubesandbox(),
        )
        .unwrap();
        mgr.bind_session_volume_mounts(
            "t1",
            "s-ambig",
            vec![VolumeMountSpec {
                volume_id: vol_id.clone(),
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();

        // Case A: Ambiguous POST /sandboxes 503 with empty GET /sandboxes retains pending create
        // and blocks subsequent ensure_session_sandbox retries with Conflict (WORKSPACE_RECONCILING)
        // WITHOUT issuing another POST /sandboxes!
        state.lock().await.fail_create_503 = true;
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-ambig", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert!(mgr.has_pending_durable_create("t1", "s-ambig"));
        state.lock().await.fail_create_503 = false;

        let creates_after_first = state.lock().await.create_calls;
        let retry_res = mgr
            .ensure_session_sandbox("t1", "s-ambig", None, None)
            .await;
        assert!(matches!(
            retry_res,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_RECONCILING")
        ));
        assert_eq!(
            state.lock().await.create_calls,
            creates_after_first,
            "ambiguous retry MUST NOT call POST /sandboxes while pending create is unresolved"
        );

        // Explicit reconcile with provider_enforced_fencing=true (Condition B) clears cleanly.
        let fenced_clear = mgr
            .reconcile_pending_durable_create("t1", "s-ambig", true)
            .await
            .unwrap();
        assert!(matches!(
            fenced_clear,
            WorkspaceReconcileOutcome::Cleared {
                reason: ReconcileClearReason::ProviderEnforcedFencing,
                ..
            }
        ));
        assert!(!mgr.has_pending_durable_create("t1", "s-ambig"));

        // Case B: POST /sandboxes succeeds (201) creating an orphan VM, then envd /health fails!
        // Pending create MUST stay recorded; next ensure_session_sandbox reconciles & deletes the
        // orphan via GET /sandboxes before provisioning a clean replacement VM.
        state.lock().await.fail_health_503 = true;
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-ambig", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert!(mgr.has_pending_durable_create("t1", "s-ambig"));
        assert_eq!(state.lock().await.sandboxes.len(), 1);
        let orphan_id = state.lock().await.sandboxes.keys().next().cloned().unwrap();

        // While DELETE fails (503), retry MUST fail closed without launching a second VM.
        state.lock().await.fail_health_503 = false;
        state.lock().await.fail_delete_503 = true;
        let creates_before_orphan_retry = state.lock().await.create_calls;
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-ambig", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert_eq!(state.lock().await.create_calls, creates_before_orphan_retry);
        assert!(mgr.has_pending_durable_create("t1", "s-ambig"));

        // Once DELETE recovers, retry terminates orphan (Condition A), clears pending create,
        // and provisions a healthy replacement VM.
        state.lock().await.fail_delete_503 = false;
        let (_p, recovered) = mgr
            .ensure_session_sandbox("t1", "s-ambig", None, None)
            .await
            .unwrap();
        assert_ne!(recovered.sandbox_id, orphan_id);
        assert!(!state.lock().await.sandboxes.contains_key(&orphan_id));
        assert!(!mgr.has_pending_durable_create("t1", "s-ambig"));

        // Case C: Audited operator escape hatch clears a stuck pending create explicitly.
        mgr.destroy_sandbox_by_id("t1", &recovered.sandbox_id)
            .await
            .unwrap();
        state.lock().await.fail_create_503 = true;
        assert!(mgr
            .ensure_session_sandbox("t1", "s-ambig", None, None)
            .await
            .is_err());
        state.lock().await.fail_create_503 = false;
        assert!(
            mgr.force_clear_pending_durable_create_after_audit("t1", "s-ambig")
                .await
        );
        assert!(!mgr.has_pending_durable_create("t1", "s-ambig"));
    })
    .await;
}

#[tokio::test]
async fn ws_v2_g_writable_volume_reserved_across_sessions_allowing_ro_viewers() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let cube = Arc::new(make_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-excl").unwrap();
        cube.create_volume(VolumeCreateSpec {
            name: vol_id.clone(),
            driver: Some("juicefs".into()),
            private_data: None,
        })
        .await
        .unwrap();

        let mgr = Arc::new(
            SessionSandboxManager::new_durable(
                SandboxProviderRegistry::new(),
                Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
                SessionSandboxConfig::cloud_durable_cubesandbox(),
            )
            .unwrap(),
        );
        let rw_mount = vec![VolumeMountSpec {
            volume_id: vol_id.clone(),
            mount_path: "/workspace".into(),
            read_only: false,
        }];
        let ro_mount = vec![VolumeMountSpec {
            volume_id: vol_id.clone(),
            mount_path: "/workspace".into(),
            read_only: true,
        }];
        mgr.bind_session_volume_mounts("t1", "s-writer-a", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-writer-b", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-ro-viewer", ro_mount)
            .unwrap();

        let (_p, lease_a) = mgr
            .ensure_session_sandbox("t1", "s-writer-a", None, None)
            .await
            .unwrap();
        let creates_after_a = state.lock().await.create_calls;

        // Sequential second writer on the same writable volume MUST fail closed with WORKSPACE_LEASE_HELD!
        let b_res = mgr
            .ensure_session_sandbox("t1", "s-writer-b", None, None)
            .await;
        assert!(matches!(
            b_res,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        ));
        assert_eq!(state.lock().await.create_calls, creates_after_a);

        // Concurrent read-only viewer on the same volume MUST still be permitted!
        let (_p, ro_lease) = mgr
            .ensure_session_sandbox("t1", "s-ro-viewer", None, None)
            .await
            .unwrap();
        assert_ne!(ro_lease.sandbox_id, lease_a.sandbox_id);

        // Once writer A is destroyed, writer B can acquire the volume cleanly.
        mgr.destroy_sandbox_by_id("t1", &lease_a.sandbox_id)
            .await
            .unwrap();
        let (_p, lease_b) = mgr
            .ensure_session_sandbox("t1", "s-writer-b", None, None)
            .await
            .unwrap();
        mgr.destroy_sandbox_by_id("t1", &lease_b.sandbox_id)
            .await
            .unwrap();

        // Concurrent racing writers on the same writable volume: strictly ONE wins, ONE fails closed!
        mgr.bind_session_volume_mounts("t1", "s-race-1", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-race-2", rw_mount)
            .unwrap();
        let (r1, r2) = tokio::join!(
            mgr.ensure_session_sandbox("t1", "s-race-1", None, None),
            mgr.ensure_session_sandbox("t1", "s-race-2", None, None),
        );
        let ok_count = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
        let conflict_count = usize::from(matches!(
            r1,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        )) + usize::from(matches!(
            r2,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        ));
        assert_eq!(ok_count, 1, "exactly one concurrent writer must win");
        assert_eq!(
            conflict_count, 1,
            "losing concurrent writer must get WORKSPACE_LEASE_HELD"
        );
    })
    .await;
}

#[tokio::test]
async fn ws_v2_h_reconcile_retains_confirmed_deletion_across_followup_list_503() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let cube = Arc::new(make_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-retry").unwrap();
        cube.create_volume(VolumeCreateSpec {
            name: vol_id.clone(),
            driver: Some("juicefs".into()),
            private_data: None,
        })
        .await
        .unwrap();

        let mgr = SessionSandboxManager::new_durable(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::cloud_durable_cubesandbox(),
        )
        .unwrap();
        mgr.bind_session_volume_mounts(
            "t1",
            "s-retry",
            vec![VolumeMountSpec {
                volume_id: vol_id,
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();

        // Trigger post-201 envd /health failure leaving one orphan VM on server.
        state.lock().await.fail_health_503 = true;
        assert!(mgr
            .ensure_session_sandbox("t1", "s-retry", None, None)
            .await
            .is_err());
        state.lock().await.fail_health_503 = false;
        assert_eq!(state.lock().await.sandboxes.len(), 1);

        // Retry 1: initial GET /sandboxes (call 1) sees orphan, DELETE succeeds (removing it),
        // then follow-up GET /sandboxes (call 2) fails transiently with 503!
        {
            let mut g = state.lock().await;
            g.list_calls = 0;
            g.fail_list_on_call = Some(2);
        }
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-retry", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert!(state.lock().await.sandboxes.is_empty());
        assert!(mgr.has_pending_durable_create("t1", "s-retry"));

        // Retry 2: follow-up list recovers and returns empty []. Because confirmed deletion of the
        // pending intent was retained, reconciliation MUST now complete Condition A and succeed!
        state.lock().await.fail_list_on_call = None;
        let (_p, recovered) = mgr
            .ensure_session_sandbox("t1", "s-retry", None, None)
            .await
            .unwrap();
        assert!(!recovered.sandbox_id.is_empty());
        assert!(!mgr.has_pending_durable_create("t1", "s-retry"));
    })
    .await;
}

#[tokio::test]
async fn ws_v2_i_ro_viewer_reconcile_never_terminates_active_writer_or_sibling_ro() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let cube = Arc::new(make_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-ro-safe").unwrap();
        cube.create_volume(VolumeCreateSpec {
            name: vol_id.clone(),
            driver: Some("juicefs".into()),
            private_data: None,
        })
        .await
        .unwrap();

        let mgr = SessionSandboxManager::new_durable(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::cloud_durable_cubesandbox(),
        )
        .unwrap();
        let rw_mount = vec![VolumeMountSpec {
            volume_id: vol_id.clone(),
            mount_path: "/workspace".into(),
            read_only: false,
        }];
        let ro_mount = vec![VolumeMountSpec {
            volume_id: vol_id.clone(),
            mount_path: "/workspace".into(),
            read_only: true,
        }];
        mgr.bind_session_volume_mounts("t1", "s-writer", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-writer-other", rw_mount)
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-ro-sibling", ro_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-ro-viewer", ro_mount)
            .unwrap();

        let (_p, writer_lease) = mgr
            .ensure_session_sandbox("t1", "s-writer", None, None)
            .await
            .unwrap();
        let (_p, sibling_lease) = mgr
            .ensure_session_sandbox("t1", "s-ro-sibling", None, None)
            .await
            .unwrap();

        // Case A: Ambiguous 503 during read-only viewer create. Retrying MUST NOT touch
        // the active writer or sibling RO viewer on the same volume!
        state.lock().await.fail_create_503 = true;
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-ro-viewer", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert!(mgr.has_pending_durable_create("t1", "s-ro-viewer"));
        state.lock().await.fail_create_503 = false;

        let deletes_before = state.lock().await.delete_calls;
        let retry_res = mgr
            .ensure_session_sandbox("t1", "s-ro-viewer", None, None)
            .await;
        assert!(matches!(
            retry_res,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_RECONCILING")
        ));
        {
            let g = state.lock().await;
            assert_eq!(
                g.delete_calls, deletes_before,
                "RO viewer reconcile with no matching orphan MUST NOT delete active writer"
            );
            assert!(
                g.sandboxes.contains_key(&writer_lease.sandbox_id),
                "healthy active writer MUST survive RO viewer reconciliation"
            );
            assert!(
                g.sandboxes.contains_key(&sibling_lease.sandbox_id),
                "healthy sibling RO viewer MUST survive RO viewer reconciliation"
            );
        }

        let fenced = mgr
            .reconcile_pending_durable_create("t1", "s-ro-viewer", true)
            .await
            .unwrap();
        assert!(matches!(
            fenced,
            WorkspaceReconcileOutcome::Cleared {
                ref destroyed_sandbox_ids,
                reason: ReconcileClearReason::ProviderEnforcedFencing,
            } if destroyed_sandbox_ids.is_empty()
        ));
        assert!(state
            .lock()
            .await
            .sandboxes
            .contains_key(&writer_lease.sandbox_id));

        // Case B: Post-201 envd /health failure leaves ONLY the RO viewer's orphan on server.
        // Retrying MUST clean up ONLY the RO viewer's own orphan and leave active writer +
        // sibling RO viewer untouched!
        state.lock().await.fail_health_503 = true;
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-ro-viewer", None, None)
                .await,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        state.lock().await.fail_health_503 = false;
        assert_eq!(state.lock().await.sandboxes.len(), 3);
        let ro_orphan_id = state
            .lock()
            .await
            .sandboxes
            .keys()
            .find(|id| *id != &writer_lease.sandbox_id && *id != &sibling_lease.sandbox_id)
            .cloned()
            .unwrap();

        let (_p, viewer_lease) = mgr
            .ensure_session_sandbox("t1", "s-ro-viewer", None, None)
            .await
            .unwrap();
        assert_ne!(viewer_lease.sandbox_id, ro_orphan_id);
        {
            let g = state.lock().await;
            assert!(
                !g.sandboxes.contains_key(&ro_orphan_id),
                "RO viewer's own orphan MUST be deleted"
            );
            assert!(
                g.sandboxes.contains_key(&writer_lease.sandbox_id),
                "healthy active writer MUST remain intact after RO viewer orphan cleanup"
            );
            assert!(
                g.sandboxes.contains_key(&sibling_lease.sandbox_id),
                "healthy sibling RO viewer MUST remain intact after RO viewer orphan cleanup"
            );
        }

        // Active writer's exclusive writer reservation MUST remain intact.
        let competing = mgr
            .ensure_session_sandbox("t1", "s-writer-other", None, None)
            .await;
        assert!(matches!(
            competing,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        ));
    })
    .await;
}

#[tokio::test]
async fn ws_v2_j_durable_destroy_retains_lease_and_writer_ownership_when_stuck() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let cube = Arc::new(make_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-stuck-destroy").unwrap();
        cube.create_volume(VolumeCreateSpec {
            name: vol_id.clone(),
            driver: Some("juicefs".into()),
            private_data: None,
        })
        .await
        .unwrap();

        let mgr = SessionSandboxManager::new_durable(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::cloud_durable_cubesandbox(),
        )
        .unwrap();
        let rw_mount = vec![VolumeMountSpec {
            volume_id: vol_id.clone(),
            mount_path: "/workspace".into(),
            read_only: false,
        }];
        mgr.bind_session_volume_mounts("t1", "s-writer-a", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-writer-b", rw_mount)
            .unwrap();

        let (_p, lease_a) = mgr
            .ensure_session_sandbox("t1", "s-writer-a", None, None)
            .await
            .unwrap();
        let creates_after_a = state.lock().await.create_calls;

        // Simulate provider acknowledging DELETE 204 while sandbox remains attached on GET /sandboxes.
        state
            .lock()
            .await
            .stuck_sandbox_ids
            .insert(lease_a.sandbox_id.clone());

        let destroy_err = mgr
            .destroy_sandbox_by_id("t1", &lease_a.sandbox_id)
            .await;
        assert!(
            matches!(destroy_err, Err(SandboxProviderError::Conflict(_))),
            "destroy_sandbox_by_id MUST fail with Conflict when durable sandbox remains attached; got {destroy_err:?}"
        );
        assert!(
            mgr.list_leases(Some("t1"))
                .iter()
                .any(|l| l.sandbox_id == lease_a.sandbox_id),
            "stuck durable lease MUST be retained until absence is confirmed"
        );
        let b_blocked = mgr
            .ensure_session_sandbox("t1", "s-writer-b", None, None)
            .await;
        assert!(
            matches!(b_blocked, Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")),
            "another writer MUST stay blocked while stuck sandbox is attached; got {:?}",
            b_blocked.err()
        );
        assert_eq!(state.lock().await.create_calls, creates_after_a);

        // Transient follow-up GET /sandboxes failure MUST also retain lease & writer ownership.
        state.lock().await.fail_list_503 = true;
        let list_err = mgr
            .destroy_sandbox_by_id("t1", &lease_a.sandbox_id)
            .await;
        assert!(matches!(list_err, Err(SandboxProviderError::Unavailable(_, _))));
        state.lock().await.fail_list_503 = false;
        assert!(mgr
            .list_leases(Some("t1"))
            .iter()
            .any(|l| l.sandbox_id == lease_a.sandbox_id));

        // destroy_all_sandboxes under DurableVolume MUST NOT release stuck lease or writer reservation.
        let destroyed_all = mgr.destroy_all_sandboxes().await;
        assert_eq!(destroyed_all, 0);
        assert!(mgr
            .list_leases(Some("t1"))
            .iter()
            .any(|l| l.sandbox_id == lease_a.sandbox_id));
        assert!(matches!(
            mgr.ensure_session_sandbox("t1", "s-writer-b", None, None)
                .await,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        ));

        // Once the sandbox actually detaches, destroy_sandbox_by_id succeeds and unlocks writer B.
        state
            .lock()
            .await
            .stuck_sandbox_ids
            .remove(&lease_a.sandbox_id);
        mgr.destroy_sandbox_by_id("t1", &lease_a.sandbox_id)
            .await
            .unwrap();
        assert!(mgr.list_leases(Some("t1")).is_empty());

        let (_p, lease_b) = mgr
            .ensure_session_sandbox("t1", "s-writer-b", None, None)
            .await
            .unwrap();
        assert_ne!(lease_b.sandbox_id, lease_a.sandbox_id);
    })
    .await;
}
