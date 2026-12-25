//! Stateful loopback CubeAPI + `envd` mock server dedicated to Stage 2-Fix defensive tests.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::Mutex;

#[derive(Clone, Default)]
pub enum CreateMountMode {
    #[default]
    Normal,
    OmitInCreateAndGet,
    OmitInCreatePresentInGet,
    TamperReadOnlyTrue,
    TamperWrongPath,
    OmitInCreateFailedInGet,
}

pub struct MockSbx {
    pub sandbox_id: String,
    pub template_id: String,
    pub state: String,
    pub omit_state_on_get: bool,
    pub mounts: Vec<Value>,
    pub metadata: BTreeMap<String, String>,
    pub access_token: String,
}

#[derive(Default)]
pub struct DefensiveWireState {
    pub volumes: HashMap<String, HashMap<String, Vec<u8>>>,
    pub sandboxes: HashMap<String, MockSbx>,
    pub stuck_sandbox_ids: HashSet<String>,
    pub fail_get_503: bool,
    pub fail_list_503: bool,
    pub fail_delete_503: bool,
    pub create_mount_mode: CreateMountMode,
    pub create_calls: usize,
    pub delete_calls: usize,
    pub resume_calls: usize,
    pub next_id: usize,
}

fn sbx_id_from_host(headers: &HeaderMap) -> Option<String> {
    let host = headers.get("host")?.to_str().ok()?;
    let after = host.strip_prefix("49983-")?;
    Some(after.split('.').next()?.to_string())
}

pub async fn spawn_defensive_server() -> (String, u16, Arc<Mutex<DefensiveWireState>>) {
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
    if g.fail_get_503 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "get 503" })),
        );
    }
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
    g.create_calls += 1;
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
