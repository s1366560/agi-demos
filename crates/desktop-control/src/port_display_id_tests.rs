//! Regression tests for reconciling native display IDs (e.g. X11 `HDMI-1`)
//! with Electron `capture.displays` / `capture.frame` / `capture.record_start` IDs.

use std::sync::Arc;

use agistack_runtime::{
    DesktopInspectRequest, DesktopLeaseScope, DesktopMouseButton, PrincipalContext,
    ScopedDesktopPort,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use super::DesktopControlPort;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::{
    CapturedFrame, DesktopControlNode, DesktopNativeDriver, DisplayInfo, DriverCapabilities,
    DriverDiagnostics, ForegroundWindowIdentity, HardwareActivityCounters, WindowInfo,
    WindowLockState,
};
use crate::driver_fake::FakeDesktopDriver;

fn test_scope() -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: "agistack.opensky".into(),
        generation: 1,
        lease_id: "agistack.opensky:1:0".into(),
    }
}

/// Wrapper driver emulating Linux/X11 native display enumeration (`xrandr` output names)
/// where display-scoped `capture_frame` delegates to the Electron bridge.
struct NativeDisplayNamesDriver {
    inner: FakeDesktopDriver,
    displays: Vec<DisplayInfo>,
}

impl NativeDisplayNamesDriver {
    fn new(displays: Vec<DisplayInfo>) -> Self {
        Self {
            inner: FakeDesktopDriver::new(),
            displays,
        }
    }
}

#[async_trait]
impl DesktopNativeDriver for NativeDisplayNamesDriver {
    fn platform(&self) -> &'static str {
        "linux"
    }
    fn driver_kind(&self) -> &'static str {
        "x11"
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
        Ok(self.displays.clone())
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
        control_id: &str,
        action: &str,
        window_id: Option<&str>,
        value: Option<Value>,
    ) -> Result<Value, String> {
        self.inner
            .direct_invoke(control_id, action, window_id, value)
            .await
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
        _max_width: Option<u32>,
        _format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        if window_id.is_some() || display_id.is_some() {
            return Err("delegate to scoped bridge".into());
        }
        self.inner.capture_frame(None, None, None, None).await
    }
    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String> {
        self.inner.launch_app(app_id, args).await
    }
    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        self.inner.diagnostics().await
    }
}

#[tokio::test]
async fn x11_native_display_ids_translate_to_electron_bridge_ids_for_capture_and_recording() {
    let data_dir = std::env::temp_dir().join(format!(
        "agistack-display-translate-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&data_dir).unwrap();

    let driver = Arc::new(NativeDisplayNamesDriver::new(vec![
        DisplayInfo {
            id: "HDMI-1".into(),
            name: "HDMI-1".into(),
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            scale_factor: 1.0,
            primary: true,
        },
        DisplayInfo {
            id: "DP-1".into(),
            name: "DP-1".into(),
            x: 3840,
            y: 0,
            width: 2560,
            height: 1440,
            scale_factor: 1.0,
            primary: false,
        },
        DisplayInfo {
            id: "VGA-UNMATCHED".into(),
            name: "VGA-UNMATCHED".into(),
            x: 9999,
            y: 9999,
            width: 800,
            height: 600,
            scale_factor: 1.0,
            primary: false,
        },
    ]));

    let bridge = Arc::new(FakeSurfaceBridge::new());
    bridge.set_handler(Arc::new(|method, _scope, params| match method {
        "capture.displays" => Ok(json!({
            "displays": [
                {
                    "id": "2147483649",
                    "name": "Primary Display",
                    "x": 0,
                    "y": 0,
                    "width": 1920,
                    "height": 1080,
                    "scale_factor": 2.0,
                    "primary": true
                },
                {
                    "id": "2147483650",
                    "name": "Display 2",
                    "x": 1920,
                    "y": 0,
                    "width": 2560,
                    "height": 1440,
                    "scale_factor": 1.0,
                    "primary": false
                },
                {
                    "id": "2147483651",
                    "name": "Display 3",
                    "x": 4480,
                    "y": 0,
                    "width": 1280,
                    "height": 720,
                    "scale_factor": 1.0,
                    "primary": false
                }
            ]
        })),
        "capture.frame" => {
            if let Some(wid) = params["window_id"].as_str() {
                return Ok(json!({
                    "mime_type": "image/png",
                    "width": 32,
                    "height": 32,
                    "data_base64": "iVBORw0KGgo=",
                    "window_id": wid,
                }));
            }
            let did = params["display_id"].as_str().unwrap_or("");
            if did == "2147483649" || did == "2147483650" || did == "2147483651" {
                Ok(json!({
                    "mime_type": "image/png",
                    "width": 16,
                    "height": 16,
                    "data_base64": "iVBORw0KGgo=",
                    "display_id": did,
                }))
            } else {
                Err("Requested capture source not found".into())
            }
        }
        "capture.record_start" => {
            let did = params["display_id"].as_str().unwrap_or("");
            if did == "2147483649" || did == "2147483650" {
                Ok(json!({
                    "recording_id": params["recording_id"],
                    "status": "recording",
                    "mime_type": "video/webm",
                    "max_duration_ms": params["max_duration_ms"],
                    "display_id": did,
                }))
            } else {
                Err("Requested capture source not found".into())
            }
        }
        _ => Ok(json!({ "ok": true })),
    }));

    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    )
    .with_data_dir(data_dir.clone());

    // 1. HiDPI primary native X11 display ("HDMI-1" 3840x2160) translates to Electron "2147483649" (1920x1080 @ 2.0).
    let cap_primary = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: Some("HDMI-1".into()),
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .unwrap();
    assert!(
        cap_primary.ok,
        "HDMI-1 capture should translate to Electron display ID: {:?}",
        cap_primary.error
    );
    assert_eq!(cap_primary.data["display_id"], "2147483649");

    // 2. Mixed-DPI secondary native display ("DP-1" at x=3840, 2560x1440) translates to Electron "2147483650" (x=1920, 2560x1440).
    let cap_secondary = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: Some("DP-1".into()),
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .unwrap();
    assert!(
        cap_secondary.ok,
        "DP-1 capture should translate to Electron display ID: {:?}",
        cap_secondary.error
    );
    assert_eq!(cap_secondary.data["display_id"], "2147483650");

    // 3. RecordStart translates native "HDMI-1" to Electron "2147483649".
    let rec_start = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::RecordStart {
                recording_id: Some("rec-display-1".into()),
                display_id: Some("HDMI-1".into()),
                window_id: None,
                fps: Some(15),
                max_duration_ms: Some(2000),
            },
        )
        .await
        .unwrap();
    assert!(
        rec_start.ok,
        "RecordStart should translate HDMI-1 to Electron display ID: {:?}",
        rec_start.error
    );
    let rec_call = bridge
        .recorded_calls()
        .into_iter()
        .find(|c| c.method == "capture.record_start")
        .expect("capture.record_start sent");
    assert_eq!(rec_call.params["display_id"], "2147483649");

    // 4. Unmatched native display fails closed without calling capture.frame.
    let frame_calls_before = bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "capture.frame")
        .count();
    let unmatched = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: Some("VGA-UNMATCHED".into()),
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .unwrap();
    assert!(!unmatched.ok, "unmatched native display must fail closed");
    assert_eq!(
        bridge
            .recorded_calls()
            .iter()
            .filter(|c| c.method == "capture.frame")
            .count(),
        frame_calls_before,
        "failed display translation must not call capture.frame with an unscoped fallback"
    );

    // 5. Window-locked capture ignores display_id translation and captures locked window.
    driver.set_window_lock(Some("window:77:0")).await.unwrap();
    let locked_cap = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: Some("VGA-UNMATCHED".into()),
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .unwrap();
    assert!(
        locked_cap.ok,
        "window-locked capture should not fail on display_id: {:?}",
        locked_cap.error
    );
    assert_eq!(locked_cap.data["window_id"], "window:77:0");

    let _ = std::fs::remove_dir_all(&data_dir);
}

#[test]
fn match_native_display_handles_exact_id_name_geometry_and_ambiguous_fail_closed() {
    use crate::port::events::match_native_display_to_bridge;

    let native = vec![
        DisplayInfo {
            id: "HDMI-1".into(),
            name: "HDMI-1".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        },
        DisplayInfo {
            id: "DP-1".into(),
            name: "DP-1".into(),
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
    ];
    let bridge = vec![
        DisplayInfo {
            id: "1001".into(),
            name: "Primary Display".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        },
        DisplayInfo {
            id: "1002".into(),
            name: "Display 2".into(),
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
    ];

    assert_eq!(
        match_native_display_to_bridge("1001", &native, &bridge).unwrap(),
        "1001"
    );
    assert_eq!(
        match_native_display_to_bridge("screen:0:0", &native, &bridge).unwrap(),
        "screen:0:0"
    );
    assert_eq!(
        match_native_display_to_bridge("HDMI-1", &native, &bridge).unwrap(),
        "1001"
    );
    assert_eq!(
        match_native_display_to_bridge("DP-1", &native, &bridge).unwrap(),
        "1002"
    );
    assert!(
        match_native_display_to_bridge("UNKNOWN-9", &native, &bridge)
            .unwrap_err()
            .contains("display_id_not_found")
    );

    // Two identical secondary displays with shifted origins and different native layout -> ambiguous -> fail closed.
    let ambig_native = vec![
        DisplayInfo {
            id: "DP-A".into(),
            name: "DP-A".into(),
            x: 100,
            y: 200,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
        DisplayInfo {
            id: "DP-B".into(),
            name: "DP-B".into(),
            x: 2020,
            y: 200,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
    ];
    let ambig_bridge = vec![
        DisplayInfo {
            id: "2001".into(),
            name: "Display 1".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
        DisplayInfo {
            id: "2002".into(),
            name: "Display 2".into(),
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
    ];
    assert!(
        match_native_display_to_bridge("DP-A", &ambig_native, &ambig_bridge)
            .unwrap_err()
            .contains("display_id_mismatch")
    );
}
