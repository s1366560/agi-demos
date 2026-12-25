//! Stateful loopback CubeAPI + `envd` mock server dedicated to WS-V2 reconciliation tests.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use agistack_sandbox_provider::META_LEASE_EPOCH;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::Mutex;

pub struct MockVol {
    pub files: HashMap<String, Vec<u8>>,
}

pub struct MockSbx {
    pub sandbox_id: String,
    pub template_id: String,
    pub state: String,
    pub mounts: Vec<Value>,
    pub metadata: BTreeMap<String, String>,
    pub access_token: String,
}

#[derive(Default)]
pub struct ReconcileWireState {
    pub volumes: HashMap<String, MockVol>,
    pub sandboxes: HashMap<String, MockSbx>,
    pub fail_list_503: bool,
    pub fail_list_on_call: Option<usize>,
    pub fail_create_503: bool,
    pub fail_health_503: bool,
    pub fail_delete_503: bool,
    pub create_calls: usize,
    pub stuck_sandbox_ids: HashSet<String>,
    pub delayed_visible_sandbox: Option<MockSbx>,
    pub list_calls: usize,
    pub fenced_volume_epochs: HashMap<String, i64>,
    pub delete_calls: usize,
    pub next_id: usize,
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

pub fn mk_sbx(id: &str, state: &str, vol: &str, ro: bool, meta: &[(&str, &str)]) -> MockSbx {
    MockSbx {
        sandbox_id: id.into(),
        template_id: "base".into(),
        state: state.into(),
        mounts: vec![json!({ "name": vol, "path": "/workspace", "readOnly": ro })],
        metadata: meta
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect(),
        access_token: format!("tok-{id}"),
    }
}

fn sbx_id_from_host(headers: &HeaderMap) -> Option<String> {
    let host = headers.get("host")?.to_str().ok()?;
    let after = host.strip_prefix("49983-")?;
    Some(after.split('.').next()?.to_string())
}

pub async fn spawn_reconcile_server() -> (String, u16, Arc<Mutex<ReconcileWireState>>) {
    let state = Arc::new(Mutex::new(ReconcileWireState::default()));
    let app = Router::new()
        .route("/volumes", post(h_create_vol))
        .route("/volumes/{id}", delete(h_delete_vol))
        .route("/sandboxes", get(h_list_sbx).post(h_create_sbx))
        .route("/sandboxes/{id}", get(h_get_sbx).delete(h_delete_sbx))
        .route("/health", get(h_health))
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
    g.list_calls += 1;
    if g.fail_list_503 || g.fail_list_on_call == Some(g.list_calls) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "cubeapi list unavailable" })),
        );
    }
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
    g.create_calls += 1;
    if g.fail_create_503 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "ambiguous create 503" })),
        );
    }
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

async fn h_get_sbx(
    State(st): State<Arc<Mutex<ReconcileWireState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    match g.sandboxes.get(&id) {
        Some(s) => (
            StatusCode::OK,
            Json(json!({
                "sandboxID": s.sandbox_id,
                "templateID": s.template_id,
                "state": s.state,
                "volumeMounts": s.mounts,
                "metadata": s.metadata,
            })),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "not found" })),
        ),
    }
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

async fn h_health(State(st): State<Arc<Mutex<ReconcileWireState>>>) -> StatusCode {
    if st.lock().await.fail_health_503 {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::NO_CONTENT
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
