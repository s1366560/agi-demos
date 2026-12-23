#![cfg(feature = "in-host")]

//! Cross-tenant recording isolation, RBAC (`agistack.opensky:use`), timed
//! auto-completion persistence, and failed-stop non-wedging recovery tests for
//! `agistack.opensky`.

#[path = "support/recording_mock.rs"]
mod recording_mock;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_desktop_control::{
    ConsentTokenRegistry, DesktopControlPort, DesktopHardwareArbiter, DesktopNativeDriver,
    FakeDesktopDriver, FakeSurfaceBridge, SurfaceBridgeTransport,
};
use agistack_opensky_contracts::{OpenskyRecordingDto, OpenskyStatusDto, OPENSKY_PLUGIN_ID};
use agistack_opensky_plugin::OpenskyFactory;
use agistack_runtime::{
    HostKernel, InMemoryScopedStorage, PluginFactory, PluginHttpRequest, PluginHttpResponse,
    PrincipalContext, ScopedDesktopPort,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

struct TempDataDir(PathBuf);

impl TempDataDir {
    fn new() -> Self {
        let dir =
            std::env::temp_dir().join(format!("agistack-opensky-rec-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp data_dir");
        Self(dir)
    }
}

impl Drop for TempDataDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct RecordingHarness {
    kernel: HostKernel,
    bridge: Arc<FakeSurfaceBridge>,
    _data_dir: TempDataDir,
}

async fn setup_recording_harness() -> RecordingHarness {
    let data_dir = TempDataDir::new();
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let port = Arc::new(
        DesktopControlPort::new(
            arbiter,
            consent,
            driver as Arc<dyn DesktopNativeDriver>,
            Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
        )
        .with_data_dir(data_dir.0.clone()),
    );
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let plugin = OpenskyFactory::new().build();
    let grants = plugin.manifest().permissions.required.clone();
    kernel
        .mount_plugin(plugin, None, Some(grants))
        .await
        .expect("mount agistack.opensky");

    RecordingHarness {
        kernel,
        bridge,
        _data_dir: data_dir,
    }
}

async fn call_route_as(
    kernel: &HostKernel,
    principal: &PrincipalContext,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> PluginHttpResponse {
    let matched = kernel
        .routes()
        .match_route(OPENSKY_PLUGIN_ID, method, path)
        .unwrap_or_else(|| panic!("route '{method} {path}' not registered"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: OPENSKY_PLUGIN_ID.to_string(),
        relative_path: path.to_string(),
        full_path: format!("/api/v1/p/{OPENSKY_PLUGIN_ID}{path}"),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: principal.clone(),
        trace_id: "test-trace".into(),
    };
    (matched.handler)(req).await
}

fn parse_json<T: serde::de::DeserializeOwned>(resp: &PluginHttpResponse) -> T {
    let bytes = resp.body_bytes();
    serde_json::from_slice(bytes).unwrap_or_else(|e| {
        panic!(
            "failed to decode JSON (status {}): {e}; body={}",
            resp.status,
            String::from_utf8_lossy(bytes)
        )
    })
}

fn principal_for(tenant_id: &str, user_id: &str, role: &str, perms: &[&str]) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant_id.into(),
        user_id: user_id.into(),
        email: format!("{user_id}@{tenant_id}.local"),
        role: role.into(),
        permissions: perms.iter().map(|p| (*p).to_string()).collect(),
        auth_method: "session".into(),
    }
}

#[tokio::test]
async fn recordings_enforce_tenant_isolation_and_use_permission() {
    let h = setup_recording_harness().await;
    let webm = recording_mock::install_mock_recording_bridge(&h.bridge, 4000);

    let tenant_a = principal_for("tenant-a", "alice", "member", &["agistack.opensky:use"]);
    let tenant_b = principal_for("tenant-b", "bob", "member", &["agistack.opensky:use"]);
    let unprivileged = principal_for("tenant-a", "guest", "viewer", &[]);

    // 1. Missing `agistack.opensky:use` gets 403 on GET /recordings, POST /recordings, and `record 2s`.
    let calls_before_denied = h.bridge.recorded_calls().len();
    let denied_get = call_route_as(&h.kernel, &unprivileged, "GET", "/recordings", None).await;
    assert_eq!(denied_get.status, 403);
    let denied_post = call_route_as(
        &h.kernel,
        &unprivileged,
        "POST",
        "/recordings",
        Some(json!({ "action": "start", "duration_seconds": 2 })),
    )
    .await;
    assert_eq!(denied_post.status, 403);
    let denied_cmd = call_route_as(
        &h.kernel,
        &unprivileged,
        "POST",
        "/command",
        Some(json!({ "text": "/record 2", "locale": "en" })),
    )
    .await;
    assert_eq!(denied_cmd.status, 403);
    assert_eq!(
        h.bridge.recorded_calls().len(),
        calls_before_denied,
        "denied callers must never reach the desktop recording bridge"
    );

    // 2. Tenant A starts a 5s recording.
    let started_resp = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/recordings",
        Some(json!({ "action": "start", "duration_seconds": 5 })),
    )
    .await;
    assert_eq!(started_resp.status, 200);
    let started: OpenskyRecordingDto = parse_json(&started_resp);
    assert_eq!(started.status, "recording");

    let status_a: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/status", None).await);
    let status_b: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &tenant_b, "GET", "/status", None).await);
    assert!(status_a.recording_active);
    assert!(
        !status_b.recording_active,
        "Tenant B status must not expose Tenant A's active recording"
    );

    // 3. Tenant B cannot list Tenant A's recordings or stop Tenant A's recording by ID or via /stop.
    let list_b: Vec<OpenskyRecordingDto> =
        parse_json(&call_route_as(&h.kernel, &tenant_b, "GET", "/recordings", None).await);
    assert!(
        list_b.is_empty(),
        "Tenant B must not see Tenant A's recordings"
    );

    let calls_before_b = h.bridge.recorded_calls().len();
    let hijack_stop = call_route_as(
        &h.kernel,
        &tenant_b,
        "POST",
        "/recordings",
        Some(json!({ "action": "stop", "recording_id": started.id })),
    )
    .await;
    assert_eq!(
        hijack_stop.status, 404,
        "Tenant B must get 404 trying to stop Tenant A's recording_id"
    );
    assert_eq!(
        h.bridge.recorded_calls().len(),
        calls_before_b,
        "cross-tenant recording stop must fail before calling bridge"
    );

    // Tenant B emergency stop must not stop Tenant A's recording.
    let b_estop = call_route_as(&h.kernel, &tenant_b, "POST", "/stop", None).await;
    assert_eq!(b_estop.status, 200);
    assert!(
        !h.bridge
            .recorded_calls()
            .iter()
            .any(|c| c.method == "capture.record_stop"),
        "Tenant B emergency stop must never invoke capture.record_stop for Tenant A"
    );
    let status_a_still: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/status", None).await);
    assert!(status_a_still.recording_active);

    // 4. Tenant A stops its own recording and persists the artifact strictly in its own list.
    let stop_a = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/recordings",
        Some(json!({ "action": "stop", "recording_id": started.id })),
    )
    .await;
    assert_eq!(stop_a.status, 200);
    let list_a: Vec<OpenskyRecordingDto> =
        parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/recordings", None).await);
    assert_eq!(list_a.len(), 1);
    assert_eq!(list_a[0].status, "completed");
    let saved = list_a[0].output_path.as_deref().expect("saved output_path");
    assert_eq!(std::fs::read(saved).expect("read saved webm"), webm);

    let list_b_after: Vec<OpenskyRecordingDto> =
        parse_json(&call_route_as(&h.kernel, &tenant_b, "GET", "/recordings", None).await);
    assert!(list_b_after.is_empty());
}

#[tokio::test]
async fn timed_record_1s_auto_completes_and_persists_webm_without_manual_stop() {
    let h = setup_recording_harness().await;
    let webm = recording_mock::install_mock_recording_bridge(&h.bridge, 1000);
    let tenant_a = principal_for("tenant-auto", "alice", "member", &["agistack.opensky:use"]);

    let cmd = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/command",
        Some(json!({ "text": "/record 1", "locale": "en" })),
    )
    .await;
    assert_eq!(cmd.status, 200);

    let status_during: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/status", None).await);
    assert!(status_during.recording_active);

    // Wait up to 2.5s for the bounded auto-finalize timer (1s + 250ms margin) to persist WebM.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(2500);
    let mut completed_dto: Option<OpenskyRecordingDto> = None;
    while tokio::time::Instant::now() < deadline {
        let status: OpenskyStatusDto =
            parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/status", None).await);
        let list: Vec<OpenskyRecordingDto> =
            parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/recordings", None).await);
        if !status.recording_active
            && list
                .first()
                .is_some_and(|r| r.status == "completed" && r.output_path.is_some())
        {
            completed_dto = list.into_iter().next();
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let dto = completed_dto.expect("timed 1s recording must auto-finalize and persist .webm");
    let saved = dto.output_path.as_deref().expect("persisted path");
    assert!(saved.ends_with(".webm"));
    assert_eq!(std::fs::read(saved).expect("read auto-saved webm"), webm);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(saved).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Late explicit stop with the already-completed recording_id must stay idempotent and not clobber status.
    let late_stop = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/recordings",
        Some(json!({ "action": "stop", "recording_id": dto.id })),
    )
    .await;
    assert_eq!(late_stop.status, 200);
    let list_after: Vec<OpenskyRecordingDto> =
        parse_json(&call_route_as(&h.kernel, &tenant_a, "GET", "/recordings", None).await);
    assert_eq!(list_after[0].status, "completed");
}

#[tokio::test]
async fn failed_record_stop_clears_recording_active_so_state_never_wedges() {
    let h = setup_recording_harness().await;
    let fail_next_stop = Arc::new(AtomicBool::new(true));
    let fail_flag = Arc::clone(&fail_next_stop);
    let webm = vec![0x1a_u8, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01];
    let webm_b64 = BASE64_STANDARD.encode(&webm);

    h.bridge.set_handler(Arc::new(move |method, _scope, p| {
        if method == "capture.record_start" {
            Ok(json!({
                "recording_id": p["recording_id"],
                "status": "recording",
                "max_duration_ms": p["max_duration_ms"],
            }))
        } else if method == "capture.record_stop" {
            if fail_flag.swap(false, Ordering::SeqCst) {
                Err("Hidden capture window closed unexpectedly".into())
            } else {
                Ok(json!({
                    "recording_id": p["recording_id"],
                    "mime_type": "video/webm",
                    "duration_ms": 2000,
                    "data_base64": webm_b64,
                }))
            }
        } else {
            Ok(json!({ "ok": true }))
        }
    }));

    let tenant = principal_for(
        "tenant-recover",
        "alice",
        "member",
        &["agistack.opensky:use"],
    );

    // 1. Start a 5s recording, then stop when backend returns an error.
    let started = call_route_as(
        &h.kernel,
        &tenant,
        "POST",
        "/command",
        Some(json!({ "text": "/record 5", "locale": "en" })),
    )
    .await;
    assert_eq!(started.status, 200);

    let failed_stop = call_route_as(
        &h.kernel,
        &tenant,
        "POST",
        "/recordings",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(failed_stop.status, 503);

    // 2. recording_active MUST be cleared and entry marked failed (no permanent wedge!).
    let status_after_fail: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &tenant, "GET", "/status", None).await);
    assert!(
        !status_after_fail.recording_active,
        "failed stop must clear recording_active"
    );
    let list_after_fail: Vec<OpenskyRecordingDto> =
        parse_json(&call_route_as(&h.kernel, &tenant, "GET", "/recordings", None).await);
    assert_eq!(list_after_fail.len(), 1);
    assert_eq!(list_after_fail[0].status, "failed");

    // 3. Subsequent recording starts and completes cleanly.
    let second = call_route_as(
        &h.kernel,
        &tenant,
        "POST",
        "/recordings",
        Some(json!({ "action": "start", "duration_seconds": 3 })),
    )
    .await;
    assert_eq!(second.status, 200);
    let ok_stop = call_route_as(
        &h.kernel,
        &tenant,
        "POST",
        "/recordings",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(ok_stop.status, 200);
    let list_final: Vec<OpenskyRecordingDto> =
        parse_json(&call_route_as(&h.kernel, &tenant, "GET", "/recordings", None).await);
    assert_eq!(list_final.len(), 2);
    assert_eq!(list_final[0].status, "completed");
    let saved = list_final[0].output_path.as_deref().expect("saved path");
    assert_eq!(std::fs::read(saved).expect("read second webm"), webm);
}
