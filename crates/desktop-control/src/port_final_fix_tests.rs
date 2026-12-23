//! Regression tests for Final Fix Wave desktop-control fixes:
//! - C2: Generic Host EventBus forwarding for surface bridge notifications
//! - C3: Electron capture.displays -> canonical DisplayInfo normalization
//! - I1: Centralized DirectInvoke `action == "open"` + `app:` -> `driver.launch_app`
//! - I4: Configurable cursor-borrow takeover threshold sensitivity
//! - I5 #5: Canonicalization blocking symlink-to-shell bypasses in `spawn_allowlisted_app`

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::{
    DesktopInputRequest, DesktopInspectRequest, DesktopLeaseScope, DesktopMouseButton, EffectStack,
    HostKernel, PrincipalContext, ScopedDesktopPort,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::DesktopControlPort;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::{
    spawn_allowlisted_app, AppLaunchAllowlist, CapturedFrame, DesktopControlNode,
    DesktopNativeDriver, DisplayInfo, DriverCapabilities, DriverDiagnostics,
    ForegroundWindowIdentity, HardwareActivityCounters, ValidatedAppLaunch, WindowInfo,
    WindowLockState,
};
use crate::driver_fake::{FakeDesktopAction, FakeDesktopDriver};
use crate::port::events::{
    TOPIC_DESKTOP_EPOCH_BUMPED, TOPIC_DESKTOP_SURFACE_HOTKEY, TOPIC_DESKTOP_SURFACE_TRAY_ASK,
};

fn test_scope() -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: "agistack.opensky".into(),
        generation: 1,
        lease_id: "agistack.opensky:1:0".into(),
    }
}

/// Wrapper driver whose `direct_invoke` always returns unsupported and whose
/// `list_displays` returns empty, forcing fallback paths to exercise cleanly.
struct BridgeDisplayAndUnsupportedDirectInvokeDriver {
    inner: FakeDesktopDriver,
    launched: StdMutex<Vec<(String, Vec<String>)>>,
}

impl BridgeDisplayAndUnsupportedDirectInvokeDriver {
    fn new() -> Self {
        Self {
            inner: FakeDesktopDriver::new(),
            launched: StdMutex::new(Vec::new()),
        }
    }

    fn launched_apps(&self) -> Vec<(String, Vec<String>)> {
        self.launched.lock().unwrap().clone()
    }
}

#[async_trait]
impl DesktopNativeDriver for BridgeDisplayAndUnsupportedDirectInvokeDriver {
    fn platform(&self) -> &'static str {
        "stub"
    }
    fn driver_kind(&self) -> &'static str {
        "stub"
    }
    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        self.inner.mouse_move(x, y).await
    }
    async fn mouse_click(
        &self,
        x: f64,
        y: f64,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        self.inner
            .mouse_click(x, y, button, clicks, modifiers)
            .await
    }
    async fn mouse_drag(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        button: DesktopMouseButton,
        duration_ms: Option<u64>,
    ) -> Result<(), String> {
        self.inner
            .mouse_drag(from_x, from_y, to_x, to_y, button, duration_ms)
            .await
    }
    async fn mouse_scroll(&self, x: f64, y: f64, dx: f64, dy: f64) -> Result<(), String> {
        self.inner.mouse_scroll(x, y, dx, dy).await
    }
    async fn type_text(&self, text: &str) -> Result<(), String> {
        self.inner.type_text(text).await
    }
    async fn key_press(&self, key: &str, modifiers: &[String]) -> Result<(), String> {
        self.inner.key_press(key, modifiers).await
    }
    async fn key_combo(&self, keys: &[String]) -> Result<(), String> {
        self.inner.key_combo(keys).await
    }
    async fn release_all_modifiers(&self) -> Result<(), String> {
        self.inner.release_all_modifiers().await
    }
    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        self.inner.hardware_activity_counters().await
    }
    async fn clipboard_read_snapshot(&self) -> Result<crate::clipboard::ClipboardSnapshot, String> {
        self.inner.clipboard_read_snapshot().await
    }
    async fn clipboard_write_with_marker(
        &self,
        text: &str,
        marker: Option<&str>,
    ) -> Result<(), String> {
        self.inner.clipboard_write_with_marker(text, marker).await
    }
    async fn clipboard_clear(&self) -> Result<(), String> {
        self.inner.clipboard_clear().await
    }
    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        self.inner.capabilities().await
    }
    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        Ok(Vec::new())
    }
    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        self.inner.list_windows(include_minimized).await
    }
    async fn active_controls(
        &self,
        window_id: Option<&str>,
        max_depth: Option<u32>,
    ) -> Result<Vec<DesktopControlNode>, String> {
        self.inner.active_controls(window_id, max_depth).await
    }
    async fn background_controls(
        &self,
        window_id: &str,
        max_depth: Option<u32>,
    ) -> Result<Vec<DesktopControlNode>, String> {
        self.inner.background_controls(window_id, max_depth).await
    }
    async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String> {
        self.inner.foreground_identity().await
    }
    async fn direct_invoke(
        &self,
        _control_id: &str,
        _action: &str,
        _window_id: Option<&str>,
        _value: Option<Value>,
    ) -> Result<Value, String> {
        Err("direct_invoke is unsupported on this driver".into())
    }
    async fn set_window_lock(&self, window_id: Option<&str>) -> Result<WindowLockState, String> {
        self.inner.set_window_lock(window_id).await
    }
    async fn window_lock_state(&self) -> Result<WindowLockState, String> {
        self.inner.window_lock_state().await
    }
    async fn capture_frame(
        &self,
        display_id: Option<&str>,
        window_id: Option<&str>,
        max_width: Option<u32>,
        format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        self.inner
            .capture_frame(display_id, window_id, max_width, format)
            .await
    }
    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String> {
        self.launched
            .lock()
            .unwrap()
            .push((app_id.to_string(), args.to_vec()));
        Ok(json!({ "launched": true, "app_id": app_id }))
    }
    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        self.inner.diagnostics().await
    }
}

#[tokio::test]
async fn c3_electron_capture_displays_normalizes_to_canonical_display_info() {
    let driver = Arc::new(BridgeDisplayAndUnsupportedDirectInvokeDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    // Emit both the new top-level Electron shape AND a legacy nested bounds-only entry.
    bridge.set_handler(Arc::new(|method, _scope, _params| {
        assert_eq!(method, "capture.displays");
        Ok(json!({
            "displays": [
                {
                    "id": "69733248",
                    "name": "Built-in Retina Display",
                    "x": 0,
                    "y": 0,
                    "width": 1728,
                    "height": 1117,
                    "bounds": { "x": 0, "y": 0, "width": 1728, "height": 1117 },
                    "work_area": { "x": 0, "y": 38, "width": 1728, "height": 1079 },
                    "scale_factor": 2.0,
                    "rotation": 0,
                    "primary": true
                },
                {
                    "id": "69733249",
                    "bounds": { "x": 1728, "y": 0, "width": 2560, "height": 1440 },
                    "work_area": { "x": 1728, "y": 0, "width": 2560, "height": 1400 },
                    "scale_factor": 1.0,
                    "rotation": 0,
                    "primary": false
                }
            ]
        }))
    }));
    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        driver,
        bridge,
    );

    let resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::Displays,
        )
        .await
        .unwrap();
    assert!(resp.ok, "displays normalization failed: {:?}", resp.error);
    let parsed: Vec<DisplayInfo> =
        serde_json::from_value(resp.data.get("displays").cloned().unwrap()).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].id, "69733248");
    assert_eq!(parsed[0].name, "Built-in Retina Display");
    assert_eq!(parsed[0].width, 1728);
    assert_eq!(parsed[0].height, 1117);
    assert_eq!(parsed[0].scale_factor, 2.0);
    assert!(parsed[0].primary);

    assert_eq!(parsed[1].id, "69733249");
    assert_eq!(parsed[1].name, "Display 2");
    assert_eq!(parsed[1].x, 1728);
    assert_eq!(parsed[1].y, 0);
    assert_eq!(parsed[1].width, 2560);
    assert_eq!(parsed[1].height, 1440);
    assert!(!parsed[1].primary);
}

#[tokio::test]
async fn i1_direct_invoke_open_app_routes_centrally_to_launch_app() {
    let driver = Arc::new(BridgeDisplayAndUnsupportedDirectInvokeDriver::new());
    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    );

    let resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::DirectInvoke {
                control_id: "app:calculator".into(),
                action: "open".into(),
                window_id: None,
                value: None,
            },
        )
        .await
        .unwrap();
    assert!(
        resp.ok,
        "expected centralized open app launch: {:?}",
        resp.error
    );
    assert_eq!(resp.data["launched"], true);
    assert_eq!(resp.data["app_id"], "calculator");
    assert_eq!(
        driver.launched_apps(),
        vec![("calculator".to_string(), Vec::new())]
    );

    // Non-app DirectInvoke still falls through to driver.direct_invoke (which fails here).
    let non_app = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::DirectInvoke {
                control_id: "btn-1".into(),
                action: "press".into(),
                window_id: None,
                value: None,
            },
        )
        .await
        .unwrap();
    assert!(!non_app.ok);
    assert!(non_app
        .error
        .as_deref()
        .unwrap_or("")
        .contains("unsupported"));
}

#[tokio::test]
async fn i4_takeover_threshold_px_honors_sensitivity_levels() {
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_cursor(100.0, 100.0);
    // Simulate 30px human cursor movement during click (between High=24px and Normal=60px).
    driver.set_on_input_hook(Some(Arc::new(|action, drv| {
        if matches!(action, FakeDesktopAction::MouseClick { .. }) {
            drv.simulate_human_cursor_delta(30.0, 0.0);
        }
    })));

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    );

    // Under Normal (60px) threshold: 30px movement is NOT a takeover.
    let normal_resp = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::Click {
                x: 400.0,
                y: 300.0,
                button: DesktopMouseButton::Left,
                clicks: 1,
                modifiers: vec![],
                takeover_threshold_px: Some(60.0),
            },
        )
        .await
        .unwrap();
    assert!(normal_resp.ok, "30px should not trigger 60px threshold");

    // Under High (24px) threshold: 30px movement MUST trigger human_takeover and bump epoch.
    let epoch_before = arbiter.current_epoch();
    let high_resp = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::Click {
                x: 400.0,
                y: 300.0,
                button: DesktopMouseButton::Left,
                clicks: 1,
                modifiers: vec![],
                takeover_threshold_px: Some(24.0),
            },
        )
        .await
        .unwrap();
    assert!(!high_resp.ok);
    assert_eq!(high_resp.error.as_deref(), Some("human_takeover"));
    assert!(arbiter.current_epoch() > epoch_before);
}

#[cfg(unix)]
#[test]
fn i5_spawn_allowlisted_app_rejects_symlink_pointing_to_shell() {
    use std::os::unix::fs::symlink;

    let tmp = std::env::temp_dir().join(format!(
        "agistack-symlink-shell-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let fake_app = tmp.join("innocent-calculator");
    symlink("/bin/sh", &fake_app).unwrap();

    let allowlist = AppLaunchAllowlist::default().with_entry("calculator", &fake_app);
    let validated = allowlist.validate("calculator", &[]).unwrap();
    let err = spawn_allowlisted_app(&validated)
        .expect_err("symlink pointing to /bin/sh MUST be rejected after canonicalization");
    assert!(
        err.contains("shell binaries are strictly forbidden"),
        "unexpected error: {err}"
    );

    // Also verify a real non-shell binary spawns and is reaped without error.
    let benign = if std::path::Path::new("/usr/bin/true").is_file() {
        Some("/usr/bin/true")
    } else if std::path::Path::new("/bin/true").is_file() {
        Some("/bin/true")
    } else {
        None
    };
    if let Some(true_bin) = benign {
        let ok_validated = ValidatedAppLaunch {
            app_id: "true".into(),
            executable: true_bin.into(),
            args: Vec::new(),
        };
        let pid = spawn_allowlisted_app(&ok_validated).expect("spawn /bin/true");
        assert!(pid > 0);
    }

    let _ = std::fs::remove_dir_all(&tmp);
}

#[tokio::test]
async fn c2_host_event_bridge_forwards_surface_notifications_to_event_bus() {
    let kernel = HostKernel::new("desktop");
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let port = Arc::new(DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(FakeDesktopDriver::new()) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));
    port.attach_host_event_bridge(kernel.clone());

    let seen = Arc::new(StdMutex::new(Vec::<(String, Value)>::new()));
    let effects = EffectStack::new();
    for topic in [
        TOPIC_DESKTOP_SURFACE_HOTKEY,
        TOPIC_DESKTOP_SURFACE_TRAY_ASK,
        TOPIC_DESKTOP_EPOCH_BUMPED,
    ] {
        let seen_clone = Arc::clone(&seen);
        kernel.events().subscribe(
            "test.listener",
            topic,
            "*",
            Arc::new(move |env| {
                let seen_clone = Arc::clone(&seen_clone);
                Box::pin(async move {
                    seen_clone.lock().unwrap().push((env.topic, env.payload));
                })
            }),
            &effects,
        );
    }

    bridge.emit_notification(
        "surface.hotkey_triggered",
        json!({
            "plugin_id": "agistack.opensky",
            "generation": 2,
            "id": "opensky.toggle_bar",
            "accelerator": "CommandOrControl+Shift+Space"
        }),
    );
    bridge.emit_notification(
        "surface.tray_ask",
        json!({
            "plugin_id": "agistack.opensky",
            "generation": 2,
            "timestamp_ms": 12345
        }),
    );
    bridge.emit_notification(
        "epoch.bump",
        json!({
            "reason": "escape_hotkey",
            "epoch": 9
        }),
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while seen.lock().unwrap().len() < 3 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected all 3 forwarded desktop notifications, got {:?}",
            *seen.lock().unwrap()
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let events = seen.lock().unwrap().clone();
    assert!(events.iter().any(|(t, p)| {
        t == TOPIC_DESKTOP_SURFACE_HOTKEY
            && p["plugin_id"] == "agistack.opensky"
            && p["generation"] == 2
            && p["id"] == "opensky.toggle_bar"
    }));
    assert!(events.iter().any(|(t, p)| {
        t == TOPIC_DESKTOP_SURFACE_TRAY_ASK
            && p["plugin_id"] == "agistack.opensky"
            && p["generation"] == 2
    }));
    assert!(events.iter().any(|(t, p)| {
        t == TOPIC_DESKTOP_EPOCH_BUMPED
            && p["reason"] == "escape_hotkey"
            && p["epoch"].as_u64().is_some()
    }));
    effects.dispose().await;
}
