//! Unit tests for managed artifact WebM recording on [`DesktopControlPort`]:
//! strict `<data_dir>/plugins/<plugin_id>/recordings/<timestamp>-<id>.webm` containment,
//! `0o600` POSIX permissions, duration clamping `1..=15s`, `<= 32 MiB` cap,
//! path traversal rejection, and symlink-escape rejection.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use agistack_runtime::{
    DesktopInspectRequest, DesktopLeaseScope, PrincipalContext, ScopedDesktopPort,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::json;

use super::DesktopControlPort;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::DesktopNativeDriver;
use crate::driver_fake::FakeDesktopDriver;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &PathBuf {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn scope_for(plugin_id: &str) -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: plugin_id.into(),
        generation: 1,
        lease_id: format!("{plugin_id}:1:0"),
    }
}

fn valid_webm_bytes() -> Vec<u8> {
    vec![0x1a, 0x45, 0xdf, 0xa3, 0x9f, 0x42, 0x86, 0x81, 0x01]
}

#[tokio::test]
async fn desktop_control_recording_writes_strictly_inside_plugin_recordings_dir_and_rejects_traversal(
) {
    let temp = TempDirGuard::new("agistack-rec-test");
    let data_dir = temp.path().join("data");
    let outside_dir = temp.path().join("outside");
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    let webm_bytes = valid_webm_bytes();
    let webm_b64 = BASE64_STANDARD.encode(&webm_bytes);

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let stop_b64 = webm_b64.clone();
    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "capture.record_start" => Ok(json!({
            "recording_id": params["recording_id"],
            "status": "recording",
            "mime_type": "video/webm",
            "max_duration_ms": params["max_duration_ms"],
        })),
        "capture.record_stop" => Ok(json!({
            "recording_id": params["recording_id"],
            "mime_type": "video/webm",
            "duration_ms": 5000,
            "byte_length": 9,
            "data_base64": stop_b64,
        })),
        _ => Ok(json!({ "ok": true })),
    }));

    let port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::clone(&consent),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    )
    .with_data_dir(data_dir.clone());

    let principal = PrincipalContext::local_desktop();
    let scope = scope_for("agistack.opensky");

    // 1. Duration strictly clamped 1..=15s; RecordStart -> RecordStop saves strictly inside
    //    <data_dir>/plugins/<plugin_id>/recordings/<timestamp>-<id>.webm at 0o600.
    let start_resp = port
        .inspect_call(
            &principal,
            scope.clone(),
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-safe-1".into()),
                display_id: Some("display-1".into()),
                window_id: None,
                fps: Some(60),
                max_duration_ms: Some(90_000),
            },
        )
        .await
        .unwrap();
    assert!(start_resp.ok, "record_start failed: {:?}", start_resp.error);
    let bridge_calls = bridge.recorded_calls();
    let start_call = bridge_calls
        .iter()
        .find(|c| c.method == "capture.record_start")
        .expect("bridge must receive capture.record_start");
    assert_eq!(start_call.params["max_duration_ms"], json!(15_000));
    assert_eq!(start_call.params["fps"], json!(30));

    let stop_resp = port
        .inspect_call(
            &principal,
            scope.clone(),
            DesktopInspectRequest::RecordStop {
                recording_id: "rec-safe-1".into(),
            },
        )
        .await
        .unwrap();
    assert!(stop_resp.ok, "record_stop failed: {:?}", stop_resp.error);
    let output_path = PathBuf::from(
        stop_resp.data["output_path"]
            .as_str()
            .expect("output_path present"),
    );
    let expected_dir = fs::canonicalize(&data_dir)
        .unwrap()
        .join("plugins")
        .join("agistack.opensky")
        .join("recordings");
    assert_eq!(output_path.parent(), Some(expected_dir.as_path()));
    let file_name = output_path.file_name().unwrap().to_str().unwrap();
    assert!(
        file_name.ends_with("-rec-safe-1.webm"),
        "unexpected filename: {file_name}"
    );
    assert_eq!(fs::read(&output_path).unwrap(), webm_bytes);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&output_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "recording artifact must have mode 0o600");
    }

    // 2. Reject path traversal plugin_ids before calling bridge or touching filesystem.
    let calls_before_bad = bridge.recorded_calls().len();
    for bad_plugin in [
        "../escape",
        "agistack/opensky",
        "agistack\\opensky",
        "..",
        ".",
        "bad..id",
        "bad\0id",
    ] {
        let bad_resp = port
            .inspect_call(
                &principal,
                scope_for(bad_plugin),
                DesktopInspectRequest::RecordStart {
                    recording_id: Some("rec-bad".into()),
                    display_id: None,
                    window_id: None,
                    fps: Some(15),
                    max_duration_ms: Some(5000),
                },
            )
            .await
            .unwrap();
        assert!(
            !bad_resp.ok,
            "malicious plugin_id '{bad_plugin}' must be rejected"
        );
    }
    assert_eq!(
        bridge.recorded_calls().len(),
        calls_before_bad,
        "invalid plugin_id must fail before invoking Electron bridge"
    );

    // 3. Reject path traversal recording_id.
    let bad_rec = port
        .inspect_call(
            &principal,
            scope.clone(),
            DesktopInspectRequest::RecordStart {
                recording_id: Some("../pwn".into()),
                display_id: None,
                window_id: None,
                fps: Some(15),
                max_duration_ms: Some(5000),
            },
        )
        .await
        .unwrap();
    assert!(!bad_rec.ok, "traversal recording_id must be rejected");

    // 4. Reject symlink escape inside <data_dir>/plugins/<plugin_id>/recordings.
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let sym_plugin_dir = data_dir.join("plugins").join("ext.symlink");
        fs::create_dir_all(&sym_plugin_dir).unwrap();
        symlink(&outside_dir, sym_plugin_dir.join("recordings")).unwrap();

        let sym_scope = scope_for("ext.symlink");
        let sym_start = port
            .inspect_call(
                &principal,
                sym_scope.clone(),
                DesktopInspectRequest::RecordStart {
                    recording_id: Some("rec-sym".into()),
                    display_id: None,
                    window_id: None,
                    fps: Some(15),
                    max_duration_ms: Some(2000),
                },
            )
            .await
            .unwrap();
        // Either start or stop must reject the symlink escape and write ZERO files outside data_dir.
        if sym_start.ok {
            let sym_stop = port
                .inspect_call(
                    &principal,
                    sym_scope,
                    DesktopInspectRequest::RecordStop {
                        recording_id: "rec-sym".into(),
                    },
                )
                .await
                .unwrap();
            assert!(!sym_stop.ok, "symlink escape must be rejected on save");
        }
        assert_eq!(
            fs::read_dir(&outside_dir).unwrap().count(),
            0,
            "zero files may ever be written through symlink outside data_dir"
        );
    }

    // 5. Reject payload exceeding 32 MiB byte cap and non-video/webm MIME type.
    let oversize = vec![0x1a; 32 * 1024 * 1024 + 1];
    let oversize_b64 = BASE64_STANDARD.encode(&oversize);
    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "capture.record_start" => Ok(json!({
            "recording_id": params["recording_id"],
            "status": "recording",
        })),
        "capture.record_stop" => Ok(json!({
            "recording_id": params["recording_id"],
            "mime_type": "video/webm",
            "duration_ms": 5000,
            "data_base64": oversize_b64,
        })),
        _ => Ok(json!({ "ok": true })),
    }));
    let over_start = port
        .inspect_call(
            &principal,
            scope.clone(),
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-big".into()),
                display_id: None,
                window_id: None,
                fps: Some(15),
                max_duration_ms: Some(5000),
            },
        )
        .await
        .unwrap();
    assert!(over_start.ok);
    let over_stop = port
        .inspect_call(
            &principal,
            scope.clone(),
            DesktopInspectRequest::RecordStop {
                recording_id: "rec-big".into(),
            },
        )
        .await
        .unwrap();
    assert!(
        !over_stop.ok,
        "payload exceeding 32 MiB cap must be rejected"
    );

    // 6. Unconfigured data_dir fails closed (never falls back to ~/Movies or ~/Videos).
    let no_dir_port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::clone(&consent),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );
    let no_dir_resp = no_dir_port
        .inspect_call(
            &principal,
            scope,
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-nodir".into()),
                display_id: None,
                window_id: None,
                fps: Some(15),
                max_duration_ms: Some(3000),
            },
        )
        .await
        .unwrap();
    assert!(!no_dir_resp.ok, "missing data_dir must fail closed");
}

#[tokio::test]
async fn desktop_control_recording_enforces_mime_ebml_ownership_and_window_lock() {
    let temp = TempDirGuard::new("agistack-rec-hardening");
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let webm_b64 = BASE64_STANDARD.encode(valid_webm_bytes());
    let not_webm_b64 = BASE64_STANDARD.encode(b"not-an-ebml-header");

    let port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::clone(&consent),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    )
    .with_data_dir(data_dir);

    let principal = PrincipalContext::local_desktop();
    let scope_a = scope_for("agistack.opensky");
    let scope_b = scope_for("ext.other");

    // 1. Cross-plugin stop is rejected before bridge is even called.
    let ok_b64 = webm_b64.clone();
    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "capture.record_start" => Ok(json!({
            "recording_id": params["recording_id"],
            "status": "recording",
        })),
        "capture.record_stop" => Ok(json!({
            "recording_id": params["recording_id"],
            "mime_type": "video/webm",
            "duration_ms": 2000,
            "data_base64": ok_b64,
        })),
        _ => Ok(json!({ "ok": true })),
    }));
    let started = port
        .inspect_call(
            &principal,
            scope_a.clone(),
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-own".into()),
                display_id: None,
                window_id: None,
                fps: Some(15),
                max_duration_ms: Some(100), // clamps up to 1000ms
            },
        )
        .await
        .unwrap();
    assert!(started.ok);
    assert_eq!(started.data["max_duration_ms"], json!(1_000));

    let cross_stop = port
        .inspect_call(
            &principal,
            scope_b,
            DesktopInspectRequest::RecordStop {
                recording_id: "rec-own".into(),
            },
        )
        .await
        .unwrap();
    assert!(!cross_stop.ok, "other plugin must not stop rec-own");

    // 2. Non-video/webm MIME type is rejected.
    let bad_mime_b64 = webm_b64.clone();
    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "capture.record_stop" => Ok(json!({
            "recording_id": params["recording_id"],
            "mime_type": "audio/wav",
            "duration_ms": 2000,
            "data_base64": bad_mime_b64,
        })),
        _ => Ok(json!({ "ok": true })),
    }));
    let bad_mime = port
        .inspect_call(
            &principal,
            scope_a.clone(),
            DesktopInspectRequest::RecordStop {
                recording_id: "rec-own".into(),
            },
        )
        .await
        .unwrap();
    assert!(!bad_mime.ok, "non-video/webm MIME must be rejected");

    // 3. Non-EBML payload bytes are rejected.
    let bad_magic_b64 = not_webm_b64.clone();
    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "capture.record_start" => Ok(json!({
            "recording_id": params["recording_id"],
            "status": "recording",
        })),
        "capture.record_stop" => Ok(json!({
            "recording_id": params["recording_id"],
            "mime_type": "video/webm",
            "duration_ms": 2000,
            "data_base64": bad_magic_b64,
        })),
        _ => Ok(json!({ "ok": true })),
    }));
    let start_magic = port
        .inspect_call(
            &principal,
            scope_a.clone(),
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-magic".into()),
                display_id: None,
                window_id: None,
                fps: Some(15),
                max_duration_ms: Some(2000),
            },
        )
        .await
        .unwrap();
    assert!(start_magic.ok);
    let stop_magic = port
        .inspect_call(
            &principal,
            scope_a.clone(),
            DesktopInspectRequest::RecordStop {
                recording_id: "rec-magic".into(),
            },
        )
        .await
        .unwrap();
    assert!(!stop_magic.ok, "non-EBML payload must be rejected");

    // 4. WindowLock rejects recording a different window_id.
    driver.set_window_lock(Some("win-locked")).await.unwrap();
    let mismatch = port
        .inspect_call(
            &principal,
            scope_a,
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-lock".into()),
                display_id: None,
                window_id: Some("win-other".into()),
                fps: Some(15),
                max_duration_ms: Some(2000),
            },
        )
        .await
        .unwrap();
    assert!(
        !mismatch.ok,
        "mismatched window_id under WindowLock must fail"
    );
}

#[test]
fn managed_recording_dir_and_file_creation_are_atomic_and_concurrent_safe() {
    let temp = TempDirGuard::new("agistack-rec-concurrent");
    let data_dir = temp.path().join("fresh-data");

    let mut handles = Vec::new();
    for idx in 0..8 {
        let dir = data_dir.clone();
        handles.push(std::thread::spawn(move || {
            let bytes = valid_webm_bytes();
            let rec_id = format!("rec-conc-{idx}");
            super::recording::persist_managed_webm(&dir, "agistack.opensky", &rec_id, &bytes)
        }));
    }

    let mut saved_paths = Vec::new();
    for handle in handles {
        let (path, _filename, _saved_at) = handle
            .join()
            .expect("worker thread must not panic")
            .expect("concurrent recording persist must not fail with AlreadyExists");
        saved_paths.push(path);
    }
    assert_eq!(saved_paths.len(), 8);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let plugins_dir = data_dir.join("plugins");
        let plugin_dir = plugins_dir.join("agistack.opensky");
        let recordings_dir = plugin_dir.join("recordings");
        for dir in [&plugins_dir, &plugin_dir, &recordings_dir] {
            let mode = fs::metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode, 0o700,
                "directory {:?} must be created with 0o700",
                dir
            );
        }
        for path in &saved_paths {
            let mode = fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "artifact {:?} must have mode 0o600", path);
        }
    }

    // Existing regular file at segment path is rejected even after AlreadyExists.
    let blocked_plugin_dir = data_dir.join("plugins").join("ext.blocked");
    fs::create_dir_all(&blocked_plugin_dir).unwrap();
    fs::write(blocked_plugin_dir.join("recordings"), b"not-a-dir").unwrap();
    let err = super::recording::resolve_managed_recordings_dir(&data_dir, "ext.blocked")
        .expect_err("file at recordings segment must be rejected");
    assert!(
        err.contains("not a directory"),
        "unexpected error for non-directory segment: {err}"
    );
}
