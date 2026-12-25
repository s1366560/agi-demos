//! Isolated loopback wire-protocol regression suite for Stage 2 defensive hardening:
//! - WS-D1 (P2): Remote sandbox loss/inactivity (`404`, `failed`, `paused`, omitted `state`) never
//!   falsely reports `Running` and transitions safely into recovery/reconciliation.
//! - WS-D2 (P2): Resume validates instance existence, state, tenant/session authorization, and
//!   durable volume bindings BEFORE issuing `POST /sandboxes/{id}/resume` (zero remote mutation on failure).
//! - WS-D3 (P3): Durable `create_sandbox` verifies actual returned/confirmed `volumeMounts` against
//!   the requested contract, cleans up non-compliant VMs, and fails closed if cleanup is unconfirmed.
//! - WS-D4 (P1 review): Transient `GET /sandboxes/{id}` probe failure in non-durable `PerSession`
//!   mode propagates the error and preserves the existing VM instead of destroying and replacing it.

use crate::common;

use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_sandbox_provider::{
    generate_scoped_volume_id, CloudSandboxProvider, SandboxProviderError, SandboxProviderRegistry,
    SandboxState, SessionSandboxConfig, SessionSandboxManager, VolumeCreateSpec, VolumeMountSpec,
};
use base64::Engine;
use common::defensive_server::{spawn_defensive_server, CreateMountMode};
use common::{fs_read_req, fs_write_req, make_cube_provider};

#[tokio::test]
async fn ws_d1_remote_inactive_sandbox_never_reports_running_and_recovers_safely() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_defensive_server().await;
        let cube = Arc::new(make_cube_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-stale").unwrap();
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
        mgr.bind_session_volume_mounts("t1", "s1", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-other", rw_mount)
            .unwrap();

        let (_p, lease1) = mgr
            .ensure_session_sandbox("t1", "s1", None, None)
            .await
            .unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"durable-state-v1");
        mgr.fs_op_for_session("t1", Some("s1"), fs_write_req("/workspace/state.txt", b64))
            .await
            .unwrap();

        // Case A: Remote sandbox transitions to `failed` and is stuck on DELETE.
        // Local provider & manager MUST detect `Failed` (never stale `Running`), fail closed,
        // update local lease state to `Failed`, and keep writer ownership locked.
        {
            let mut g = state.lock().await;
            g.sandboxes.get_mut(&lease1.sandbox_id).unwrap().state = "failed".into();
            g.stuck_sandbox_ids.insert(lease1.sandbox_id.clone());
        }
        let probed = cube.get_sandbox(&lease1.sandbox_id).await.unwrap().unwrap();
        assert_eq!(
            probed.state,
            SandboxState::Failed,
            "get_sandbox MUST reflect remote Failed state instead of stale cached Running"
        );

        let err = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(matches!(err, Err(SandboxProviderError::Conflict(_))));
        let leases = mgr.list_leases(Some("t1"));
        assert_eq!(leases.len(), 1);
        assert_eq!(
            leases[0].state,
            SandboxState::Failed,
            "manager lease state MUST be updated to Failed instead of falsely reporting Running"
        );
        // Competing writer MUST remain blocked while stuck failed sandbox is still attached.
        let competing = mgr
            .ensure_session_sandbox("t1", "s-other", None, None)
            .await;
        assert!(matches!(
            competing,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        ));

        // Case B: Once unstuck, ensure_session_sandbox terminates dead VM and recovers on same volume.
        state
            .lock()
            .await
            .stuck_sandbox_ids
            .remove(&lease1.sandbox_id);
        let (_p, lease2) = mgr
            .ensure_session_sandbox("t1", "s1", None, None)
            .await
            .unwrap();
        assert_ne!(lease2.sandbox_id, lease1.sandbox_id);
        assert_eq!(lease2.state, SandboxState::Running);
        let read2 = mgr
            .fs_op_for_session("t1", Some("s1"), fs_read_req("/workspace/state.txt"))
            .await
            .unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(read2.content_base64.unwrap())
                .unwrap(),
            b"durable-state-v1"
        );

        // Case C: Remote sandbox vanishes (HTTP 404). `get_sandbox` MUST return None (not cached Running).
        // If follow-up list fails (503), manager fails closed and marks local lease Unknown (not Running).
        {
            let mut g = state.lock().await;
            g.sandboxes.remove(&lease2.sandbox_id);
            g.fail_list_503 = true;
        }
        assert!(
            cube.get_sandbox(&lease2.sandbox_id)
                .await
                .unwrap()
                .is_none(),
            "get_sandbox MUST return None after remote 404"
        );
        let err_503 = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(matches!(
            err_503,
            Err(SandboxProviderError::Unavailable(_, _))
        ));
        assert_eq!(
            mgr.list_leases(Some("t1"))[0].state,
            SandboxState::Unknown,
            "lease state MUST transition away from Running when remote sandbox is missing"
        );

        // Once list recovers, manager recovers cleanly onto lease3 with data intact.
        state.lock().await.fail_list_503 = false;
        let (_p, lease3) = mgr
            .ensure_session_sandbox("t1", "s1", None, None)
            .await
            .unwrap();
        assert_ne!(lease3.sandbox_id, lease2.sandbox_id);
        assert_eq!(lease3.state, SandboxState::Running);

        // Case D: Remote sandbox externally paused while local lease says Running -> detected & resumed.
        state
            .lock()
            .await
            .sandboxes
            .get_mut(&lease3.sandbox_id)
            .unwrap()
            .state = "paused".into();
        let (_p, resumed_lease) = mgr
            .ensure_session_sandbox("t1", "s1", None, None)
            .await
            .unwrap();
        assert_eq!(resumed_lease.sandbox_id, lease3.sandbox_id);
        assert_eq!(resumed_lease.state, SandboxState::Running);
        assert_eq!(state.lock().await.resume_calls, 1);

        // Case E: Remote GET /sandboxes/{id} omits `state` field -> parsed as Unknown, NEVER Running.
        state
            .lock()
            .await
            .sandboxes
            .get_mut(&lease3.sandbox_id)
            .unwrap()
            .omit_state_on_get = true;
        let omitted = cube.get_sandbox(&lease3.sandbox_id).await.unwrap().unwrap();
        assert_eq!(
            omitted.state,
            SandboxState::Unknown,
            "missing remote state MUST parse as Unknown, never Running"
        );
    })
    .await;
}

#[tokio::test]
async fn ws_d2_resume_validates_instance_and_auth_before_mutating_remote_state() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_defensive_server().await;
        let cube = Arc::new(make_cube_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-resume").unwrap();
        let vol_other = generate_scoped_volume_id("t1", "p-resume-other").unwrap();
        for v in [&vol_id, &vol_other] {
            cube.create_volume(VolumeCreateSpec {
                name: v.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();
        }

        // Case A: Direct provider resume on unknown/unregistered sandbox MUST fail with 0 remote POST /resume calls.
        assert!(matches!(
            cube.resume_sandbox("sbx-never-registered").await,
            Err(SandboxProviderError::NotFound(_))
        ));
        assert_eq!(
            state.lock().await.resume_calls,
            0,
            "uncached resume MUST NOT call POST /sandboxes/{{id}}/resume"
        );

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
        mgr.bind_session_volume_mounts("t1", "s1", rw_mount.clone())
            .unwrap();
        let (_p, lease) = mgr
            .ensure_session_sandbox("t1", "s1", None, None)
            .await
            .unwrap();

        // Case B: Direct provider resume while remote sandbox is `running` or `failed` MUST NOT invoke POST /resume.
        assert!(matches!(
            cube.resume_sandbox(&lease.sandbox_id).await,
            Err(SandboxProviderError::Conflict(_))
        ));
        assert_eq!(state.lock().await.resume_calls, 0);

        state
            .lock()
            .await
            .sandboxes
            .get_mut(&lease.sandbox_id)
            .unwrap()
            .state = "failed".into();
        assert!(matches!(
            cube.resume_sandbox(&lease.sandbox_id).await,
            Err(SandboxProviderError::Conflict(_))
        ));
        assert_eq!(state.lock().await.resume_calls, 0);
        assert_eq!(
            state.lock().await.sandboxes[&lease.sandbox_id].state,
            "failed"
        );

        // Restore paused state properly.
        state
            .lock()
            .await
            .sandboxes
            .get_mut(&lease.sandbox_id)
            .unwrap()
            .state = "running".into();
        mgr.pause_sandbox_by_id("t1", &lease.sandbox_id)
            .await
            .unwrap();
        assert_eq!(
            state.lock().await.sandboxes[&lease.sandbox_id].state,
            "paused"
        );

        // Case C: Wrong tenant caller MUST fail without mutating remote state.
        assert!(matches!(
            mgr.resume_sandbox_by_id("t-other", &lease.sandbox_id).await,
            Err(SandboxProviderError::NotFound(_))
        ));
        assert_eq!(state.lock().await.resume_calls, 0);
        assert_eq!(
            state.lock().await.sandboxes[&lease.sandbox_id].state,
            "paused"
        );

        // Unbound or mismatched durable volume binding MUST fail without mutating remote state.
        mgr.unbind_session_volume_mounts("t1", "s1");
        assert!(matches!(
            mgr.resume_sandbox_by_id("t1", &lease.sandbox_id).await,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert_eq!(state.lock().await.resume_calls, 0);
        assert_eq!(
            state.lock().await.sandboxes[&lease.sandbox_id].state,
            "paused"
        );

        mgr.bind_session_volume_mounts(
            "t1",
            "s1",
            vec![VolumeMountSpec {
                volume_id: vol_other,
                mount_path: "/workspace".into(),
                read_only: false,
            }],
        )
        .unwrap();
        assert!(matches!(
            mgr.resume_sandbox_by_id("t1", &lease.sandbox_id).await,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert_eq!(state.lock().await.resume_calls, 0);

        // Remote tenant metadata mismatch MUST fail without mutating remote state.
        mgr.bind_session_volume_mounts("t1", "s1", rw_mount)
            .unwrap();
        state
            .lock()
            .await
            .sandboxes
            .get_mut(&lease.sandbox_id)
            .unwrap()
            .metadata
            .insert("agistack_tenant".into(), "t-other".into());
        assert!(matches!(
            mgr.resume_sandbox_by_id("t1", &lease.sandbox_id).await,
            Err(SandboxProviderError::DurabilityViolation(_) | SandboxProviderError::Conflict(_))
        ));
        assert_eq!(state.lock().await.resume_calls, 0);
        assert_eq!(
            state.lock().await.sandboxes[&lease.sandbox_id].state,
            "paused"
        );

        // Valid authorized resume succeeds and transitions remote + local state to Running.
        state
            .lock()
            .await
            .sandboxes
            .get_mut(&lease.sandbox_id)
            .unwrap()
            .metadata
            .insert("agistack_tenant".into(), "t1".into());
        let resumed = mgr
            .resume_sandbox_by_id("t1", &lease.sandbox_id)
            .await
            .unwrap();
        assert_eq!(resumed.state, SandboxState::Running);
        assert_eq!(state.lock().await.resume_calls, 1);
        assert_eq!(
            state.lock().await.sandboxes[&lease.sandbox_id].state,
            "running"
        );
    })
    .await;
}

#[tokio::test]
async fn ws_d3_durable_create_verifies_actual_volume_mounts_and_fails_closed() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_defensive_server().await;
        let cube = Arc::new(make_cube_provider(api_url, port));
        let vol_id = generate_scoped_volume_id("t1", "p-create-verify").unwrap();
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
        mgr.bind_session_volume_mounts("t1", "s1", rw_mount.clone())
            .unwrap();
        mgr.bind_session_volume_mounts("t1", "s-other", rw_mount)
            .unwrap();

        // Case A: Server ignores volumeMounts on both 201 and GET /sandboxes/{id}.
        // MUST fail closed (DurabilityViolation), clean up the non-compliant VM, and NOT report durable.
        state.lock().await.create_mount_mode = CreateMountMode::OmitInCreateAndGet;
        let res_empty = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(
            matches!(res_empty, Err(SandboxProviderError::DurabilityViolation(_))),
            "missing volumeMounts on create MUST fail closed with DurabilityViolation; got {:?}",
            res_empty.err()
        );
        assert!(
            state.lock().await.sandboxes.is_empty(),
            "non-compliant created sandbox MUST be destroyed before returning DurabilityViolation"
        );
        assert!(mgr.list_leases(Some("t1")).is_empty());

        // Case B1: Server silently downgrades mount to readOnly: true.
        state.lock().await.create_mount_mode = CreateMountMode::TamperReadOnlyTrue;
        let res_ro = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(matches!(
            res_ro,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert!(state.lock().await.sandboxes.is_empty());

        // Case B2: Server mounts volume at /unrelated instead of /workspace.
        state.lock().await.create_mount_mode = CreateMountMode::TamperWrongPath;
        let res_path = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(matches!(
            res_path,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert!(state.lock().await.sandboxes.is_empty());

        // Case C: Non-compliant VM created AND cleanup DELETE fails (503).
        // MUST escalate to Unavailable (unresolved) and retain pending create + writer reservation!
        {
            let mut g = state.lock().await;
            g.create_mount_mode = CreateMountMode::TamperWrongPath;
            g.fail_delete_503 = true;
        }
        let res_stuck = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(
            matches!(res_stuck, Err(SandboxProviderError::Unavailable(_, _))),
            "unconfirmed cleanup of non-compliant durable VM MUST fail closed with Unavailable; got {:?}",
            res_stuck.err()
        );
        assert!(mgr.has_pending_durable_create("t1", "s1"));
        assert_eq!(state.lock().await.sandboxes.len(), 1);
        let competing = mgr
            .ensure_session_sandbox("t1", "s-other", None, None)
            .await;
        assert!(matches!(
            competing,
            Err(SandboxProviderError::Conflict(ref m)) if m.contains("WORKSPACE_LEASE_HELD")
        ));

        // Recover DELETE and return compliant mounts via GET /sandboxes/{id} confirmation (Case D).
        {
            let mut g = state.lock().await;
            g.fail_delete_503 = false;
            g.create_mount_mode = CreateMountMode::OmitInCreatePresentInGet;
        }
        let (_p, verified_lease) = mgr
            .ensure_session_sandbox("t1", "s1", None, None)
            .await
            .unwrap();
        assert_eq!(verified_lease.state, SandboxState::Running);
        assert!(!mgr.has_pending_durable_create("t1", "s1"));
        assert_eq!(state.lock().await.sandboxes.len(), 1);

        // Case E: 201 omits mounts and GET /sandboxes/{id} reports abnormal `failed` state.
        mgr.destroy_sandbox_by_id("t1", &verified_lease.sandbox_id)
            .await
            .unwrap();
        state.lock().await.create_mount_mode = CreateMountMode::OmitInCreateFailedInGet;
        let res_failed_state = mgr.ensure_session_sandbox("t1", "s1", None, None).await;
        assert!(matches!(
            res_failed_state,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        assert!(state.lock().await.sandboxes.is_empty());
    })
    .await;
}

#[tokio::test]
async fn ws_d4_nondurable_probe_error_preserves_existing_sandbox_and_recovers() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_defensive_server().await;
        let cube = Arc::new(make_cube_provider(api_url, port));
        let mgr = SessionSandboxManager::new(
            SandboxProviderRegistry::new(),
            Arc::clone(&cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig {
                fallback_enabled: false,
                fallback_provider: None,
                ..Default::default()
            },
        );

        let (_p, lease1) = mgr
            .ensure_session_sandbox("t1", "s-nondur", None, None)
            .await
            .unwrap();
        assert_eq!(state.lock().await.create_calls, 1);

        // Transient GET /sandboxes/{id} 503 MUST propagate error and preserve the healthy original
        // VM instead of treating probe failure as absence and destroying/replacing it.
        state.lock().await.fail_get_503 = true;
        let probe_err = mgr
            .ensure_session_sandbox("t1", "s-nondur", None, None)
            .await;
        assert!(
            matches!(probe_err, Err(SandboxProviderError::Unavailable(_, _))),
            "transient liveness probe error must propagate; got {:?}",
            probe_err.err()
        );
        {
            let g = state.lock().await;
            assert_eq!(
                g.create_calls, 1,
                "probe error MUST NOT trigger replacement sandbox creation"
            );
            assert_eq!(
                g.delete_calls, 0,
                "probe error MUST NOT destroy existing healthy sandbox"
            );
            assert!(g.sandboxes.contains_key(&lease1.sandbox_id));
        }
        let leases = mgr.list_leases(Some("t1"));
        assert_eq!(leases.len(), 1);
        assert_eq!(leases[0].sandbox_id, lease1.sandbox_id);
        assert_eq!(leases[0].state, SandboxState::Unknown);

        // Once transient GET 503 clears, the exact same original sandbox is reused cleanly.
        state.lock().await.fail_get_503 = false;
        let (_p, lease2) = mgr
            .ensure_session_sandbox("t1", "s-nondur", None, None)
            .await
            .unwrap();
        assert_eq!(lease2.sandbox_id, lease1.sandbox_id);
        assert_eq!(lease2.state, SandboxState::Running);
        assert_eq!(state.lock().await.create_calls, 1);
        assert_eq!(state.lock().await.delete_calls, 0);
    })
    .await;
}
