#![cfg(feature = "in-host")]

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_desktop_control::{
    CapturedFrame, ClipboardSnapshot, ConsentTokenRegistry, DesktopControlNode, DesktopControlPort,
    DesktopHardwareArbiter, DesktopNativeDriver, DisplayInfo, DriverCapabilities,
    DriverDiagnostics, FakeDesktopAction, FakeDesktopDriver, FakeSurfaceBridge,
    ForegroundWindowIdentity, HardwareActivityCounters, SurfaceBridgeTransport, WindowInfo,
    WindowLockState,
};
use agistack_opensky_contracts::{
    OpenskyCommandRequest, OpenskyCommandResponse, OpenskyDisplayDto, OpenskyStatusDto,
    OPENSKY_PLUGIN_ID,
};
use agistack_opensky_plugin::{OpenskyFactory, OpenskyPlugin};
use agistack_runtime::{
    DesktopMouseButton, HostKernel, InMemoryScopedStorage, PluginFactory, PluginManifestV2,
    PluginRuntimeKind, RuntimeResult, ScopedDesktopPort, ScopedHostApi, ZeroPrivilegePlugin,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use support::{
    call_route, invoke_desktop_tool, make_action, memory_image_store, parse_json, setup_opensky,
    solid_png_frame,
};

struct FaultyDriver {
    inner: Arc<FakeDesktopDriver>,
    fail_foreground: AtomicBool,
    fail_window_lock: AtomicBool,
}

impl FaultyDriver {
    fn new(inner: Arc<FakeDesktopDriver>) -> Self {
        Self {
            inner,
            fail_foreground: AtomicBool::new(false),
            fail_window_lock: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl DesktopNativeDriver for FaultyDriver {
    fn platform(&self) -> &'static str {
        self.inner.platform()
    }
    fn driver_kind(&self) -> &'static str {
        self.inner.driver_kind()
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
        fx: f64,
        fy: f64,
        tx: f64,
        ty: f64,
        button: DesktopMouseButton,
        duration_ms: Option<u64>,
    ) -> Result<(), String> {
        self.inner
            .mouse_drag(fx, fy, tx, ty, button, duration_ms)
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
    async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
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
        self.inner.list_displays().await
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
        if self.fail_foreground.load(Ordering::SeqCst) {
            return Err("accessibility foreground query unavailable".into());
        }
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
        if self.fail_window_lock.load(Ordering::SeqCst) {
            return Err("simulated OS lock release failure".into());
        }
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
        self.inner.launch_app(app_id, args).await
    }
    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        self.inner.diagnostics().await
    }
}

struct MockModelBinderPlugin {
    manifest: PluginManifestV2,
}

impl MockModelBinderPlugin {
    fn new() -> Self {
        let mut manifest = PluginManifestV2::new(
            "test.mock-llm-router",
            "Mock LLM Router",
            "0.1.0",
            PluginRuntimeKind::NativeModule,
        );
        manifest.permissions.required = vec!["llm:bind".into()];
        Self { manifest }
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for MockModelBinderPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        self.manifest.clone()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.model_bind("openai", "gpt-5-vision", true, Some(128_000), Arc::new(()))?;
        Ok(())
    }
}

fn binding_ids(params: &Value) -> Vec<String> {
    params
        .get("bindings")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|b| b.get("id").and_then(Value::as_str).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn binding_accel(params: &Value, id: &str) -> Option<String> {
    params
        .get("bindings")
        .and_then(Value::as_array)?
        .iter()
        .find(|b| b.get("id").and_then(Value::as_str) == Some(id))?
        .get("accelerator")
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[tokio::test]
async fn idle_binds_only_toggle_bar_and_active_scopes_bind_and_unbind_escape() {
    let h = setup_opensky(None, &[]).await;

    // On publication while idle: ONLY opensky.toggle_bar is bound, NEVER bare Escape!
    let initial_binds: Vec<_> = h
        .bridge
        .recorded_calls()
        .into_iter()
        .filter(|c| c.method == "surface.bind_hotkeys")
        .collect();
    assert!(
        !initial_binds.is_empty(),
        "on_published must bind toggle_bar hotkey"
    );
    for call in &initial_binds {
        let ids = binding_ids(&call.params);
        assert_eq!(
            ids,
            vec!["opensky.toggle_bar".to_string()],
            "idle Opensky must NEVER hijack OS-wide Escape"
        );
    }

    // Starting a learning session enters an active escape scope -> binds Escape.
    let before_learn = h.bridge.recorded_calls().len();
    let learn_resp = call_route(
        &h.kernel,
        "POST",
        "/learning/start",
        Some(json!({ "name": "Demo Flow" })),
    )
    .await;
    assert_eq!(learn_resp.status, 200);

    let learn_binds: Vec<_> = h.bridge.recorded_calls()[before_learn..]
        .iter()
        .filter(|c| c.method == "surface.bind_hotkeys")
        .cloned()
        .collect();
    assert!(
        learn_binds.iter().any(|c| {
            let ids = binding_ids(&c.params);
            ids.contains(&"opensky.toggle_bar".to_string())
                && ids.contains(&"opensky.emergency_stop".to_string())
                && binding_accel(&c.params, "opensky.emergency_stop").as_deref() == Some("Escape")
        }),
        "active learning scope must dynamically bind Escape"
    );

    // Cancelling the learning session returns to idle -> unbinds opensky.emergency_stop!
    let before_cancel = h.bridge.recorded_calls().len();
    let cancel_resp = call_route(&h.kernel, "POST", "/learning/cancel", None).await;
    assert_eq!(cancel_resp.status, 200);

    let unbind_calls: Vec<_> = h.bridge.recorded_calls()[before_cancel..]
        .iter()
        .filter(|c| c.method == "surface.unbind_hotkeys")
        .cloned()
        .collect();
    assert!(
        unbind_calls.iter().any(|c| {
            c.params
                .get("ids")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|v| v.as_str() == Some("opensky.emergency_stop"))
                })
        }),
        "returning to idle must unbind Escape"
    );
}

#[tokio::test]
async fn host_event_bridge_wires_hotkey_toggle_tray_ask_and_epoch_emergency_stop() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let bar_visible = Arc::new(AtomicBool::new(false));
    let bar_visible_handler = Arc::clone(&bar_visible);
    bridge.set_handler(Arc::new(move |method, _params, _scope| {
        if method == "surface.open_floating_bar" {
            bar_visible_handler.store(true, Ordering::SeqCst);
            return Ok(json!({ "ok": true, "visible": true }));
        }
        if method == "surface.close_floating_bar" {
            bar_visible_handler.store(false, Ordering::SeqCst);
            return Ok(json!({ "ok": true, "visible": false }));
        }
        if method == "surface.query_state" {
            return Ok(json!({
                "floating_bar": { "visible": bar_visible_handler.load(Ordering::SeqCst) }
            }));
        }
        Ok(json!({ "ok": true }))
    }));

    let port = Arc::new(DesktopControlPort::new(
        Arc::clone(&arbiter),
        consent,
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));
    port.attach_host_event_bridge(kernel.clone());
    kernel.attach_desktop_port(Arc::clone(&port) as Arc<dyn ScopedDesktopPort>);

    let plugin = OpenskyFactory::new()
        .with_image_store(Some(memory_image_store()))
        .build();
    let grants = plugin.manifest().permissions.required.clone();
    kernel
        .mount_plugin(plugin, None, Some(grants))
        .await
        .expect("mount opensky");

    let gen = bridge
        .recorded_calls()
        .iter()
        .find(|c| c.method == "surface.bind_hotkeys")
        .and_then(|c| c.scope.as_ref().map(|s| s.generation))
        .expect("generation present");

    // 1. Hotkey toggle when hidden -> opens Floating Bar.
    bridge.emit_notification(
        "surface.hotkey_triggered",
        json!({
            "plugin_id": OPENSKY_PLUGIN_ID,
            "generation": gen,
            "id": "opensky.toggle_bar",
            "accelerator": "CommandOrControl+Shift+Space"
        }),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        bar_visible.load(Ordering::SeqCst),
        "toggle hotkey should open hidden bar"
    );
    assert!(
        bridge.recorded_calls().iter().any(|c| {
            c.method == "surface.open_floating_bar"
                && c.params.get("route").and_then(Value::as_str)
                    == Some("#/surface/agistack.opensky/opensky-bar")
        }),
        "open_floating_bar must target #/surface/agistack.opensky/opensky-bar"
    );

    // 2. Stale generation hotkey event MUST be ignored.
    let calls_before_stale = bridge.recorded_calls().len();
    bridge.emit_notification(
        "surface.hotkey_triggered",
        json!({
            "plugin_id": OPENSKY_PLUGIN_ID,
            "generation": gen + 999,
            "id": "opensky.toggle_bar",
            "accelerator": "CommandOrControl+Shift+Space"
        }),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(bridge.recorded_calls().len(), calls_before_stale);

    // 3. Hotkey toggle when visible -> closes Floating Bar.
    bridge.emit_notification(
        "surface.hotkey_triggered",
        json!({
            "plugin_id": OPENSKY_PLUGIN_ID,
            "generation": gen,
            "id": "opensky.toggle_bar",
            "accelerator": "CommandOrControl+Shift+Space"
        }),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        !bar_visible.load(Ordering::SeqCst),
        "toggle hotkey should close visible bar"
    );

    // 4. Tray "Ask" -> always opens Floating Bar.
    bridge.emit_notification(
        "surface.tray_ask",
        json!({ "plugin_id": OPENSKY_PLUGIN_ID, "generation": gen }),
    );
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert!(
        bar_visible.load(Ordering::SeqCst),
        "tray_ask should open floating bar"
    );

    // 5. Explicit protocol directive "/bar close" controls the floating bar from UI/API.
    let close_cmd = call_route(
        &kernel,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "/bar close".into(),
            locale: Some("en".into()),
            source: Some("workbench".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(close_cmd.status, 200);
    let parsed: OpenskyCommandResponse = parse_json(&close_cmd);
    assert_eq!(parsed.status, "completed");
    assert!(!bar_visible.load(Ordering::SeqCst));

    // 6. Start a learning session, then emit Electron escape_hotkey epoch bump -> emergency stop!
    let learn = call_route(
        &kernel,
        "POST",
        "/learning/start",
        Some(json!({ "name": "Cancel Me" })),
    )
    .await;
    assert_eq!(learn.status, 200);
    let status_before: OpenskyStatusDto =
        parse_json(&call_route(&kernel, "GET", "/status", None).await);
    assert!(status_before.learning_workflow_name.is_some());

    bridge.emit_notification(
        "epoch.bump",
        json!({ "reason": "escape_hotkey", "epoch": 11 }),
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    let status_after: OpenskyStatusDto =
        parse_json(&call_route(&kernel, "GET", "/status", None).await);
    assert!(
        status_after.learning_workflow_name.is_none(),
        "escape_hotkey epoch bump must trigger emergency_stop and clear active lesson"
    );
}

#[tokio::test]
async fn electron_capture_displays_round_trips_through_opensky_displays_route() {
    let h = setup_opensky(None, &[]).await;
    // Empty native display list forces DesktopControlPort to fall back to Electron capture.displays.
    h.driver.set_displays(vec![]);
    h.bridge.set_handler(Arc::new(|method, _params, _scope| {
        if method == "capture.displays" {
            return Ok(json!({
                "displays": [
                    {
                        "id": "101",
                        "name": "Built-in Retina",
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
                        "id": "202",
                        "bounds": { "x": 1728, "y": 0, "width": 2560, "height": 1440 },
                        "scale_factor": 1.0,
                        "primary": false
                    }
                ]
            }));
        }
        Ok(json!({ "ok": true }))
    }));

    let resp = call_route(&h.kernel, "GET", "/displays", None).await;
    assert_eq!(resp.status, 200);
    let displays: Vec<OpenskyDisplayDto> = parse_json(&resp);
    assert_eq!(displays.len(), 2);
    assert_eq!(displays[0].id, "101");
    assert_eq!(displays[0].name, "Built-in Retina");
    assert_eq!(displays[0].width, 1728);
    assert_eq!(displays[0].height, 1117);
    assert!(displays[0].is_primary);

    assert_eq!(displays[1].id, "202");
    assert_eq!(displays[1].name, "Display 2");
    assert_eq!(displays[1].x, 1728);
    assert_eq!(displays[1].width, 2560);
    assert_eq!(displays[1].height, 1440);
}

fn parse_tool_output(val: &Value) -> Value {
    let raw = val
        .get("output")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("tool response missing output string: {val}"));
    serde_json::from_str(raw).unwrap_or_else(|e| panic!("invalid tool JSON: {e}; raw={raw}"))
}

#[tokio::test]
async fn guard_degrades_foreground_identity_for_read_only_batches_only_when_window_only_off() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let inner = Arc::new(FakeDesktopDriver::new());
    inner.set_capture_frame(solid_png_frame(12, 34, 56));
    let faulty = Arc::new(FaultyDriver::new(Arc::clone(&inner)));
    faulty.fail_foreground.store(true, Ordering::SeqCst);

    let port = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&faulty) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()) as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let plugin = OpenskyFactory::new()
        .with_image_store(Some(memory_image_store()))
        .build();
    let grants = plugin.manifest().permissions.required.clone();
    kernel
        .mount_plugin(plugin, None, Some(grants))
        .await
        .expect("mount opensky");

    // 1. Read-only batch (screenshot + wait) succeeds when window_only is false even if foreground fails.
    let mut wait = make_action("wait", "Pause briefly");
    wait.duration_ms = Some(10);
    let ro_resp = invoke_desktop_tool(
        &kernel,
        vec![make_action("screenshot", "Inspect screen"), wait],
    )
    .await
    .expect("read-only tool invoke should not error");
    let ro_out = parse_tool_output(&ro_resp);
    assert_eq!(
        ro_out["ok"],
        json!(true),
        "read-only batch should degrade gracefully: {ro_out}"
    );

    // 2. Mutating batch (click) STILL fails closed when foreground identity fails!
    let mut click = make_action("click", "none");
    click.x = Some(100.0);
    click.y = Some(100.0);
    let mut_res = invoke_desktop_tool(&kernel, vec![click]).await;
    assert!(
        mut_res.is_err(),
        "mutating batch must fail closed when foreground unavailable: {mut_res:?}"
    );

    // 3. Even read-only batch fails closed when window_only is true!
    let ns = format!("plugin:{OPENSKY_PLUGIN_ID}");
    kernel
        .context()
        .settings()
        .update(&ns, json!({ "window_only": true }))
        .expect("enable window_only");
    let wo_res = invoke_desktop_tool(&kernel, vec![make_action("screenshot", "none")]).await;
    assert!(
        wo_res.is_err(),
        "window_only read-only batch must fail closed: {wo_res:?}"
    );
}

#[tokio::test]
async fn settings_update_rebinds_hotkey_immediately_and_updates_sensitivity_threshold() {
    let h = setup_opensky(None, &[]).await;
    h.driver.set_capture_frame(solid_png_frame(90, 90, 90));
    h.bridge.set_handler(Arc::new(|method, _params, _scope| {
        if method == "consent.request" {
            return Ok(json!({ "approved": true, "reason": "approved_in_test" }));
        }
        Ok(json!({ "ok": true }))
    }));
    let ns = format!("plugin:{OPENSKY_PLUGIN_ID}");

    // 1. Live hotkey update rebinds immediately without binding bare Escape while idle.
    let before_rebind = h.bridge.recorded_calls().len();
    h.kernel
        .context()
        .settings()
        .update(
            &ns,
            json!({
                "hotkey": "Alt+Shift+Space",
                "sensitivity": "high"
            }),
        )
        .expect("update opensky settings");
    tokio::time::sleep(Duration::from_millis(60)).await;

    let rebind_calls: Vec<_> = h.bridge.recorded_calls()[before_rebind..]
        .iter()
        .filter(|c| c.method == "surface.bind_hotkeys")
        .cloned()
        .collect();
    assert!(
        rebind_calls.iter().any(|c| {
            binding_ids(&c.params) == vec!["opensky.toggle_bar".to_string()]
                && binding_accel(&c.params, "opensky.toggle_bar").as_deref()
                    == Some("Alt+Shift+Space")
        }),
        "updating hotkey must immediately rebind opensky.toggle_bar without idle Escape"
    );

    // 2. With sensitivity = "high" (24px threshold), a 30px human cursor movement triggers takeover!
    h.driver
        .set_on_input_hook(Some(Arc::new(move |action, drv| {
            if matches!(action, FakeDesktopAction::MouseClick { .. }) {
                drv.simulate_human_cursor_delta(30.0, 0.0);
            }
        })));
    let mut click_high = make_action("click", "none");
    click_high.x = Some(150.0);
    click_high.y = Some(150.0);
    let high_res = invoke_desktop_tool(&h.kernel, vec![click_high]).await;
    let high_summary = match &high_res {
        Ok(val) => parse_tool_output(val).to_string(),
        Err(err) => err.to_string(),
    };
    assert!(
        high_res.is_err() || high_summary.contains("human_takeover"),
        "30px human delta must trip high sensitivity (24px threshold): {high_summary}"
    );
    assert!(
        high_summary.contains("human_takeover"),
        "expected human_takeover error, got: {high_summary}"
    );

    // 3. Switch sensitivity = "low" (120px threshold): the SAME 30px human delta is tolerated!
    h.kernel
        .context()
        .settings()
        .update(
            &ns,
            json!({
                "hotkey": "Alt+Shift+Space",
                "sensitivity": "low"
            }),
        )
        .expect("update sensitivity to low");
    let mut click_low = make_action("click", "none");
    click_low.x = Some(160.0);
    click_low.y = Some(160.0);
    let low_resp = invoke_desktop_tool(&h.kernel, vec![click_low])
        .await
        .expect("low sensitivity click");
    let low_out = parse_tool_output(&low_resp);
    assert_eq!(
        low_out["ok"],
        json!(true),
        "30px human delta should pass under low sensitivity (120px threshold): {low_out}"
    );
}

#[tokio::test]
async fn recordings_rejects_unknown_action_and_window_lock_preserves_state_on_release_failure() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let inner = Arc::new(FakeDesktopDriver::new());
    let faulty = Arc::new(FaultyDriver::new(Arc::clone(&inner)));
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let rec_starts = Arc::new(Mutex::new(0usize));
    let rec_starts_h = Arc::clone(&rec_starts);
    bridge.set_handler(Arc::new(move |method, _params, _scope| {
        if method == "capture.record_start" {
            *rec_starts_h.lock().unwrap() += 1;
        }
        Ok(json!({ "ok": true }))
    }));

    let port = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&faulty) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    let plugin = OpenskyFactory::new()
        .with_image_store(Some(memory_image_store()))
        .build();
    let grants = plugin.manifest().permissions.required.clone();
    kernel
        .mount_plugin(plugin, None, Some(grants))
        .await
        .expect("mount opensky");

    // 1. Typo "stpo" on POST /recordings must return HTTP 400 and NOT start a recording!
    let typo_resp = call_route(
        &kernel,
        "POST",
        "/recordings",
        Some(json!({ "action": "stpo" })),
    )
    .await;
    assert_eq!(typo_resp.status, 400);
    assert_eq!(
        *rec_starts.lock().unwrap(),
        0,
        "typo action must never start recording"
    );

    // 2. Lock window cleanly first.
    let lock_resp = call_route(
        &kernel,
        "POST",
        "/window-lock",
        Some(json!({ "window_id": "win-1" })),
    )
    .await;
    assert_eq!(lock_resp.status, 200);
    let locked_body: Value = parse_json(&lock_resp);
    assert_eq!(locked_body["window_locked"], json!(true));

    // 3. Simulate driver failure on release -> HTTP 500 AND window_locked stays true!
    faulty.fail_window_lock.store(true, Ordering::SeqCst);
    let release_resp = call_route(
        &kernel,
        "POST",
        "/window-lock",
        Some(json!({ "release": true })),
    )
    .await;
    assert_eq!(release_resp.status, 500);
    let state_after: Value = parse_json(&call_route(&kernel, "GET", "/window-lock", None).await);
    assert_eq!(
        state_after["window_locked"],
        json!(true),
        "failed driver release must not silently clear window_locked"
    );
}

#[tokio::test]
async fn model_bound_hydrates_on_startup_when_llm_router_boots_before_opensky() {
    let kernel = HostKernel::new("desktop");
    kernel.attach_storage_port(Arc::new(InMemoryScopedStorage::new()));
    let port = Arc::new(DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(FakeDesktopDriver::new()) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()) as Arc<dyn SurfaceBridgeTransport>,
    ));
    kernel.attach_desktop_port(port as Arc<dyn ScopedDesktopPort>);

    // Boot model binder BEFORE agistack.opensky (simulating llm-router booting first).
    let router = Arc::new(MockModelBinderPlugin::new());
    let router_grants = router.manifest().permissions.required.clone();
    kernel
        .mount_plugin(router, None, Some(router_grants))
        .await
        .expect("mount mock llm router");

    let opensky = Arc::new(OpenskyPlugin::new());
    let opensky_grants = opensky.manifest().permissions.required.clone();
    kernel
        .mount_plugin(opensky, None, Some(opensky_grants))
        .await
        .expect("mount opensky");

    let status: OpenskyStatusDto = parse_json(&call_route(&kernel, "GET", "/status", None).await);
    assert!(
        status.model_bound,
        "model_bound must hydrate true on startup when llm-router booted before opensky"
    );
    assert_eq!(status.active_model.as_deref(), Some("openai/gpt-5-vision"));
}
