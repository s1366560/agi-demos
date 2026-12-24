//! Shared stateful loopback CubeAPI + `envd` wire server for Stage 2 integration tests.

#![allow(dead_code)]

pub mod defensive_server;
pub mod reconcile_server;

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use agistack_runtime::{SandboxFsOp, SandboxFsRequest};
use agistack_sandbox_provider::{CubeSandboxConfig, CubeSandboxProvider};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use tokio::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ApiLevel {
    V09,
    LegacyPre06,
    LegacyPre08,
    LegacyPre09,
}

pub struct MockVol {
    pub volume_id: String,
    pub name: String,
    pub driver: String,
    pub token: String,
    pub files: HashMap<String, Vec<u8>>,
}

pub struct MockSbx {
    pub sandbox_id: String,
    pub template_id: String,
    pub state: String,
    pub backend: String,
    pub mounts: Vec<Value>,
    pub metadata: BTreeMap<String, String>,
    pub local_vm_epoch: u32,
    pub pause_snapshot_id: Option<String>,
    pub pause_status_seq: Vec<String>,
    pub pause_polls: usize,
}

pub struct MockSnap {
    pub snapshot_id: String,
    pub name: Option<String>,
    pub sandbox_id: String,
    pub mode: String,
    pub backend: String,
    pub mounts_at_snap: Vec<Value>,
    pub vm_epoch_at_snap: u32,
    pub remote_status_seq: Vec<String>,
    pub polls: usize,
}

pub struct WireState {
    pub api_level: ApiLevel,
    pub outage_503: bool,
    pub fail_delete_503: bool,
    pub stuck_sandbox_ids: std::collections::HashSet<String>,
    pub create_sbx_calls: usize,
    pub default_backend: String,
    pub default_snap_status_seq: Option<Vec<String>>,
    pub default_pause_status_seq: Option<Vec<String>>,
    pub volumes: HashMap<String, MockVol>,
    pub sandboxes: HashMap<String, MockSbx>,
    pub snapshots: HashMap<String, MockSnap>,
    pub v1_volume_creates: usize,
    pub v2_volume_creates: usize,
    pub next_id: usize,
}

impl Default for WireState {
    fn default() -> Self {
        Self {
            api_level: ApiLevel::V09,
            outage_503: false,
            fail_delete_503: false,
            stuck_sandbox_ids: std::collections::HashSet::new(),
            create_sbx_calls: 0,
            default_backend: "cubestor".into(),
            default_snap_status_seq: None,
            default_pause_status_seq: None,
            volumes: HashMap::new(),
            sandboxes: HashMap::new(),
            snapshots: HashMap::new(),
            v1_volume_creates: 0,
            v2_volume_creates: 0,
            next_id: 1,
        }
    }
}

impl WireState {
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

    fn alloc_id(&mut self, prefix: &str) -> String {
        let id = format!("{prefix}-{}", self.next_id);
        self.next_id += 1;
        id
    }
}

fn sbx_id_from_host(headers: &HeaderMap) -> Option<String> {
    let host = headers.get("host")?.to_str().ok()?;
    let after = host.strip_prefix("49983-")?;
    Some(after.split('.').next()?.to_string())
}

pub fn fs_write_req(path: &str, content_b64: String) -> SandboxFsRequest {
    SandboxFsRequest {
        op: SandboxFsOp::WriteFile,
        path: path.into(),
        session_id: None,
        sandbox_id: None,
        provider: None,
        content_base64: Some(content_b64),
        recursive: false,
    }
}

pub fn fs_read_req(path: &str) -> SandboxFsRequest {
    SandboxFsRequest {
        op: SandboxFsOp::ReadFile,
        path: path.into(),
        session_id: None,
        sandbox_id: None,
        provider: None,
        content_base64: None,
        recursive: false,
    }
}

pub fn make_cube_provider(api_url: String, port: u16) -> CubeSandboxProvider {
    CubeSandboxProvider::new(CubeSandboxConfig {
        api_url,
        api_key: Some("cube-secret-api-key".into()),
        domain: "cube.local".into(),
        proxy_node_ip: Some("127.0.0.1".into()),
        proxy_port: port,
        proxy_scheme: Some("http".into()),
        default_template_id: "agistack-dev".into(),
        ..Default::default()
    })
    .unwrap()
}

pub async fn spawn_cube_wire_server() -> (String, u16, Arc<Mutex<WireState>>) {
    let state = Arc::new(Mutex::new(WireState::default()));
    let app = Router::new()
        .route("/volumes", get(h_list_vols).post(h_create_vol_v1))
        .route("/v2/volumes", post(h_create_vol_v2))
        .route("/volumes/{id}", get(h_get_vol).delete(h_delete_vol))
        .route("/volumes/{id}/content-url", post(h_content_url))
        .route("/sandboxes", get(h_list_sbx).post(h_create_sbx))
        .route("/sandboxes/{id}", get(h_get_sbx).delete(h_delete_sbx))
        .route("/sandboxes/{id}/pause", post(h_pause_sbx))
        .route("/sandboxes/{id}/volumes", post(h_attach_vol))
        .route("/sandboxes/{id}/snapshots", post(h_create_snap))
        .route("/sandboxes/{id}/rollback", post(h_rollback_snap))
        .route("/snapshots", get(h_list_snaps))
        .route("/snapshots/{id}", delete(h_delete_snap))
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

async fn h_list_vols(State(st): State<Arc<Mutex<WireState>>>) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    if g.api_level == ApiLevel::LegacyPre06 {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    let items: Vec<Value> = g
        .volumes
        .values()
        .map(|v| json!({ "volumeID": v.volume_id, "name": v.name, "driver": v.driver }))
        .collect();
    (StatusCode::OK, Json(Value::Array(items)))
}

async fn h_create_vol_v1(
    State(st): State<Arc<Mutex<WireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if g.api_level == ApiLevel::LegacyPre06 {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    g.v1_volume_creates += 1;
    let name = body["name"].as_str().unwrap_or("").to_string();
    let driver = body["driver"].as_str().unwrap_or("juicefs").to_string();
    let token = format!("vol-secret-tok-{name}");
    g.volumes.insert(
        name.clone(),
        MockVol {
            volume_id: name.clone(),
            name: name.clone(),
            driver: driver.clone(),
            token: token.clone(),
            files: HashMap::new(),
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({ "volumeID": name, "name": name, "driver": driver, "token": token })),
    )
}

async fn h_create_vol_v2(
    State(st): State<Arc<Mutex<WireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if matches!(g.api_level, ApiLevel::LegacyPre06 | ApiLevel::LegacyPre08) {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    g.v2_volume_creates += 1;
    let name = body["name"].as_str().unwrap_or("").to_string();
    let driver = body["driver"].as_str().unwrap_or("s3").to_string();
    let token = format!("vol-v2-secret-{name}");
    g.volumes.insert(
        name.clone(),
        MockVol {
            volume_id: name.clone(),
            name: name.clone(),
            driver: driver.clone(),
            token: token.clone(),
            files: HashMap::new(),
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({ "volumeID": name, "name": name, "driver": driver, "token": token })),
    )
}

async fn h_get_vol(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    if g.api_level == ApiLevel::LegacyPre06 {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    match g.volumes.get(&id) {
        Some(v) => (
            StatusCode::OK,
            Json(json!({
                "volumeID": v.volume_id,
                "name": v.name,
                "driver": v.driver,
                "token": v.token,
            })),
        ),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "volume not found" })),
        ),
    }
}

async fn h_delete_vol(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if g.api_level == ApiLevel::LegacyPre06 {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    if !g.volumes.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "volume not found" })),
        );
    }
    if g.vol_refcount(&id) > 0 {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "code": "volume_in_use", "message": "volume is mounted" })),
        );
    }
    g.volumes.remove(&id);
    (StatusCode::NO_CONTENT, Json(json!({})))
}

async fn h_content_url(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
    Json(_body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    if g.api_level != ApiLevel::V09 {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    let Some(vol) = g.volumes.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "volume not found" })),
        );
    };
    if vol.driver == "juicefs" {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "message": "juicefs plugin does not implement presign" })),
        );
    }
    (
        StatusCode::OK,
        Json(json!({
            "url": format!("https://s3.local/bucket/{id}/file?X-Amz-Signature=supersecret"),
            "expiresAtMs": 1_900_000_000_000u64,
        })),
    )
}

async fn h_list_sbx(State(st): State<Arc<Mutex<WireState>>>) -> (StatusCode, Json<Value>) {
    let g = st.lock().await;
    if g.outage_503 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "cubeapi down" })),
        );
    }
    let list: Vec<Value> = g
        .sandboxes
        .values()
        .map(|s| {
            json!({
                "sandboxID": s.sandbox_id,
                "templateID": s.template_id,
                "state": s.state,
                "backend": s.backend,
                "volumeMounts": s.mounts,
                "metadata": s.metadata,
                "pauseSnapshotID": s.pause_snapshot_id,
            })
        })
        .collect();
    (StatusCode::OK, Json(Value::Array(list)))
}

async fn h_create_sbx(
    State(st): State<Arc<Mutex<WireState>>>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if g.outage_503 {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "message": "cubeapi down" })),
        );
    }
    g.create_sbx_calls += 1;
    let id = g.alloc_id("sbx");
    let tpl = body["templateID"].as_str().unwrap_or("base").to_string();
    let mounts = body
        .get("volumeMounts")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let metadata: BTreeMap<String, String> = body
        .get("metadata")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let backend = g.default_backend.clone();
    let pause_seq = g
        .default_pause_status_seq
        .clone()
        .unwrap_or_else(|| vec!["pending".into(), "inprogress".into(), "ready".into()]);
    let token = format!("envd-tok-{id}");
    g.sandboxes.insert(
        id.clone(),
        MockSbx {
            sandbox_id: id.clone(),
            template_id: tpl.clone(),
            state: "running".into(),
            backend: backend.clone(),
            mounts: mounts.clone(),
            metadata: metadata.clone(),
            local_vm_epoch: 1,
            pause_snapshot_id: None,
            pause_status_seq: pause_seq,
            pause_polls: 0,
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "sandboxID": id,
            "templateID": tpl,
            "envdAccessToken": token,
            "domain": "cube.local",
            "backend": backend,
            "volumeMounts": mounts,
            "metadata": metadata,
        })),
    )
}

async fn h_get_sbx(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    let Some(s) = g.sandboxes.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "sandbox not found" })),
        );
    };
    let pause_remote_status = if s.state == "paused" {
        if s.backend == "xfs" || s.pause_status_seq.is_empty() {
            Value::Null
        } else {
            let idx = s.pause_polls.min(s.pause_status_seq.len() - 1);
            s.pause_polls += 1;
            Value::String(s.pause_status_seq[idx].clone())
        }
    } else {
        Value::Null
    };
    (
        StatusCode::OK,
        Json(json!({
            "sandboxID": s.sandbox_id,
            "templateID": s.template_id,
            "state": s.state,
            "backend": s.backend,
            "volumeMounts": s.mounts,
            "metadata": s.metadata,
            "pauseSnapshotID": s.pause_snapshot_id,
            "pauseRemoteStatus": pause_remote_status,
        })),
    )
}

async fn h_delete_sbx(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    let mut g = st.lock().await;
    if g.fail_delete_503 {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    if g.stuck_sandbox_ids.contains(&id) {
        return StatusCode::NO_CONTENT;
    }
    g.sandboxes.remove(&id);
    StatusCode::NO_CONTENT
}

async fn h_pause_sbx(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    let mut g = st.lock().await;
    if let Some(s) = g.sandboxes.get_mut(&id) {
        s.state = "paused".into();
        s.pause_snapshot_id = Some(format!("psnap-{}", s.sandbox_id));
        s.pause_polls = 0;
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn h_attach_vol(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    if g.api_level != ApiLevel::V09 {
        return (StatusCode::NOT_FOUND, Json(json!("404 page not found")));
    }
    let Some(s) = g.sandboxes.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "sandbox not found" })),
        );
    };
    if s.state == "paused" {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "message": "sandbox is paused" })),
        );
    }
    let vol_id = body["volumeID"].as_str().unwrap_or("").to_string();
    let path = body["path"].as_str().unwrap_or("").to_string();
    let ro = body["readOnly"].as_bool().unwrap_or(false);
    s.mounts
        .push(json!({ "name": vol_id, "path": path, "readOnly": ro }));
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn h_create_snap(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    let Some(sbx) = g.sandboxes.get(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "sandbox not found" })),
        );
    };
    let mode = body["mode"].as_str().unwrap_or("full").to_string();
    let has_rw_vol = sbx
        .mounts
        .iter()
        .any(|m| !m.get("readOnly").and_then(Value::as_bool).unwrap_or(false));
    if mode == "fs-only" && has_rw_vol {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "snapshot_filesystem_only_shared_volume_unsupported",
                "message": "fs-only snapshot unsupported with writable plugin volume",
            })),
        );
    }
    let mounts = sbx.mounts.clone();
    let backend = sbx.backend.clone();
    let vm_epoch = sbx.local_vm_epoch;
    let snap_id = g.alloc_id("snap");
    let name = body.get("name").and_then(Value::as_str).map(str::to_string);
    let remote_status_seq = if backend == "xfs" {
        Vec::new()
    } else {
        g.default_snap_status_seq
            .clone()
            .unwrap_or_else(|| vec!["pending".into(), "inprogress".into(), "ready".into()])
    };
    let initial_remote = remote_status_seq.first().cloned();
    g.snapshots.insert(
        snap_id.clone(),
        MockSnap {
            snapshot_id: snap_id.clone(),
            name: name.clone(),
            sandbox_id: id.clone(),
            mode: mode.clone(),
            backend: backend.clone(),
            mounts_at_snap: mounts.clone(),
            vm_epoch_at_snap: vm_epoch,
            remote_status_seq,
            polls: 0,
        },
    );
    (
        StatusCode::CREATED,
        Json(json!({
            "snapshotID": snap_id,
            "name": name,
            "sandboxID": id,
            "mode": mode,
            "backend": backend,
            "remoteStatus": initial_remote,
            "volumeMounts": mounts,
        })),
    )
}

async fn h_list_snaps(
    State(st): State<Arc<Mutex<WireState>>>,
    Query(q): Query<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    let name_filter = q.get("name").cloned();
    let sbx_filter = q.get("sandboxID").cloned();
    let mut out = Vec::new();
    for snap in g.snapshots.values_mut() {
        if let Some(ref nf) = name_filter {
            if snap.name.as_deref() != Some(nf.as_str()) && snap.snapshot_id != *nf {
                continue;
            }
        }
        if let Some(ref sf) = sbx_filter {
            if snap.sandbox_id != *sf {
                continue;
            }
        }
        let remote_status = if snap.remote_status_seq.is_empty() {
            Value::Null
        } else {
            let idx = snap.polls.min(snap.remote_status_seq.len() - 1);
            snap.polls += 1;
            Value::String(snap.remote_status_seq[idx].clone())
        };
        out.push(json!({
            "snapshotID": snap.snapshot_id,
            "name": snap.name,
            "sandboxID": snap.sandbox_id,
            "mode": snap.mode,
            "backend": snap.backend,
            "remoteStatus": remote_status,
            "volumeMounts": snap.mounts_at_snap,
        }));
    }
    (StatusCode::OK, Json(Value::Array(out)))
}

async fn h_delete_snap(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
) -> StatusCode {
    st.lock().await.snapshots.remove(&id);
    StatusCode::NO_CONTENT
}

async fn h_rollback_snap(
    State(st): State<Arc<Mutex<WireState>>>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut g = st.lock().await;
    let snap_id = body["snapshotID"].as_str().unwrap_or("").to_string();
    let Some(snap) = g.snapshots.get(&snap_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "snapshot not found" })),
        );
    };
    let expected_mounts = snap.mounts_at_snap.clone();
    let target_epoch = snap.vm_epoch_at_snap;
    let Some(sbx) = g.sandboxes.get_mut(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "message": "sandbox not found" })),
        );
    };
    if sbx.mounts != expected_mounts {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "snapshot_rollback_volume_mounts_changed",
                "message": "cannot rollback after volume mounts changed",
            })),
        );
    }
    sbx.local_vm_epoch = target_epoch;
    (StatusCode::OK, Json(json!({ "ok": true })))
}

async fn h_envd_read(
    State(st): State<Arc<Mutex<WireState>>>,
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
    let path = q.get("path").cloned().unwrap_or_default();
    for m in &sbx.mounts {
        let mount_path = m["path"].as_str().unwrap_or("");
        let vol_id = m["name"].as_str().unwrap_or("");
        if let Some(rel) = path.strip_prefix(mount_path) {
            if let Some(vol) = g.volumes.get(vol_id) {
                if let Some(bytes) = vol.files.get(rel) {
                    return (StatusCode::OK, bytes.clone());
                }
            }
        }
    }
    (StatusCode::NOT_FOUND, Vec::new())
}

async fn h_envd_write(
    State(st): State<Arc<Mutex<WireState>>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: axum::body::Bytes,
) -> StatusCode {
    let mut g = st.lock().await;
    let Some(sbx_id) = sbx_id_from_host(&headers) else {
        return StatusCode::BAD_REQUEST;
    };
    let path = q.get("path").cloned().unwrap_or_default();
    let target_vol = g.sandboxes.get(&sbx_id).and_then(|sbx| {
        sbx.mounts.iter().find_map(|m| {
            let mount_path = m["path"].as_str()?;
            let rel = path.strip_prefix(mount_path)?.to_string();
            let vol_id = m["name"].as_str()?.to_string();
            let ro = m["readOnly"].as_bool().unwrap_or(false);
            Some((vol_id, rel, ro))
        })
    });
    let Some((vol_id, rel, ro)) = target_vol else {
        return StatusCode::NOT_FOUND;
    };
    if ro {
        return StatusCode::FORBIDDEN;
    }
    if let Some(vol) = g.volumes.get_mut(&vol_id) {
        vol.files.insert(rel, body.to_vec());
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}
