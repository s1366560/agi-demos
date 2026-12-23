#![cfg(feature = "in-host")]

mod support;

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use agistack_desktop_control::{
    CapturedFrame, ControlBounds, DesktopControlNode, DisplayInfo, FakeDesktopAction, WindowInfo,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::json;

use support::{call_route, invoke_desktop_tool, make_action, setup_opensky};

fn make_window_frame(target_rgba: [u8; 4], bg_rgba: [u8; 4]) -> CapturedFrame {
    let mut img = RgbaImage::new(400, 300);
    for (x, y, px) in img.enumerate_pixels_mut() {
        if x < 90 && y < 90 {
            *px = Rgba(target_rgba);
        } else {
            *px = Rgba(bg_rgba);
        }
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    CapturedFrame {
        mime_type: "image/png".into(),
        width: 400,
        height: 300,
        data_base64: BASE64_STANDARD.encode(buf.into_inner()),
        display_id: Some("display-1".into()),
        window_id: Some("win-offset".into()),
    }
}

#[tokio::test]
async fn window_locked_capture_crops_preview_and_detects_drift_at_window_local_coordinates() {
    let h = setup_opensky(Some(json!({ "review_mode": "every" })), &[]).await;
    h.driver.set_displays(vec![DisplayInfo {
        id: "display-1".into(),
        name: "Primary".into(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        primary: true,
    }]);
    h.driver.set_windows(vec![WindowInfo {
        id: "win-offset".into(),
        title: "Offset Checkout".into(),
        app_id: "checkout.app".into(),
        pid: 9001,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 400.0,
            height: 300.0,
        },
        minimized: false,
        display_id: Some("display-1".into()),
    }]);
    h.driver
        .set_foreground_identity("win-offset", "checkout.app", "Offset Checkout", 9001);
    // Button sits at screen (1000..1080, 600..660) -> center (1040, 630).
    // Window-local center is (40, 30) inside the red (0..90, 0..90) region.
    // Display-normalized center is (541.7, 583.3) which on a 400x300 frame would wrongly hit (217, 175) = blue!
    h.driver.set_controls(vec![DesktopControlNode {
        id: "btn-confirm".into(),
        role: "button".into(),
        name: "Confirm Transfer".into(),
        value: None,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 80.0,
            height: 60.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }]);
    h.driver
        .set_capture_frame(make_window_frame([220, 20, 20, 255], [20, 40, 200, 255]));

    // Lock Opensky to `win-offset`.
    let lock_resp = call_route(
        &h.kernel,
        "POST",
        "/window-lock",
        Some(json!({ "lock": true, "window_id": "win-offset" })),
    )
    .await;
    assert_eq!(lock_resp.status, 200);

    let preview_center_rgb = Arc::new(Mutex::new(None::<[u8; 3]>));
    let rgb_slot = Arc::clone(&preview_center_rgb);
    let drv_for_bridge = Arc::clone(&h.driver);
    h.bridge.set_handler(Arc::new(move |method, _, params| {
        if method == "consent.request" {
            let b64 = params["preview_image_base64"]
                .as_str()
                .expect("preview image must be present");
            let raw = BASE64_STANDARD.decode(b64).expect("decode preview base64");
            let img = image::load_from_memory(&raw)
                .expect("decode preview png")
                .to_rgba8();
            let px = img.get_pixel(img.width() / 2, img.height() / 2);
            *rgb_slot.lock().unwrap() = Some([px[0], px[1], px[2]]);

            // Mutate ONLY the actual window-local click target (0..90, 0..90) from red -> green;
            // leave display-normalized (217, 175) untouched blue!
            drv_for_bridge
                .set_capture_frame(make_window_frame([20, 220, 20, 255], [20, 40, 200, 255]));
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));

    // Click at display-normalized coords corresponding to screen (1040, 630).
    let mut click = make_action("click", "pay");
    click.x = Some(1040.0 / 1920.0 * 1000.0);
    click.y = Some(630.0 / 1080.0 * 1000.0);

    let err = invoke_desktop_tool(&h.kernel, vec![click])
        .await
        .expect_err(
            "pixel change at actual window-local target must trigger post_approval_pixel_drift",
        );
    assert!(
        err.to_string().contains("post_approval_pixel_drift"),
        "expected post_approval_pixel_drift, got: {err}"
    );

    let rgb = preview_center_rgb
        .lock()
        .unwrap()
        .expect("consent preview was inspected");
    assert!(
        rgb[0] > 180 && rgb[2] < 60,
        "approval preview must crop window-local red target, got RGB {rgb:?}"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "must not dispatch click after window-local pixel drift"
    );
}

#[tokio::test]
async fn window_locked_capture_aborts_if_locked_window_moves_after_approval() {
    let h = setup_opensky(Some(json!({ "review_mode": "every" })), &[]).await;
    h.driver.set_displays(vec![DisplayInfo {
        id: "display-1".into(),
        name: "Primary".into(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        primary: true,
    }]);
    h.driver.set_windows(vec![WindowInfo {
        id: "win-offset".into(),
        title: "Offset Checkout".into(),
        app_id: "checkout.app".into(),
        pid: 9001,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 400.0,
            height: 300.0,
        },
        minimized: false,
        display_id: Some("display-1".into()),
    }]);
    h.driver
        .set_foreground_identity("win-offset", "checkout.app", "Offset Checkout", 9001);
    h.driver.set_controls(vec![DesktopControlNode {
        id: "btn-confirm".into(),
        role: "button".into(),
        name: "Confirm Transfer".into(),
        value: None,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 80.0,
            height: 60.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }]);
    h.driver
        .set_capture_frame(make_window_frame([220, 20, 20, 255], [20, 40, 200, 255]));

    let lock_resp = call_route(
        &h.kernel,
        "POST",
        "/window-lock",
        Some(json!({ "lock": true, "window_id": "win-offset" })),
    )
    .await;
    assert_eq!(lock_resp.status, 200);

    let drv_for_bridge = Arc::clone(&h.driver);
    h.bridge.set_handler(Arc::new(move |method, _, _| {
        if method == "consent.request" {
            // Keep the window capture pixels identical, but move the locked window on screen.
            drv_for_bridge.set_windows(vec![WindowInfo {
                id: "win-offset".into(),
                title: "Offset Checkout".into(),
                app_id: "checkout.app".into(),
                pid: 9001,
                bounds: ControlBounds {
                    x: 800.0,
                    y: 400.0,
                    width: 400.0,
                    height: 300.0,
                },
                minimized: false,
                display_id: Some("display-1".into()),
            }]);
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));

    let mut click = make_action("click", "pay");
    click.x = Some(1040.0 / 1920.0 * 1000.0);
    click.y = Some(630.0 / 1080.0 * 1000.0);

    let err = invoke_desktop_tool(&h.kernel, vec![click])
        .await
        .expect_err("locked window movement after approval must trigger post_approval_pixel_drift");
    assert!(
        err.to_string().contains("post_approval_pixel_drift"),
        "expected post_approval_pixel_drift, got: {err}"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "must not dispatch click after locked window moved"
    );
}

#[tokio::test]
async fn opensky_guard_rejects_unsupported_key_down_and_key_up_before_dispatching_any_step() {
    let h = setup_opensky(None, &[]).await;
    let mut kd = make_action("key_down", "none");
    kd.text = Some("shift".into());
    let mut click = make_action("click", "none");
    click.x = Some(500.0);
    click.y = Some(500.0);
    let mut ku = make_action("key_up", "none");
    ku.text = Some("shift".into());

    let err = invoke_desktop_tool(&h.kernel, vec![kd, click, ku])
        .await
        .expect_err("key_down/key_up must be rejected fail-closed until held-key semantics exist");
    assert!(
        err.to_string().contains("key_down") || err.to_string().contains("held-key"),
        "expected unsupported held-key error, got: {err}"
    );
    assert!(
        h.driver.recorded_actions().is_empty(),
        "rejected key_down/key_up batch must not execute any desktop input actions: {:?}",
        h.driver.recorded_actions()
    );
}

#[tokio::test]
async fn command_turn_preserves_requested_display_and_rejects_cross_display_tool_calls() {
    use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_AGENT_CMD_SEND};
    use agistack_runtime::{
        PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedHostApi, ZeroPrivilegePlugin,
    };
    use async_trait::async_trait;

    struct DelegatingDisplayAgent {
        cross_display_error: Arc<Mutex<Option<String>>>,
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for DelegatingDisplayAgent {
        fn manifest(&self) -> PluginManifestV2 {
            let mut m = PluginManifestV2::new(
                "agistack.agent-runtime",
                "Delegating Display Agent",
                "0.2.0",
                PluginRuntimeKind::NativeModule,
            );
            m.provides = vec!["capability:agent-runtime".into()];
            m.permissions.required = vec![
                format!("event:handle:{TOPIC_AGENT_CMD_SEND}"),
                format!("event:request:{}", tool_invoke_topic("desktop")),
            ];
            m
        }

        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            let api = host.clone();
            let err_slot = Arc::clone(&self.cross_display_error);
            host.events_handle(
                TOPIC_AGENT_CMD_SEND,
                Arc::new(move |env| {
                    let api = api.clone();
                    let err_slot = Arc::clone(&err_slot);
                    Box::pin(async move {
                        let session_id = env.payload["session_id"]
                            .as_str()
                            .unwrap_or("default")
                            .to_string();
                        let principal = env.to_principal();

                        // 1. Model omits display_id -> MUST inherit /command's requested display-2.
                        api.events_request(
                            &principal,
                            &tool_invoke_topic("desktop"),
                            json!({
                                "session_id": session_id,
                                "arguments": {
                                    "actions": [{
                                        "action": "click",
                                        "effect": "none",
                                        "x": 500.0,
                                        "y": 500.0
                                    }]
                                }
                            }),
                        )
                        .await?;

                        // 2. Model attempts cross-display escape to display-1 -> MUST be rejected.
                        let cross = api
                            .events_request(
                                &principal,
                                &tool_invoke_topic("desktop"),
                                json!({
                                    "session_id": session_id,
                                    "arguments": {
                                        "display_id": "display-1",
                                        "actions": [{
                                            "action": "click",
                                            "effect": "none",
                                            "x": 500.0,
                                            "y": 500.0
                                        }]
                                    }
                                }),
                            )
                            .await;
                        *err_slot.lock().unwrap() = cross.err().map(|e| e.to_string());

                        Ok(json!({
                            "session_id": session_id,
                            "reason": "completed",
                            "final_text": "done"
                        }))
                    })
                }),
            )?;
            Ok(())
        }
    }

    let h = setup_opensky(
        Some(json!({ "review_mode": "every" })),
        &["event:request:agent.command.send_message"],
    )
    .await;
    h.bridge.set_handler(Arc::new(|method, _scope, _params| {
        if method == "consent.request" {
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));
    h.driver.set_displays(vec![
        DisplayInfo {
            id: "display-1".into(),
            name: "Primary".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        },
        DisplayInfo {
            id: "display-2".into(),
            name: "Secondary".into(),
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: false,
        },
    ]);
    // Global selection stays on display-1.
    let sel = call_route(
        &h.kernel,
        "POST",
        "/displays",
        Some(json!({ "display_id": "display-1" })),
    )
    .await;
    assert_eq!(sel.status, 200);

    let cross_display_error = Arc::new(Mutex::new(None));
    h.kernel
        .mount_plugin(
            Arc::new(DelegatingDisplayAgent {
                cross_display_error: Arc::clone(&cross_display_error),
            }),
            None,
            None,
        )
        .await
        .expect("mount delegating display agent");

    // Issue /command scoped specifically to display-2.
    let resp = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!({
            "text": "click center on secondary display",
            "display_id": "display-2"
        })),
    )
    .await;
    assert_eq!(
        resp.status,
        200,
        "command failed: {}",
        String::from_utf8_lossy(resp.body.as_bytes().unwrap_or_default())
    );

    let clicks: Vec<(f64, f64)> = h
        .driver
        .recorded_actions()
        .into_iter()
        .filter_map(|a| match a {
            FakeDesktopAction::MouseClick { x, y, .. } => Some((x, y)),
            _ => None,
        })
        .collect();
    assert_eq!(
        clicks.len(),
        1,
        "only the display-2 click should execute; cross-display click must be blocked: {clicks:?}"
    );
    assert!(
        (clicks[0].0 - 2880.0).abs() < 1.0 && (clicks[0].1 - 540.0).abs() < 1.0,
        "delegated click must land on display-2 (2880, 540), got {:?}",
        clicks[0]
    );
    let cross_err = cross_display_error
        .lock()
        .unwrap()
        .clone()
        .expect("cross-display tool call during display-2 turn must be rejected");
    assert!(
        cross_err.contains("DISPLAY_SCOPE_VIOLATION"),
        "expected DISPLAY_SCOPE_VIOLATION, got: {cross_err}"
    );

    // After /command completes, turn scope guard must release so direct tool calls use global display-1.
    let mut after_click = make_action("click", "none");
    after_click.x = Some(500.0);
    after_click.y = Some(500.0);
    invoke_desktop_tool(&h.kernel, vec![after_click])
        .await
        .expect("post-turn direct click should use global display-1");
    let all_clicks: Vec<(f64, f64)> = h
        .driver
        .recorded_actions()
        .into_iter()
        .filter_map(|a| match a {
            FakeDesktopAction::MouseClick { x, y, .. } => Some((x, y)),
            _ => None,
        })
        .collect();
    assert_eq!(all_clicks.len(), 2);
    assert!(
        (all_clicks[1].0 - 960.0).abs() < 1.0,
        "post-turn click should return to global display-1 (x=960), got {:?}",
        all_clicks[1]
    );
}

#[tokio::test]
async fn diagnostics_and_permissions_fail_closed_without_bridge_and_separate_helper_binaries() {
    use agistack_desktop_control::{
        ClipboardSnapshot, ConsentTokenRegistry, DesktopControlNode, DesktopControlPort,
        DesktopHardwareArbiter, DesktopNativeDriver, DriverCapabilities, DriverDiagnostics,
        FakeSurfaceBridge, ForegroundWindowIdentity, HardwareActivityCounters,
        NoopUnavailableBridge, SurfaceBridgeTransport, WindowLockState,
    };
    use agistack_opensky_contracts::OpenskyDiagnosticsDto;
    use agistack_opensky_plugin::OpenskyPlugin;
    use agistack_runtime::{
        DesktopMouseButton, HostKernel, InMemoryScopedStorage, ScopedDesktopPort,
    };
    use async_trait::async_trait;
    use serde_json::Value;

    /// Synthetic driver matching macOS native driver behavior where `/usr/sbin/screencapture`
    /// binary exists on disk (`capture_available = true`, helper flags in `diagnostics.permissions`)
    /// without any OS permission verification.
    struct HelperBinaryOnlyDriver;

    #[async_trait]
    impl DesktopNativeDriver for HelperBinaryOnlyDriver {
        fn platform(&self) -> &'static str {
            "macos"
        }
        fn driver_kind(&self) -> &'static str {
            "macos"
        }
        async fn mouse_move(&self, _x: f64, _y: f64) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn mouse_click(
            &self,
            _x: f64,
            _y: f64,
            _button: DesktopMouseButton,
            _clicks: u8,
            _modifiers: &[String],
        ) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn mouse_drag(
            &self,
            _fx: f64,
            _fy: f64,
            _tx: f64,
            _ty: f64,
            _button: DesktopMouseButton,
            _duration_ms: Option<u64>,
        ) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn mouse_scroll(&self, _x: f64, _y: f64, _dx: f64, _dy: f64) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn type_text(&self, _text: &str) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn key_press(&self, _key: &str, _modifiers: &[String]) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn key_combo(&self, _keys: &[String]) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn release_all_modifiers(&self) -> Result<(), String> {
            Ok(())
        }
        async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
            Ok(HardwareActivityCounters::default())
        }
        async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
            Ok(ClipboardSnapshot::default())
        }
        async fn clipboard_write_with_marker(
            &self,
            _text: &str,
            _marker: Option<&str>,
        ) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn clipboard_clear(&self) -> Result<(), String> {
            Err("unavailable".into())
        }
        async fn capabilities(&self) -> Result<DriverCapabilities, String> {
            Ok(DriverCapabilities {
                platform: "macos".into(),
                driver_kind: "macos".into(),
                input_available: false,
                accessibility_available: false,
                capture_available: true,
                window_lock_supported: true,
                app_launcher_supported: true,
            })
        }
        async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
            Ok(Vec::new())
        }
        async fn list_windows(&self, _include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
            Ok(Vec::new())
        }
        async fn active_controls(
            &self,
            _window_id: Option<&str>,
            _max_depth: Option<u32>,
        ) -> Result<Vec<DesktopControlNode>, String> {
            Ok(Vec::new())
        }
        async fn background_controls(
            &self,
            _window_id: &str,
            _max_depth: Option<u32>,
        ) -> Result<Vec<DesktopControlNode>, String> {
            Ok(Vec::new())
        }
        async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String> {
            Err("unavailable".into())
        }
        async fn direct_invoke(
            &self,
            _control_id: &str,
            _action: &str,
            _window_id: Option<&str>,
            _value: Option<Value>,
        ) -> Result<Value, String> {
            Err("unavailable".into())
        }
        async fn set_window_lock(
            &self,
            _window_id: Option<&str>,
        ) -> Result<WindowLockState, String> {
            Ok(WindowLockState {
                locked_window_id: None,
            })
        }
        async fn window_lock_state(&self) -> Result<WindowLockState, String> {
            Ok(WindowLockState {
                locked_window_id: None,
            })
        }
        async fn capture_frame(
            &self,
            _display_id: Option<&str>,
            _window_id: Option<&str>,
            _max_width: Option<u32>,
            _format: Option<&str>,
        ) -> Result<CapturedFrame, String> {
            Err("unavailable".into())
        }
        async fn launch_app(&self, _app_id: &str, _args: &[String]) -> Result<Value, String> {
            Err("unavailable".into())
        }
        async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
            Ok(DriverDiagnostics {
                platform: "macos".into(),
                driver_kind: "macos".into(),
                display_count: 0,
                locked_window_id: None,
                held_modifiers: Vec::new(),
                permissions: json!({
                    "screencapture": true,
                    "pbcopy": true,
                    "pbpaste": true,
                }),
                notes: vec!["synthetic helper-binary-only driver".into()],
            })
        }
    }

    // Part A: No surface bridge connected -> helper binary presence must NOT report screen_capture ok.
    let kernel_no_bridge = HostKernel::new("desktop");
    kernel_no_bridge.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let port_no_bridge = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(HelperBinaryOnlyDriver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(NoopUnavailableBridge::new()) as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel_no_bridge.attach_desktop_port(port_no_bridge as Arc<dyn ScopedDesktopPort>);
    let grants = agistack_opensky_plugin::manifest().permissions.required;
    kernel_no_bridge
        .mount_plugin(Arc::new(OpenskyPlugin::new()), None, Some(grants.clone()))
        .await
        .expect("mount opensky without bridge");

    let diag_resp = call_route(&kernel_no_bridge, "GET", "/diagnostics", None).await;
    assert_eq!(diag_resp.status, 200);
    let diag: OpenskyDiagnosticsDto =
        serde_json::from_slice(diag_resp.body.as_bytes().unwrap()).unwrap();
    assert!(!diag.all_ok, "no-bridge diagnostics must not report all_ok");
    let bridge_item = diag
        .items
        .iter()
        .find(|i| i.name == "surface_bridge")
        .expect("diagnostics must include surface_bridge item");
    assert!(
        !bridge_item.ok,
        "surface_bridge must be false without bridge"
    );
    let cap_item = diag
        .items
        .iter()
        .find(|i| i.name == "screen_capture")
        .expect("diagnostics must include screen_capture item");
    assert!(
        !cap_item.ok,
        "helper binary presence alone must not report screen_capture ok without bridge: {cap_item:?}"
    );

    let perms_resp = call_route(&kernel_no_bridge, "GET", "/permissions", None).await;
    assert_eq!(perms_resp.status, 200);
    let perms_json: Value = serde_json::from_slice(perms_resp.body.as_bytes().unwrap()).unwrap();
    assert_eq!(perms_json["surface_bridge_connected"], false);
    assert!(perms_json["bridge_permissions"].is_null());
    assert_eq!(
        perms_json["permissions"],
        json!({
            "accessibility": "unknown",
            "screen": "unknown",
            "microphone": "unknown",
        })
    );
    assert_eq!(perms_json["driver_helpers"]["screencapture"], true);

    let post_perms_resp = call_route(
        &kernel_no_bridge,
        "POST",
        "/permissions",
        Some(json!({ "permission": "screen" })),
    )
    .await;
    assert_eq!(post_perms_resp.status, 200);
    let post_perms_json: Value =
        serde_json::from_slice(post_perms_resp.body.as_bytes().unwrap()).unwrap();
    assert_eq!(post_perms_json["requested"], "screen");
    assert_eq!(post_perms_json["surface_bridge_connected"], false);
    assert_eq!(post_perms_json["permissions"]["screen"], "unknown");
    assert!(post_perms_json["bridge_permissions"].is_null());

    // Part B: Connected bridge with real Electron capture.permissions shape (ungranted vs granted).
    let kernel_bridge = HostKernel::new("desktop");
    kernel_bridge.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let bridge = Arc::new(FakeSurfaceBridge::new());
    bridge.set_handler(Arc::new(|method, _scope, _params| {
        if method == "capture.permissions" {
            return Ok(json!({
                "platform": "darwin",
                "screen": "not-determined",
                "microphone": "denied",
                "accessibility": false,
            }));
        }
        Ok(json!({ "ok": true }))
    }));
    let port_bridge = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(HelperBinaryOnlyDriver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel_bridge.attach_desktop_port(port_bridge as Arc<dyn ScopedDesktopPort>);
    kernel_bridge
        .mount_plugin(Arc::new(OpenskyPlugin::new()), None, Some(grants))
        .await
        .expect("mount opensky with bridge");

    let diag_denied_resp = call_route(&kernel_bridge, "GET", "/diagnostics", None).await;
    let diag_denied: OpenskyDiagnosticsDto =
        serde_json::from_slice(diag_denied_resp.body.as_bytes().unwrap()).unwrap();
    assert!(
        diag_denied
            .items
            .iter()
            .find(|i| i.name == "surface_bridge")
            .is_some_and(|i| i.ok),
        "connected bridge should report surface_bridge ok"
    );
    assert!(
        diag_denied
            .items
            .iter()
            .find(|i| i.name == "screen_capture")
            .is_some_and(|i| !i.ok),
        "not-determined bridge screen permission must fail closed in diagnostics"
    );

    let perms_bridge_resp = call_route(&kernel_bridge, "GET", "/permissions", None).await;
    let perms_bridge: Value =
        serde_json::from_slice(perms_bridge_resp.body.as_bytes().unwrap()).unwrap();
    assert_eq!(perms_bridge["surface_bridge_connected"], true);
    assert_eq!(
        perms_bridge["bridge_permissions"]["screen"],
        "not-determined"
    );
    assert_eq!(perms_bridge["bridge_permissions"]["microphone"], "denied");
    assert_eq!(perms_bridge["bridge_permissions"]["accessibility"], false);
}
