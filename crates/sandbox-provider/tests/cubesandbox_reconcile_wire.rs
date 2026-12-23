//! Loopback wire-protocol verification suite for RFC 0002 Stage 2 (WS-V2):
//! - Cross-Pod warm handoff (`register_external_instance`) & graceful drain (`detach_local_leases_only`)
//! - Known-sandbox takeover fencing (`5xx` fail-closed, preserving unrelated read-only viewers)
//! - Post-201 crash orphan discovery via Cube-native `GET /sandboxes` (including `unknown` state) & `409 VolumeInUse`
//! - `delayed-create-after-empty-list`: fail-closed `HoldReconciling` on empty `GET /sandboxes`,
//!   no false-clear on deleting older known sandbox, automatic clear once late sandbox arrives & is deleted
//! - Provider-enforced fencing (Condition B): immediate clear on empty list + late stale-epoch `409 Conflict`

mod common;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_sandbox_provider::{
    apply_workspace_create_metadata, generate_scoped_volume_id, reconcile_workspace_attachments,
    CloudSandboxProvider, PendingCreateIntent, ReconcileClearReason, SandboxCreateSpec,
    SandboxProviderError, SandboxProviderRegistry, SandboxState, SessionSandboxConfig,
    SessionSandboxManager, VolumeCreateSpec, VolumeMountSpec, WorkspaceReconcileOutcome,
    WorkspaceReconcileRequest, META_CREATE_INTENT_ID, META_LEASE_EPOCH,
};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine;
use common::{fs_read_req, fs_write_req, make_cube_provider as make_provider};
use serde_json::{json, Value};
use tokio::sync::Mutex;

struct MockVol {
    files: HashMap<String, Vec<u8>>,
}

struct MockSbx {
    sandbox_id: String,
    template_id: String,
    state: String,
    mounts: Vec<Value>,
    metadata: BTreeMap<String, String>,
    access_token: String,
}

#[derive(Default)]
struct ReconcileWireState {
    volumes: HashMap<String, MockVol>,
    sandboxes: HashMap<String, MockSbx>,
    fail_list_503: bool,
    fail_delete_503: bool,
    stuck_sandbox_ids: std::collections::HashSet<String>,
    delayed_visible_sandbox: Option<MockSbx>,
    list_calls: usize,
    fenced_volume_epochs: HashMap<String, i64>,
    delete_calls: usize,
    next_id: usize,
}

impl ReconcileWireState {
    fn vol_refcount(&self, vol_id: &str) -> usize {
        self.sandboxes
            .values()
            .filter(|s| {
                s.mounts
                    .iter()
                    .any(|m| m.get("name").and_then(Value::as_str) == Some(vol_id))
            })
            .count()
    }
}

fn sbx_id_from_host(headers: &HeaderMap) -> Option<String> {
    let host = headers.get("host")?.to_str().ok()?;
    let after = host.strip_prefix("49983-")?;
    Some(after.split('.').next()?.to_string())
}

async fn spawn_reconcile_server() -> (String, u16, Arc<Mutex<ReconcileWireState>>) {
    let state = Arc::new(Mutex::new(ReconcileWireState::default()));
    let app = Router::new()
        .route("/volumes", post(h_create_vol))
        .route("/volumes/{id}", delete(h_delete_vol))
        .route("/sandboxes", get(h_list_sbx).post(h_create_sbx))
        .route("/sandboxes/{id}", delete(h_delete_sbx))
        .route("/health", get(|| async { StatusCode::NO_CONTENT }))
        .route("/files", get(h_envd_read).post(h_envd_write))
        .with_state(Arc::clone(&state));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{port}"), port, state)
}

async fn h_create_vol(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let name = body["name"].as_str().unwrap_or("").to_string();
    st.lock().await.volumes.insert(
        name.clone(),
        MockVol {
            files: HashMap::new(),
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({ "volumeID": name, "name": name, "driver": "juicefs" })),
    )
}

async fn h_delete_vol(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if !g.volumes.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "not found" })),
        );
    }
    if g.vol_refcount(&id) > 0 {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "code": "volume_in_use" })),
        );
    }
    g.volumes.remove(&id);
    (StatusCode::NO_CONTENT, Json(json!({})))
}

async fn h_list_sbx(State(st): State<Arc<Mutex<ReconcileWireState>>>) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if g.fail_list_503 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "cubeapi list unavailable" })),
        );
    }
    g.list_calls += 1;
    if g.list_calls >= 2 {
        if let Some(sbx) = g.delayed_visible_sandbox.take() {
            g.sandboxes.insert(sbx.sandbox_id.clone(), sbx);
        }
    }
    let items: Vec<Value> = g
        .sandboxes
        .values()
        .map(|s| {
            json!({
                "sandboxID": s.sandbox_id,
                "templateID": s.template_id,
                "state": s.state,
                "volumeMounts": s.mounts,
                "metadata": s.metadata,
            })
        })
        .collect();
    (StatusCode::OK, Json(Value::Array(items)))
}

async fn h_create_sbx(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    let mounts = body
        .get("volumeMounts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let metadata: BTreeMap<String, String> = body
        .get("metadata")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    // Optional provider-side epoch fencing (Condition B).
    if let Some(req_epoch) = metadata
        .get(META_LEASE_EPOCH)
        .and_then(|s| s.parse::<i64>().ok())
    {
        for m in &mounts {
            if !m["readOnly"].as_bool().unwrap_or(false) {
                if let Some(vol_id) = m["name"].as_str() {
                    if let Some(&min_epoch) = g.fenced_volume_epochs.get(vol_id) {
                        if req_epoch < min_epoch {
                            return (
                                StatusCode::CONFLICT,
                                Json(json!({
                                    "code": "stale_lease_epoch",
                                    "message": format!("lease epoch {req_epoch} < fenced {min_epoch}"),
                                })),
                            );
                        }
                    }
                }
            }
        }
    }

    g.next_id += 1;
    let id = format!("sbx-{}", g.next_id);
    let tpl = body["templateID"].as_str().unwrap_or("base").to_string();
    let tok = format!("tok-{id}");
    g.sandboxes.insert(
        id.clone(),
        MockSbx {
            sandbox_id: id.clone(),
            template_id: tpl.clone(),
            state: "running".into(),
            mounts: mounts.clone(),
            metadata: metadata.clone(),
            access_token: tok.clone(),
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "sandboxID": id,
            "templateID": tpl,
            "envdAccessToken": tok,
            "domain": "cube.local",
            "volumeMounts": mounts,
            "metadata": metadata,
        })),
    )
}

async fn h_delete_sbx(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    let mut g = st.lock().await;
    g.delete_calls += 1;
    if g.fail_delete_503 {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    if g.stuck_sandbox_ids.contains(&id) {
        return StatusCode::NO_CONTENT;
    }
    if g.sandboxes.remove(&id).is_some() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn h_envd_read(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> (StatusCode, Vec<u8>) {
    let g = st.lock().await;
    let Some(sbx_id) = sbx_id_from_host(&headers) else {
        return (StatusCode::BAD_REQUEST, Vec::new());
    };
    let Some(sbx) = g.sandboxes.get(&sbx_id) else {
        return (StatusCode::NOT_FOUND, Vec::new());
    };
    if headers.get("x-access-token").and_then(|v| v.to_str().ok())
        != Some(sbx.access_token.as_str())
    {
        return (StatusCode::UNAUTHORIZED, Vec::new());
    }
    let path = q.get("path").cloned().unwrap_or_default();
    for m in &sbx.mounts {
        if let Some(rel) = path.strip_prefix(m["path"].as_str().unwrap_or("")) {
            if let Some(vol) = g.volumes.get(m["name"].as_str().unwrap_or("")) {
                if let Some(bytes) = vol.files.get(rel) {
                    return (StatusCode::OK, bytes.clone());
                }
            }
        }
    }
    (StatusCode::NOT_FOUND, Vec::new())
}

async fn h_envd_write(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> StatusCode {
    let mut g = st.lock().await;
    let Some(sbx_id) = sbx_id_from_host(&headers) else {
        return StatusCode::BAD_REQUEST;
    };
    let path = q.get("path").cloned().unwrap_or_default();
    let target = g.sandboxes.get(&sbx_id).and_then(|sbx| {
        if headers.get("x-access-token").and_then(|v| v.to_str().ok())
            != Some(sbx.access_token.as_str())
        {
            return None;
        }
        sbx.mounts.iter().find_map(|m| {
            let rel = path.strip_prefix(m["path"].as_str()?)?.to_string();
            let vol_id = m["name"].as_str()?.to_string();
            Some((vol_id, rel))
        })
    });
    let Some((vol_id, rel)) = target else {
        return StatusCode::UNAUTHORIZED;
    };
    if let Some(vol) = g.volumes.get_mut(&vol_id) {
        vol.files.insert(rel, body.to_vec());
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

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
        let mut orphan_meta = BTreeMap::new();
        orphan_meta.insert("agistack_tenant".into(), "t1".into());
        orphan_meta.insert("agistack_workspace_id".into(), "ws-1".into());
        orphan_meta.insert(META_CREATE_INTENT_ID.into(), "intent-201".into());
        orphan_meta.insert(META_LEASE_EPOCH.into(), "1".into());

        let mut ro_meta = BTreeMap::new();
        ro_meta.insert("agistack_tenant".into(), "t1".into());
        ro_meta.insert("agistack_workspace_id".into(), "ws-1".into());
        ro_meta.insert("agistack_access_mode".into(), "read_only".into());

        {
            let mut g = state.lock().await;
            g.sandboxes.insert(
                "sbx-orphan-unknown".into(),
                MockSbx {
                    sandbox_id: "sbx-orphan-unknown".into(),
                    template_id: "base".into(),
                    state: "unknown".into(),
                    mounts: vec![
                        json!({ "name": vol_id, "path": "/workspace", "readOnly": false }),
                    ],
                    metadata: orphan_meta,
                    access_token: "tok-orphan".into(),
                },
            );
            g.sandboxes.insert(
                "sbx-ro-viewer".into(),
                MockSbx {
                    sandbox_id: "sbx-ro-viewer".into(),
                    template_id: "base".into(),
                    state: "running".into(),
                    mounts: vec![json!({ "name": vol_id, "path": "/workspace", "readOnly": true })],
                    metadata: ro_meta,
                    access_token: "tok-ro".into(),
                },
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
        //    clear the unseen `intent-delayed`!
        state.lock().await.sandboxes.insert(
            "sbx-old".into(),
            MockSbx {
                sandbox_id: "sbx-old".into(),
                template_id: "base".into(),
                state: "running".into(),
                mounts: vec![json!({ "name": vol_id, "path": "/workspace", "readOnly": false })],
                metadata: BTreeMap::from([
                    ("agistack_tenant".into(), "t1".into()),
                    ("agistack_workspace_id".into(), "ws-delay".into()),
                    (META_CREATE_INTENT_ID.into(), "intent-old".into()),
                    (META_LEASE_EPOCH.into(), "0".into()),
                ]),
                access_token: "tok-old".into(),
            },
        );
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

        // 3. Delayed create finally lands on CubeMaster -> next reconcile deletes it & unlocks (Condition A)!
        state.lock().await.sandboxes.insert(
            "sbx-late".into(),
            MockSbx {
                sandbox_id: "sbx-late".into(),
                template_id: "base".into(),
                state: "running".into(),
                mounts: vec![json!({ "name": vol_id, "path": "/workspace", "readOnly": false })],
                metadata: BTreeMap::from([
                    ("agistack_tenant".into(), "t1".into()),
                    ("agistack_workspace_id".into(), "ws-delay".into()),
                    (META_CREATE_INTENT_ID.into(), "intent-delayed".into()),
                    (META_LEASE_EPOCH.into(), "1".into()),
                ]),
                access_token: "tok-late".into(),
            },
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

        // 4. Condition B (provider_enforced_fencing=true): empty list clears immediately,
        //    and a delayed stale-epoch POST /sandboxes is rejected with HTTP 409 -> Conflict.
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
            g.delayed_visible_sandbox = Some(MockSbx {
                sandbox_id: "sbx-lagging".into(),
                template_id: "base".into(),
                state: "running".into(),
                mounts: vec![json!({ "name": vol_id, "path": "/workspace", "readOnly": false })],
                metadata: BTreeMap::from([
                    ("agistack_tenant".into(), "t1".into()),
                    ("agistack_workspace_id".into(), "ws-delay".into()),
                ]),
                access_token: "tok-lag".into(),
            });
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
