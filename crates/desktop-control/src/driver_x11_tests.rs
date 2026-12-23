use std::sync::Arc;

use agistack_runtime::{
    DesktopInspectRequest, DesktopLeaseScope, PrincipalContext, ScopedDesktopPort,
};
use serde_json::json;

use super::*;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::FakeSurfaceBridge;
use crate::consent::ConsentTokenRegistry;
use crate::port::DesktopControlPort;

#[tokio::test]
async fn x11_clipboard_ownership_correlation_and_capabilities_are_honest() {
    let driver = X11DesktopDriver::new();
    let caps = driver.capabilities().await.unwrap();
    assert!(
        !caps.accessibility_available,
        "X11 driver must report accessibility_available = false until AT-SPI is wired"
    );

    // Recording ownership correlates iff live clipboard text still matches written text.
    driver.record_clipboard_ownership("pasted payload", Some("marker-uuid-1"));
    assert_eq!(
        driver.resolve_clipboard_ownership(Some("pasted payload")),
        Some("marker-uuid-1".into())
    );

    // Once user copies anything else, ownership returns None and is cleared permanently.
    assert_eq!(
        driver.resolve_clipboard_ownership(Some("user copied something else")),
        None
    );
    assert_eq!(
        driver.resolve_clipboard_ownership(Some("pasted payload")),
        None,
        "stale ownership must not be resurrected after mismatch"
    );
}

#[test]
fn x11_numeric_and_hex_window_ids_build_scoped_import_args() {
    let dec_args = build_x11_import_args(Some("HDMI-1"), Some("67108871"), Some("png"))
        .expect("decimal X11 window id should build -window args");
    assert_eq!(dec_args, vec!["-window", "67108871", "png:-"]);

    let hex_args = build_x11_import_args(None, Some("0x04000007"), Some("jpeg"))
        .expect("hex X11 window id should build -window args");
    assert_eq!(hex_args, vec!["-window", "0x4000007", "jpeg:-"]);
}

#[test]
fn x11_rejects_root_and_non_numeric_window_ids_to_prevent_unrestricted_capture() {
    for bad in [
        "root",
        "ROOT",
        "window:42:0",
        "0",
        "0x0",
        "-5",
        "123;rm",
        "",
        "   ",
    ] {
        let err = build_x11_import_args(None, Some(bad), Some("png")).expect_err(&format!(
            "window_id '{bad}' must not run unrestricted capture"
        ));
        assert!(
            err.contains("window") || err.contains("bridge"),
            "unexpected error for '{bad}': {err}"
        );
    }
}

#[test]
fn x11_display_id_without_window_id_fails_closed_for_bridge_fallback() {
    let err = build_x11_import_args(Some("HDMI-1"), None, Some("jpeg"))
        .expect_err("display_id must not silently fall back to root screen capture");
    assert!(err.contains("display_id"));

    let empty_err = build_x11_import_args(Some("   "), None, Some("png"))
        .expect_err("whitespace-only display_id must fail closed");
    assert!(empty_err.contains("display_id"));
}

#[test]
fn x11_unrestricted_root_capture_allowed_only_without_window_or_display_scope() {
    let args =
        build_x11_import_args(None, None, Some("png")).expect("unrestricted root capture args");
    assert_eq!(args, vec!["-window", "root", "png:-"]);
}

#[test]
fn x11_resolve_window_enforces_active_lock_and_rejects_mismatch() {
    assert_eq!(
        resolve_x11_capture_window(Some("0x4000007"), None).unwrap(),
        Some("0x4000007".into())
    );
    let err = resolve_x11_capture_window(Some("0x4000007"), Some("0x4000008"))
        .expect_err("mismatched window must fail with window_lock_violation");
    assert!(err.contains("window_lock_violation"));
    let empty_err = resolve_x11_capture_window(None, Some("   "))
        .expect_err("whitespace-only window_id must fail closed");
    assert!(empty_err.contains("window_id"));
}

#[tokio::test]
async fn x11_port_delegates_display_and_non_numeric_window_capture_and_blocks_lock_violation() {
    let driver = Arc::new(X11DesktopDriver::new());
    driver.set_window_lock(Some("window:77:0")).await.unwrap();
    let bridge = Arc::new(FakeSurfaceBridge::new());
    bridge.set_handler(Arc::new(|method, _scope, params| {
        if method == "capture.frame" {
            assert_eq!(params["window_id"], "window:77:0");
            return Ok(json!({
                "mime_type": "image/png",
                "width": 16,
                "height": 16,
                "data_base64": "iVBORw0KGgo=",
                "window_id": "window:77:0",
            }));
        }
        Ok(json!({ "ok": true }))
    }));
    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn crate::bridge_client::SurfaceBridgeTransport>,
    );
    let scope = DesktopLeaseScope {
        plugin_id: "agistack.opensky".into(),
        generation: 1,
        lease_id: "lease-x11-1".into(),
    };

    // Locked non-numeric Electron window ID delegates to scoped bridge with locked window_id.
    let resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            scope.clone(),
            DesktopInspectRequest::CaptureFrame {
                display_id: None,
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .expect("bridge fallback should succeed for locked non-numeric window");
    assert!(resp.ok);
    assert_eq!(resp.data["window_id"], "window:77:0");
    assert!(bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "capture.frame"));

    // Mismatched window_id under lock MUST fail closed without reaching the bridge.
    let calls_before = bridge.recorded_calls().len();
    let mismatch = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            scope.clone(),
            DesktopInspectRequest::CaptureFrame {
                display_id: None,
                window_id: Some("window:99:0".into()),
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .expect("inspect_call returns structured error response");
    assert!(!mismatch.ok);
    assert!(mismatch
        .error
        .as_deref()
        .unwrap_or("")
        .contains("window_lock_violation"));
    assert_eq!(bridge.recorded_calls().len(), calls_before);

    // Release lock and request a specific display_id -> delegates to scoped bridge with display_id.
    let _ = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            scope.clone(),
            DesktopInspectRequest::WindowLock {
                window_id: None,
                release: true,
            },
        )
        .await
        .unwrap();
    bridge.set_handler(Arc::new(|method, _scope, params| {
        if method == "capture.frame" {
            assert_eq!(params["display_id"], "HDMI-1");
            assert!(params["window_id"].is_null());
            return Ok(json!({
                "mime_type": "image/png",
                "width": 16,
                "height": 16,
                "data_base64": "iVBORw0KGgo=",
                "display_id": "HDMI-1",
            }));
        }
        Ok(json!({ "ok": true }))
    }));
    let disp_resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            scope,
            DesktopInspectRequest::CaptureFrame {
                display_id: Some("HDMI-1".into()),
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .expect("display-scoped capture should delegate to scoped bridge");
    assert!(disp_resp.ok);
    assert_eq!(disp_resp.data["display_id"], "HDMI-1");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_native_helper_is_killed_and_reaped_before_arbiter_releases_lock() {
    use std::path::Path;
    use std::process::{Command as StdCommand, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::Duration;
    use tokio::sync::oneshot;

    let sleep_bin = ["/bin/sleep", "/usr/bin/sleep"]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .expect("unix sleep binary required for cancellation test");

    struct PidCleanupGuard(Arc<AtomicU32>);
    impl Drop for PidCleanupGuard {
        fn drop(&mut self) {
            let pid = self.0.load(Ordering::SeqCst);
            if pid > 0 {
                let _ = StdCommand::new("/bin/kill")
                    .args(["-KILL", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        }
    }

    fn pid_is_alive(pid: u32) -> bool {
        let status = StdCommand::new("/bin/ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .expect("invoke ps");
        if !status.status.success() {
            return false;
        }
        let stat = String::from_utf8_lossy(&status.stdout).trim().to_string();
        !stat.is_empty()
    }

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let (pid_tx, pid_rx) = oneshot::channel::<u32>();
    let recorded_pid = Arc::new(AtomicU32::new(0));
    let _cleanup = PidCleanupGuard(Arc::clone(&recorded_pid));
    let alive_during_release = Arc::new(AtomicBool::new(true));

    let arb_task = Arc::clone(&arbiter);
    let pid_store = Arc::clone(&recorded_pid);
    let alive_flag = Arc::clone(&alive_during_release);
    let sleep_path = Path::new(sleep_bin).to_path_buf();

    let handle = tokio::spawn(async move {
        let pid_store_rel = Arc::clone(&pid_store);
        arb_task
            .run_with_epoch_guard(
                move |_epoch| async move {
                    let child = crate::driver::build_clean_command(&sleep_path)
                        .arg("30")
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()
                        .map_err(|e| format!("spawn sleep failed: {e}"))?;
                    let pid = child.id().expect("child pid");
                    pid_store.store(pid, Ordering::SeqCst);
                    let _ = pid_tx.send(pid);
                    let mut guard = crate::process_guard::KillAndReapChild::new(child);
                    let _ = guard
                        .child_mut()
                        .expect("child present")
                        .wait()
                        .await
                        .map_err(|e| format!("wait sleep failed: {e}"))?;
                    guard.disarm();
                    Ok(())
                },
                move || async move {
                    let pid = pid_store_rel.load(Ordering::SeqCst);
                    // Verify the child is already killed and reaped strictly before
                    // release_modifiers runs and before the arbiter releases its lock.
                    alive_flag.store(pid_is_alive(pid), Ordering::SeqCst);
                },
            )
            .await
    });

    let pid = tokio::time::timeout(Duration::from_secs(5), pid_rx)
        .await
        .expect("sleep helper should spawn")
        .expect("pid channel ok");
    assert!(pid_is_alive(pid), "helper should be running before cancel");

    arbiter.bump_epoch();

    let result = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("cancelled arbiter op should return promptly")
        .expect("task join ok");
    assert!(result.is_err(), "epoch bump must cancel in-flight helper");
    assert!(
        !alive_during_release.load(Ordering::SeqCst),
        "native input helper (pid {pid}) must be terminated before release_modifiers/unlock"
    );
    assert!(
        !pid_is_alive(pid),
        "native input helper (pid {pid}) must not remain running or zombie after cancel"
    );

    // Also verify run_clean_command_output itself aborts promptly on epoch bump.
    let arb2 = Arc::clone(&arbiter);
    let sleep_path2 = Path::new(sleep_bin).to_path_buf();
    let h2 = tokio::spawn(async move {
        arb2.run_with_epoch_guard(
            move |_epoch| async move {
                crate::process_guard::run_clean_command_output(&sleep_path2, &["30"])
                    .await
                    .map(|_| ())
            },
            || async {},
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    arbiter.bump_epoch();
    let res2 = tokio::time::timeout(Duration::from_secs(5), h2)
        .await
        .expect("cancelled run_clean_command_output must return promptly")
        .expect("task join ok");
    assert!(res2.is_err());
}
