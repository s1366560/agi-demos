//! Isolated loopback wire-protocol regression suite for Stage 2 defensive hardening:
//! - WS-D1 (P2): Remote sandbox loss/inactivity (`404`, `failed`, `paused`, omitted `state`) never
//!   falsely reports `Running` and transitions safely into recovery/reconciliation.
//! - WS-D2 (P2): Resume validates instance existence, state, tenant/session authorization, and
//!   durable volume bindings BEFORE issuing `POST /sandboxes/{id}/resume` (zero remote mutation on failure).
//! - WS-D3 (P3): Durable `create_sandbox` verifies actual returned/confirmed `volumeMounts` against
//!   the requested contract, cleans up non-compliant VMs, and fails closed if cleanup is unconfirmed.

mod common;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use agistack_net_guard::{with_global_policy_async, GlobalNetworkPolicyConfig};
use agistack_sandbox_provider::{
    generate_scoped_volume_id, CloudSandboxProvider, SandboxProviderError, SandboxProviderRegistry,
    SandboxState, SessionSandboxConfig, SessionSandboxManager, VolumeCreateSpec, VolumeMountSpec,
};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use common::{fs_read_req, fs_write_req, make_cube_provider};
use serde_json::{json, Value};
use tokio::sync::Mutex;

#[derive(Clone, Default)]
enum CreateMountMode {
    #[default]
    Normal,
    OmitInCreateAndGet,
    OmitInCreatePresentInGet,
    TamperReadOnlyTrue,
    TamperWrongPath,
    OmitInCreateFailedInGet,
}

struct MockSbx {
    sandbox_id: String,
    template_id: String,
    state: String,
    omit_state_on_get: bool,
    mounts: Vec<Value>,
    metadata: BTreeMap<String, String>,
    access_token: String,
}

#[derive(Default)]
struct DefensiveWireState {
    volumes: HashMap<String, HashMap<String, Vec<u8>>>,
    sandboxes: HashMap<String, MockSbx>,
    stuck_sandbox_ids: HashSet<String>,
    fail_list_503: bool,
    fail_delete_503: bool,
    create_mount_mode: CreateMountMode,
    resume_calls: usize,
    next_id: usize,
}

fn sbx_id_from_host(headers: &HeaderMap) -> Option<String> {
    let host = headers.get("host")?.to_str().ok()?;
    let after = host.strip_prefix("49983-")?;
    Some(after.split('.').next()?.to_string())
}

async fn spawn_defensive_server() -> (String, u16, Arc<Mutex<DefensiveWireState>>) {
    let state = Arc::new(Mutex::new(DefensiveWireState::default()));
    let app = Router::new()
        .route("/volumes", post(h_create_vol))
        .route("/sandboxes", get(h_list_sbx).post(h_create_sbx))
        .route("/sandboxes/{id}", get(h_get_sbx).delete(h_delete_sbx))
        .route("/sandboxes/{id}/pause", post(h_pause_sbx))
        .route("/sandboxes/{id}/resume", post(h_resume_sbx))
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
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let name = body["name"].as_str().unwrap_or("").to_string();
    st.lock().await.volumes.insert(name.clone(), HashMap::new());
    (
        StatusCode::CREATED,
        Json(json!({ "volumeID": name, "name": name, "driver": "juicefs" })),
    )
}

async fn h_list_sbx(State(st): State<Arc<Mutex<DefensiveWireState>>>) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    if g.fail_list_503 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "list 503" })),
        );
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

async fn h_get_sbx(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    let Some(s) = g.sandboxes.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "sandbox not found" })),
        );
    };
    let mut obj = serde_json::Map::new();
    obj.insert("sandboxID".into(), json!(s.sandbox_id));
    obj.insert("templateID".into(), json!(s.template_id));
    if !s.omit_state_on_get {
        obj.insert("state".into(), json!(s.state));
    }
    obj.insert("volumeMounts".into(), json!(s.mounts));
    obj.insert("metadata".into(), json!(s.metadata));
    (StatusCode::OK, Json(Value::Object(obj)))
}

async fn h_create_sbx(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    g.next_id += 1;
    let id = format!("sbx-d-{}", g.next_id);
    let tpl = body["templateID"].as_str().unwrap_or("base").to_string();
    let req_mounts = body
        .get("volumeMounts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let metadata: BTreeMap<String, String> = body
        .get("metadata")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let tok = format!("tok-{id}");

    let (stored_state, stored_mounts, resp_mounts) = match g.create_mount_mode {
        CreateMountMode::Normal => ("running".to_string(), req_mounts.clone(), req_mounts),
        CreateMountMode::OmitInCreateAndGet => ("running".to_string(), Vec::new(), Vec::new()),
        CreateMountMode::OmitInCreatePresentInGet => {
            ("running".to_string(), req_mounts, Vec::new())
        }
        CreateMountMode::TamperReadOnlyTrue => {
            let tampered: Vec<Value> = req_mounts
                .into_iter()
                .map(|mut m| {
                    m["readOnly"] = json!(true);
                    m
                })
                .collect();
            ("running".to_string(), tampered.clone(), tampered)
        }
        CreateMountMode::TamperWrongPath => {
            let tampered: Vec<Value> = req_mounts
                .into_iter()
                .map(|mut m| {
                    m["path"] = json!("/unrelated");
                    m
                })
                .collect();
            ("running".to_string(), tampered.clone(), tampered)
        }
        CreateMountMode::OmitInCreateFailedInGet => ("failed".to_string(), req_mounts, Vec::new()),
    };

    g.sandboxes.insert(
        id.clone(),
        MockSbx {
            sandbox_id: id.clone(),
            template_id: tpl.clone(),
            state: stored_state,
            omit_state_on_get: false,
            mounts: stored_mounts,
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
            "volumeMounts": resp_mounts,
            "metadata": metadata,
        })),
    )
}

async fn h_delete_sbx(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    let mut g = st.lock().await;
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

async fn h_pause_sbx(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    let mut g = st.lock().await;
    if let Some(s) = g.sandboxes.get_mut(&id) {
        s.state = "paused".into();
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn h_resume_sbx(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    let mut g = st.lock().await;
    g.resume_calls += 1;
    if let Some(s) = g.sandboxes.get_mut(&id) {
        s.state = "running".into();
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn h_envd_read(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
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
            if let Some(files) = g.volumes.get(m["name"].as_str().unwrap_or("")) {
                if let Some(bytes) = files.get(rel) {
                    return (StatusCode::OK, bytes.clone());
                }
            }
        }
    }
    (StatusCode::NOT_FOUND, Vec::new())
}

async fn h_envd_write(
    State(st): State<Arc<Mutex<DefensiveWireState>>>,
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
        return StatusCode::NOT_FOUND;
    };
    if let Some(files) = g.volumes.get_mut(&vol_id) {
        files.insert(rel, body.to_vec());
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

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
