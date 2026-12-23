//! Loopback wire-protocol verification suite for RFC 0002 Stage 2 (WS-V2):
//! - Cross-Pod warm handoff (`register_external_instance`) & graceful drain (`detach_local_leases_only`)
//! - Known-sandbox takeover fencing (`5xx` fail-closed, preserving unrelated read-only viewers)
//! - Post-201 crash orphan discovery via Cube-native `GET /sandboxes` (including `unknown` state) & `409 VolumeInUse`
//! - `delayed-create-after-empty-list`: fail-closed `HoldReconciling` on empty `GET /sandboxes`,
//!   no false-clear on deleting older known sandbox, automatic clear once late sandbox arrives & is deleted
//! - Provider-enforced fencing (Condition B): immediate clear on empty list + late stale-epoch `409 Conflict`

mod common;

use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_sandbox_provider::{
    apply_workspace_create_metadata, generate_scoped_volume_id, reconcile_workspace_attachments,
    CloudSandboxProvider, PendingCreateIntent, ReconcileClearReason, SandboxCreateSpec,
    SandboxProviderError, SandboxProviderRegistry, SandboxState, SessionSandboxConfig,
    SessionSandboxManager, VolumeCreateSpec, VolumeMountSpec, WorkspaceReconcileOutcome,
    WorkspaceReconcileRequest, META_CREATE_INTENT_ID, META_LEASE_EPOCH,
};
use base64::Engine;
use common::reconcile_server::{mk_sbx, spawn_reconcile_server};
use common::{fs_read_req, fs_write_req, make_cube_provider as make_provider};

#[tokio::test]
async fn ws_v2_a_cross_pod_warm_handoff_and_graceful_drain_preserves_sandbox() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let pod_a_cube = Arc::new(make_provider(api_url.clone(), port));
        let pod_b_cube = Arc::new(make_provider(api_url, port));

        let vol_id = generate_scoped_volume_id("t1", "p1").unwrap();
        pod_a_cube
            .create_volume(VolumeCreateSpec {
                name: vol_id.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();

        let sbx_a = pod_a_cube
            .create_sandbox(SandboxCreateSpec {
                tenant_id: "t1".into(),
                session_id: "s1".into(),
                volume_mounts: vec![VolumeMountSpec {
                    volume_id: vol_id.clone(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(!format!("{sbx_a:?}").contains("tok-sbx-"));

        let b64 = base64::engine::general_purpose::STANDARD.encode(b"written-on-pod-a");
        pod_a_cube
            .fs_op(
                &sbx_a.sandbox_id,
                fs_write_req("/workspace/state.txt", b64.clone()),
            )
            .await
            .unwrap();

        // Pod A manager gracefully detaches local leases without destroying remote MicroVMs.
        // DurableVolume mode MUST reject sessions without a bound persistent volume mount!
        let reg = SandboxProviderRegistry::new();
        let mgr_a = SessionSandboxManager::new_durable(
            reg,
            Arc::clone(&pod_a_cube) as Arc<dyn CloudSandboxProvider>,
            SessionSandboxConfig::cloud_durable_cubesandbox(),
        )
        .unwrap();
        assert!(matches!(
            mgr_a
                .ensure_session_sandbox("t1", "s-unbound", None, None)
                .await,
            Err(SandboxProviderError::DurabilityViolation(_))
        ));
        mgr_a
            .bind_session_volume_mounts(
                "t1",
                "s-mgr",
                vec![VolumeMountSpec {
                    volume_id: vol_id.clone(),
                    mount_path: "/workspace".into(),
                    read_only: false,
                }],
            )
            .unwrap();
        let (_p, lease) = mgr_a
            .ensure_session_sandbox("t1", "s-mgr", None, None)
            .await
            .unwrap();
        let mgr_sbx = pod_a_cube
            .get_sandbox(&lease.sandbox_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mgr_sbx.volume_mounts.len(), 1);
        assert_eq!(mgr_sbx.volume_mounts[0].volume_id, vol_id);
        assert_eq!(mgr_a.list_leases(Some("t1")).len(), 1);
        let detached = mgr_a.detach_local_leases_only().await;
        assert_eq!(detached.len(), 1);
        assert!(mgr_a.list_leases(Some("t1")).is_empty());
        assert_eq!(
            state.lock().await.delete_calls,
            0,
            "graceful detach MUST NOT destroy persistent remote sandboxes"
        );

        // Pod B starts cold (empty local cache) and rehydrates sbx_a with decrypted token.
        assert!(pod_b_cube
            .fs_op(&sbx_a.sandbox_id, fs_read_req("/workspace/state.txt"))
            .await
            .is_err());
        pod_b_cube
            .register_external_instance(sbx_a.clone())
            .unwrap();
        let read_b = pod_b_cube
            .fs_op(&sbx_a.sandbox_id, fs_read_req("/workspace/state.txt"))
            .await
            .unwrap();
        assert_eq!(read_b.content_base64.as_deref(), Some(b64.as_str()));
    })
    .await;
}

#[tokio::test]
async fn ws_v2_bc_takeover_fencing_and_post_201_crash_unknown_orphan_reconcile() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let provider = make_provider(api_url, port);
        let vol_id = generate_scoped_volume_id("t1", "p1").unwrap();
        provider
            .create_volume(VolumeCreateSpec {
                name: vol_id.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();

        // Insert a post-201 crash orphan in Cube-native `unknown` state + an unrelated RO viewer.
        {
            let mut g = state.lock().await;
            g.sandboxes.insert(
                "sbx-orphan-unknown".into(),
                mk_sbx(
                    "sbx-orphan-unknown",
                    "unknown",
                    &vol_id,
                    false,
                    &[
                        ("agistack_tenant", "t1"),
                        ("agistack_project", "p1"),
                        ("agistack_workspace_id", "ws-1"),
                        (META_CREATE_INTENT_ID, "intent-201"),
                        (META_LEASE_EPOCH, "1"),
                    ],
                ),
            );
            g.sandboxes.insert(
                "sbx-ro-viewer".into(),
                mk_sbx(
                    "sbx-ro-viewer",
                    "running",
                    &vol_id,
                    true,
                    &[
                        ("agistack_tenant", "t1"),
                        ("agistack_project", "p1"),
                        ("agistack_workspace_id", "ws-1"),
                        ("agistack_access_mode", "read_only"),
                    ],
                ),
            );
        }

        // Cube-native list_remote_sandboxes MUST include `unknown` state.
        let remote = provider.list_remote_sandboxes().await.unwrap();
        assert!(remote
            .iter()
            .any(|s| s.sandbox_id == "sbx-orphan-unknown" && s.state == SandboxState::Unknown));

        let req = WorkspaceReconcileRequest {
            tenant_id: "t1".into(),
            project_id: "p1".into(),
            workspace_id: "ws-1".into(),
            volume_id: vol_id.clone(),
            known_active_sandbox_id: None,
            current_lease_epoch: 2,
            pending_intent: Some(PendingCreateIntent {
                intent_id: "intent-201".into(),
                lease_epoch: 1,
                started_at_ms: 1000,
            }),
            provider_enforced_fencing: false,
            include_readonly_mounts: false,
        };

        // Fail-closed when GET /sandboxes returns 503.
        state.lock().await.fail_list_503 = true;
        assert!(matches!(
            reconcile_workspace_attachments(&provider, &req)
                .await
                .unwrap_err(),
            SandboxProviderError::Unavailable(_, _)
        ));
        state.lock().await.fail_list_503 = false;

        // Fail-closed when DELETE succeeds with 204 but sandbox stays stuck in `unknown` on re-list.
        state
            .lock()
            .await
            .stuck_sandbox_ids
            .insert("sbx-orphan-unknown".into());
        let stuck_out = reconcile_workspace_attachments(&provider, &req)
            .await
            .unwrap();
        assert!(matches!(
            stuck_out,
            WorkspaceReconcileOutcome::HoldReconciling {
                ref remaining_sandbox_ids,
                ..
            } if remaining_sandbox_ids == &vec!["sbx-orphan-unknown".to_string()]
        ));
        state
            .lock()
            .await
            .stuck_sandbox_ids
            .remove("sbx-orphan-unknown");

        // Fail-closed when DELETE returns 503.
        state.lock().await.fail_delete_503 = true;
        let err = reconcile_workspace_attachments(&provider, &req)
            .await
            .unwrap_err();
        assert!(matches!(err, SandboxProviderError::Unavailable(_, _)));

        // Once DELETE succeeds, orphan is terminated, RO viewer preserved, intent cleared (Condition A).
        state.lock().await.fail_delete_503 = false;
        let outcome = reconcile_workspace_attachments(&provider, &req)
            .await
            .unwrap();
        assert_eq!(
            outcome,
            WorkspaceReconcileOutcome::Cleared {
                destroyed_sandbox_ids: vec!["sbx-orphan-unknown".into()],
                reason: ReconcileClearReason::ProviderConfirmedTerminal,
            }
        );
        assert!(state.lock().await.sandboxes.contains_key("sbx-ro-viewer"));

        // Volume delete still fails 409 because RO viewer holds refcount -> reconcile with include_readonly_mounts=true!
        assert!(matches!(
            provider.delete_volume(&vol_id).await.unwrap_err(),
            SandboxProviderError::VolumeInUse(_)
        ));
        let del_req = WorkspaceReconcileRequest {
            pending_intent: None,
            include_readonly_mounts: true,
            ..req
        };
        let del_out = reconcile_workspace_attachments(&provider, &del_req)
            .await
            .unwrap();
        assert_eq!(
            del_out,
            WorkspaceReconcileOutcome::Cleared {
                destroyed_sandbox_ids: vec!["sbx-ro-viewer".into()],
                reason: ReconcileClearReason::NoPendingIntentAndClean,
            }
        );
        provider.delete_volume(&vol_id).await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn ws_v2_de_delayed_create_after_empty_list_holds_reconciling_and_provider_fencing_409() {
    with_global_policy_async(GlobalNetworkPolicyConfig::unrestricted(), || async {
        let (api_url, port, state) = spawn_reconcile_server().await;
        let provider = make_provider(api_url, port);
        let vol_id = generate_scoped_volume_id("t1", "p1").unwrap();
        provider
            .create_volume(VolumeCreateSpec {
                name: vol_id.clone(),
                driver: Some("juicefs".into()),
                private_data: None,
            })
            .await
            .unwrap();

        // 1. Standard CubeSandbox v0.9.1 (provider_enforced_fencing=false):
        //    GET /sandboxes returns empty while `intent-delayed` is still pending -> MUST HOLD RECONCILING!
        let req = WorkspaceReconcileRequest {
            tenant_id: "t1".into(),
            project_id: "p1".into(),
            workspace_id: "ws-delay".into(),
            volume_id: vol_id.clone(),
            known_active_sandbox_id: None,
            current_lease_epoch: 2,
            pending_intent: Some(PendingCreateIntent {
                intent_id: "intent-delayed".into(),
                lease_epoch: 1,
                started_at_ms: 1000,
            }),
            provider_enforced_fencing: false,
            include_readonly_mounts: false,
        };
        let hold = reconcile_workspace_attachments(&provider, &req)
            .await
            .unwrap();
        assert!(matches!(
            hold,
            WorkspaceReconcileOutcome::HoldReconciling { .. }
        ));

        // 2. Even if an older known sandbox `sbx-old` IS found and deleted, that MUST NOT falsely
        //    clear the unseen `intent-delayed`! Also insert a sibling project's sandbox sharing the
        //    same workspace_id (`ws-delay`) on a DIFFERENT volume: reconciling `p1` MUST NOT touch `p2`!
        let other_proj_vol = generate_scoped_volume_id("t1", "p2").unwrap();
        {
            let mut g = state.lock().await;
            g.sandboxes.insert(
                "sbx-old".into(),
                mk_sbx(
                    "sbx-old",
                    "running",
                    &vol_id,
                    false,
                    &[
                        ("agistack_tenant", "t1"),
                        ("agistack_project", "p1"),
                        ("agistack_workspace_id", "ws-delay"),
                        (META_CREATE_INTENT_ID, "intent-old"),
                        (META_LEASE_EPOCH, "0"),
                    ],
                ),
            );
            g.sandboxes.insert(
                "sbx-other-project".into(),
                mk_sbx(
                    "sbx-other-project",
                    "running",
                    &other_proj_vol,
                    false,
                    &[
                        ("agistack_tenant", "t1"),
                        ("agistack_project", "p2"),
                        ("agistack_workspace_id", "ws-delay"),
                        ("agistack_volume_id", &other_proj_vol),
                    ],
                ),
            );
        }
        let req_with_old = WorkspaceReconcileRequest {
            known_active_sandbox_id: Some("sbx-old".into()),
            ..req.clone()
        };
        let still_hold = reconcile_workspace_attachments(&provider, &req_with_old)
            .await
            .unwrap();
        assert!(matches!(
            still_hold,
            WorkspaceReconcileOutcome::HoldReconciling {
                ref destroyed_sandbox_ids,
                ..
            } if destroyed_sandbox_ids == &vec!["sbx-old".to_string()]
        ));
        assert!(
            state.lock().await.sandboxes.contains_key("sbx-other-project"),
            "reconciling project p1 MUST NOT terminate project p2's sandbox sharing workspace_id"
        );

        // 3. Delayed create finally lands on CubeMaster -> next reconcile deletes it & unlocks (Condition A)!
        state.lock().await.sandboxes.insert(
            "sbx-late".into(),
            mk_sbx(
                "sbx-late",
                "running",
                &vol_id,
                false,
                &[
                    ("agistack_tenant", "t1"),
                    ("agistack_project", "p1"),
                    ("agistack_workspace_id", "ws-delay"),
                    (META_CREATE_INTENT_ID, "intent-delayed"),
                    (META_LEASE_EPOCH, "1"),
                ],
            ),
        );
        let cleared_a = reconcile_workspace_attachments(&provider, &req)
            .await
            .unwrap();
        assert_eq!(
            cleared_a,
            WorkspaceReconcileOutcome::Cleared {
                destroyed_sandbox_ids: vec!["sbx-late".into()],
                reason: ReconcileClearReason::ProviderConfirmedTerminal,
            }
        );

        // 4. Condition B (provider_enforced_fencing=true): MUST STILL hold reconciling when
        //    `pending_intent.lease_epoch >= current_lease_epoch`, and clear ONLY when strictly older!
        let same_epoch_fenced = WorkspaceReconcileRequest {
            provider_enforced_fencing: true,
            pending_intent: Some(PendingCreateIntent {
                intent_id: "intent-same-epoch".into(),
                lease_epoch: 3,
                started_at_ms: 2000,
            }),
            current_lease_epoch: 3,
            ..req.clone()
        };
        assert!(matches!(
            reconcile_workspace_attachments(&provider, &same_epoch_fenced)
                .await
                .unwrap(),
            WorkspaceReconcileOutcome::HoldReconciling { .. }
        ));

        let fenced_req = WorkspaceReconcileRequest {
            provider_enforced_fencing: true,
            pending_intent: Some(PendingCreateIntent {
                intent_id: "intent-stale-fenced".into(),
                lease_epoch: 2,
                started_at_ms: 2000,
            }),
            current_lease_epoch: 3,
            ..req.clone()
        };
        let cleared_b = reconcile_workspace_attachments(&provider, &fenced_req)
            .await
            .unwrap();
        assert_eq!(
            cleared_b,
            WorkspaceReconcileOutcome::Cleared {
                destroyed_sandbox_ids: Vec::new(),
                reason: ReconcileClearReason::ProviderEnforcedFencing,
            }
        );

        state
            .lock()
            .await
            .fenced_volume_epochs
            .insert(vol_id.clone(), 3);
        let mut stale_spec = SandboxCreateSpec {
            tenant_id: "t1".into(),
            session_id: "s-stale".into(),
            volume_mounts: vec![VolumeMountSpec {
                volume_id: vol_id.clone(),
                mount_path: "/workspace".into(),
                read_only: false,
            }],
            ..Default::default()
        };
        apply_workspace_create_metadata(
            &mut stale_spec,
            "p1",
            "ws-delay",
            &vol_id,
            "intent-stale-fenced",
            2,
            false,
        );
        let conflict = provider.create_sandbox(stale_spec).await.unwrap_err();
        assert!(matches!(conflict, SandboxProviderError::Conflict(ref m) if m.contains("stale_lease_epoch")));

        // 5. Unlisted `known_active_sandbox_id` omitted from initial GET /sandboxes MUST still
        //    be recorded in `destroyed_ids` and trigger a follow-up GET /sandboxes verification!
        {
            let mut g = state.lock().await;
            g.sandboxes.clear();
            g.list_calls = 0;
            g.delayed_visible_sandbox = Some(mk_sbx(
                "sbx-lagging",
                "running",
                &vol_id,
                false,
                &[
                    ("agistack_tenant", "t1"),
                    ("agistack_project", "p1"),
                    ("agistack_workspace_id", "ws-delay"),
                ],
            ));
        }
        let lag_out = reconcile_workspace_attachments(
            &provider,
            &WorkspaceReconcileRequest {
                known_active_sandbox_id: Some("sbx-lagging".into()),
                current_lease_epoch: 4,
                pending_intent: None,
                provider_enforced_fencing: false,
                ..req
            },
        )
        .await
        .unwrap();
        assert!(matches!(
            lag_out,
            WorkspaceReconcileOutcome::HoldReconciling {
                ref destroyed_sandbox_ids,
                ref remaining_sandbox_ids,
                ..
            } if destroyed_sandbox_ids == &vec!["sbx-lagging".to_string()]
                && remaining_sandbox_ids == &vec!["sbx-lagging".to_string()]
        ));
    })
    .await;
}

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
