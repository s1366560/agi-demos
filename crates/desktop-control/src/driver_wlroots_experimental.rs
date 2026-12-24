//! Experimental Linux wlroots (niri / Sway) desktop driver.
//!
//! Strictly gated behind `experimental_wlroots: bool` (default fail-closed).
//! Even when enabled, permits ONLY local-only `scroll`, `copy_region`/`screenshot`,
//! `open` (allowlisted app launcher), and `label`, rejecting unrestricted pointer
//! clicks, pointer moves, drags, arbitrary keystrokes, and mutating direct invokes
//! with a clear `experimental_backend_restricted` error.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    AppLaunchAllowlist, CapturedFrame, ControlBounds, DesktopControlNode, DesktopNativeDriver,
    DisplayInfo, DriverCapabilities, DriverDiagnostics, ForegroundWindowIdentity,
    HardwareActivityCounters, WindowInfo, WindowLockState,
};
use crate::linux_detect::{
    correlate_clipboard_marker, EnvSnapshot, LinuxCommandRunner, SystemLinuxCommandRunner,
    WAYLAND_CLIPBOARD_TEXT_MIME, WLROOTS_ENV_ALLOWLIST,
};

const CMD_TIMEOUT: Duration = Duration::from_secs(5);
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);

/// Supported experimental wlroots Wayland compositors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WlrootsCompositor {
    Niri,
    Sway,
}

struct WlrootsState {
    locked_window_id: Option<String>,
    clipboard_ownership: Option<(String, String)>,
    allowlist: AppLaunchAllowlist,
}

/// Experimental niri / Sway driver restricted to local-only operations.
pub struct WlrootsExperimentalDriver {
    compositor: WlrootsCompositor,
    env: EnvSnapshot,
    experimental_wlroots: bool,
    runner: Arc<dyn LinuxCommandRunner>,
    state: StdMutex<WlrootsState>,
}

impl WlrootsExperimentalDriver {
    pub fn new(
        compositor: WlrootsCompositor,
        env: EnvSnapshot,
        experimental_wlroots: bool,
    ) -> Self {
        Self::with_runner(
            compositor,
            env,
            experimental_wlroots,
            Arc::new(SystemLinuxCommandRunner::new()),
        )
    }

    pub fn with_runner(
        compositor: WlrootsCompositor,
        env: EnvSnapshot,
        experimental_wlroots: bool,
        runner: Arc<dyn LinuxCommandRunner>,
    ) -> Self {
        Self {
            compositor,
            env,
            experimental_wlroots,
            runner,
            state: StdMutex::new(WlrootsState {
                locked_window_id: None,
                clipboard_ownership: None,
                allowlist: AppLaunchAllowlist::default_platform(),
            }),
        }
    }

    fn wlroots_env(&self) -> Vec<(String, String)> {
        self.env.allowlisted_env(WLROOTS_ENV_ALLOWLIST)
    }

    fn has_session(&self) -> bool {
        let sock = match self.compositor {
            WlrootsCompositor::Niri => self.env.niri_socket.as_deref(),
            WlrootsCompositor::Sway => self.env.swaysock.as_deref(),
        };
        sock.is_some_and(|s| !s.trim().is_empty())
            || self
                .env
                .wayland_display
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    fn require_enabled(&self, op: &str) -> Result<(), String> {
        if !self.experimental_wlroots {
            return Err(format!(
                "experimental_backend_restricted: {} is disabled by default (enable experimental_wlroots for local-only scroll, copy_region/screenshot, open, and label; blocked '{op}')",
                self.driver_kind()
            ));
        }
        Ok(())
    }

    fn restricted_op(&self, op: &str) -> String {
        format!(
            "experimental_backend_restricted: {} permits only local-only scroll, copy_region/screenshot, open, and label (rejected '{op}')",
            self.driver_kind()
        )
    }

    async fn run_cmd(
        &self,
        bin: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let env = self.wlroots_env();
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.runner.run(bin, &owned, &env, timeout).await
    }

    async fn run_cmd_stdin(
        &self,
        bin: &str,
        args: &[&str],
        stdin: &[u8],
        timeout: Duration,
    ) -> Result<(), String> {
        let env = self.wlroots_env();
        let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.runner
            .run_with_stdin(bin, &owned, stdin, &env, timeout)
            .await
    }

    fn record_clipboard_ownership(&self, text: &str, marker: Option<&str>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.clipboard_ownership = marker.map(|m| (text.to_string(), m.to_string()));
    }

    fn resolve_clipboard_ownership(&self, live_text: Option<&str>) -> Option<String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let matched = correlate_clipboard_marker(live_text, st.clipboard_ownership.as_ref());
        if matched.is_none() {
            st.clipboard_ownership = None;
        }
        matched
    }
}

fn collect_sway_windows(node: &Value, out: &mut Vec<WindowInfo>) {
    if let Some(pid) = node.get("pid").and_then(Value::as_u64) {
        if pid > 0 {
            let id = node
                .get("id")
                .and_then(Value::as_i64)
                .map(|i| i.to_string())
                .unwrap_or_default();
            if !id.is_empty() {
                let rect = node.get("rect");
                let app_id = node
                    .get("app_id")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        node.get("window_properties")
                            .and_then(|p| p.get("class"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("sway.window")
                    .to_string();
                out.push(WindowInfo {
                    id,
                    title: node
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    app_id,
                    pid: pid as u32,
                    bounds: ControlBounds {
                        x: rect
                            .and_then(|r| r.get("x"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                        y: rect
                            .and_then(|r| r.get("y"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                        width: rect
                            .and_then(|r| r.get("width"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                        height: rect
                            .and_then(|r| r.get("height"))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                    },
                    minimized: !node.get("visible").and_then(Value::as_bool).unwrap_or(true),
                    display_id: None,
                });
            }
        }
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(Value::as_array) {
            for child in children {
                collect_sway_windows(child, out);
            }
        }
    }
}

fn find_sway_focused(node: &Value) -> Option<ForegroundWindowIdentity> {
    if node.get("focused").and_then(Value::as_bool) == Some(true)
        && node.get("pid").and_then(Value::as_u64).unwrap_or(0) > 0
    {
        let id = node.get("id").and_then(Value::as_i64)?.to_string();
        let pid = node.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
        let title = node.get("name").and_then(Value::as_str).unwrap_or_default();
        let app_id = node
            .get("app_id")
            .and_then(Value::as_str)
            .unwrap_or("sway.window");
        return Some(ForegroundWindowIdentity::new(id, app_id, title, pid));
    }
    for key in ["nodes", "floating_nodes"] {
        if let Some(children) = node.get(key).and_then(Value::as_array) {
            for child in children {
                if let Some(found) = find_sway_focused(child) {
                    return Some(found);
                }
            }
        }
    }
    None
}

#[async_trait]
impl DesktopNativeDriver for WlrootsExperimentalDriver {
    fn platform(&self) -> &'static str {
        "linux"
    }

    fn driver_kind(&self) -> &'static str {
        match self.compositor {
            WlrootsCompositor::Niri => "niri-experimental",
            WlrootsCompositor::Sway => "sway-experimental",
        }
    }

    fn supports_cursor_borrow(&self) -> bool {
        false
    }

    async fn mouse_move(&self, _x: f64, _y: f64) -> Result<(), String> {
        Err(self.restricted_op("mouse_move"))
    }

    async fn mouse_click(
        &self,
        _x: f64,
        _y: f64,
        _button: DesktopMouseButton,
        _clicks: u8,
        _modifiers: &[String],
    ) -> Result<(), String> {
        Err(self.restricted_op("mouse_click"))
    }

    async fn mouse_click_in_place(
        &self,
        _button: DesktopMouseButton,
        _clicks: u8,
        _modifiers: &[String],
    ) -> Result<(), String> {
        Err(self.restricted_op("mouse_click"))
    }

    async fn mouse_drag(
        &self,
        _from_x: f64,
        _from_y: f64,
        _to_x: f64,
        _to_y: f64,
        _button: DesktopMouseButton,
        _duration_ms: Option<u64>,
    ) -> Result<(), String> {
        Err(self.restricted_op("mouse_drag"))
    }

    async fn mouse_scroll(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() || !delta_x.is_finite() || !delta_y.is_finite() {
            return Err("scroll coordinates and deltas must be finite".into());
        }
        self.mouse_scroll_in_place(delta_x, delta_y).await
    }

    async fn mouse_scroll_in_place(&self, delta_x: f64, delta_y: f64) -> Result<(), String> {
        self.require_enabled("scroll")?;
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err("scroll deltas must be finite".into());
        }
        if delta_x.abs() < 0.5 && delta_y.abs() < 0.5 {
            return Ok(());
        }
        let dy = (delta_y.round() as i64).clamp(-500, 500).to_string();
        let dx = (delta_x.round() as i64).clamp(-500, 500).to_string();
        self.run_cmd("wlrctl", &["pointer", "scroll", &dy, &dx], CMD_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn type_text(&self, _text: &str) -> Result<(), String> {
        Err(self.restricted_op("type_text"))
    }

    async fn key_press(&self, _key: &str, _modifiers: &[String]) -> Result<(), String> {
        Err(self.restricted_op("key_press"))
    }

    async fn key_combo(&self, _keys: &[String]) -> Result<(), String> {
        Err(self.restricted_op("key_combo"))
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        Ok(HardwareActivityCounters::default())
    }

    async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
        self.require_enabled("clipboard_read")?;
        let text = self
            .run_cmd(
                "wl-paste",
                &["--no-newline", "--type", WAYLAND_CLIPBOARD_TEXT_MIME],
                CLIPBOARD_TIMEOUT,
            )
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).to_string());
        let ownership_marker = self.resolve_clipboard_ownership(text.as_deref());
        Ok(ClipboardSnapshot {
            text,
            ownership_marker,
        })
    }

    async fn clipboard_write_with_marker(
        &self,
        text: &str,
        marker: Option<&str>,
    ) -> Result<(), String> {
        self.require_enabled("clipboard_write")?;
        self.run_cmd_stdin(
            "wl-copy",
            &["--type", WAYLAND_CLIPBOARD_TEXT_MIME],
            text.as_bytes(),
            CLIPBOARD_TIMEOUT,
        )
        .await?;
        self.record_clipboard_ownership(text, marker);
        Ok(())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        self.require_enabled("clipboard_clear")?;
        self.record_clipboard_ownership("", None);
        self.run_cmd_stdin("wl-copy", &["--clear"], b"", CLIPBOARD_TIMEOUT)
            .await
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        let enabled = self.experimental_wlroots && self.has_session();
        Ok(DriverCapabilities {
            platform: "linux".into(),
            driver_kind: self.driver_kind().into(),
            // Full pointer/keyboard control is strictly restricted on experimental wlroots.
            input_available: false,
            accessibility_available: false,
            capture_available: enabled && self.runner.binary_available("grim"),
            window_lock_supported: enabled,
            app_launcher_supported: enabled,
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        self.require_enabled("list_displays")?;
        if !self.has_session() {
            return Ok(Vec::new());
        }
        match self.compositor {
            WlrootsCompositor::Niri => {
                if !self.runner.binary_available("niri") {
                    return Ok(Vec::new());
                }
                let raw = self
                    .run_cmd("niri", &["msg", "-j", "outputs"], CMD_TIMEOUT)
                    .await?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid niri outputs JSON: {e}"))?;
                let Some(map) = parsed.as_object() else {
                    return Ok(Vec::new());
                };
                let mut displays = Vec::with_capacity(map.len());
                for (name, item) in map {
                    let logical = item.get("logical");
                    displays.push(DisplayInfo {
                        id: name.clone(),
                        name: name.clone(),
                        x: logical
                            .and_then(|l| l.get("x"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0) as i32,
                        y: logical
                            .and_then(|l| l.get("y"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0) as i32,
                        width: logical
                            .and_then(|l| l.get("width"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        height: logical
                            .and_then(|l| l.get("height"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        scale_factor: logical
                            .and_then(|l| l.get("scale"))
                            .and_then(Value::as_f64)
                            .unwrap_or(1.0),
                        primary: displays.is_empty(),
                    });
                }
                Ok(displays)
            }
            WlrootsCompositor::Sway => {
                if !self.runner.binary_available("swaymsg") {
                    return Ok(Vec::new());
                }
                let raw = self
                    .run_cmd("swaymsg", &["-t", "get_outputs"], CMD_TIMEOUT)
                    .await?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid swaymsg outputs JSON: {e}"))?;
                let Some(arr) = parsed.as_array() else {
                    return Ok(Vec::new());
                };
                let mut displays = Vec::with_capacity(arr.len());
                for item in arr {
                    if !item.get("active").and_then(Value::as_bool).unwrap_or(true) {
                        continue;
                    }
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    let rect = item.get("rect");
                    displays.push(DisplayInfo {
                        id: name.clone(),
                        name,
                        x: rect
                            .and_then(|r| r.get("x"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0) as i32,
                        y: rect
                            .and_then(|r| r.get("y"))
                            .and_then(Value::as_i64)
                            .unwrap_or(0) as i32,
                        width: rect
                            .and_then(|r| r.get("width"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        height: rect
                            .and_then(|r| r.get("height"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0) as u32,
                        scale_factor: item.get("scale").and_then(Value::as_f64).unwrap_or(1.0),
                        primary: item
                            .get("focused")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    });
                }
                if !displays.is_empty() && !displays.iter().any(|d| d.primary) {
                    displays[0].primary = true;
                }
                Ok(displays)
            }
        }
    }

    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        self.require_enabled("list_windows")?;
        if !self.has_session() {
            return Ok(Vec::new());
        }
        match self.compositor {
            WlrootsCompositor::Niri => {
                if !self.runner.binary_available("niri") {
                    return Ok(Vec::new());
                }
                let raw = self
                    .run_cmd("niri", &["msg", "-j", "windows"], CMD_TIMEOUT)
                    .await?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid niri windows JSON: {e}"))?;
                let Some(arr) = parsed.as_array() else {
                    return Ok(Vec::new());
                };
                Ok(arr
                    .iter()
                    .filter_map(|w| {
                        let id = w.get("id")?.as_u64()?.to_string();
                        Some(WindowInfo {
                            id,
                            title: w
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .into(),
                            app_id: w
                                .get("app_id")
                                .and_then(Value::as_str)
                                .unwrap_or("niri.window")
                                .into(),
                            pid: w.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32,
                            bounds: ControlBounds {
                                x: 0.0,
                                y: 0.0,
                                width: 0.0,
                                height: 0.0,
                            },
                            minimized: false,
                            display_id: None,
                        })
                    })
                    .collect())
            }
            WlrootsCompositor::Sway => {
                if !self.runner.binary_available("swaymsg") {
                    return Ok(Vec::new());
                }
                let raw = self
                    .run_cmd("swaymsg", &["-t", "get_tree"], CMD_TIMEOUT)
                    .await?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid swaymsg tree JSON: {e}"))?;
                let mut windows = Vec::new();
                collect_sway_windows(&parsed, &mut windows);
                if !include_minimized {
                    windows.retain(|w| !w.minimized);
                }
                Ok(windows)
            }
        }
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
        self.require_enabled("foreground_identity")?;
        match self.compositor {
            WlrootsCompositor::Niri => {
                let raw = self
                    .run_cmd("niri", &["msg", "-j", "focused-window"], CMD_TIMEOUT)
                    .await?;
                let val: Value = serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid niri focused-window JSON: {e}"))?;
                let id = val
                    .get("id")
                    .and_then(Value::as_u64)
                    .map(|n| n.to_string())
                    .ok_or_else(|| "no focused niri window".to_string())?;
                let app_id = val
                    .get("app_id")
                    .and_then(Value::as_str)
                    .unwrap_or("niri.window");
                let title = val.get("title").and_then(Value::as_str).unwrap_or_default();
                let pid = val.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
                Ok(ForegroundWindowIdentity::new(id, app_id, title, pid))
            }
            WlrootsCompositor::Sway => {
                let raw = self
                    .run_cmd("swaymsg", &["-t", "get_tree"], CMD_TIMEOUT)
                    .await?;
                let val: Value = serde_json::from_slice(&raw)
                    .map_err(|e| format!("invalid swaymsg tree JSON: {e}"))?;
                find_sway_focused(&val).ok_or_else(|| "no focused Sway window".into())
            }
        }
    }

    async fn direct_invoke(
        &self,
        control_id: &str,
        action: &str,
        window_id: Option<&str>,
        value: Option<Value>,
    ) -> Result<Value, String> {
        self.require_enabled(action)?;
        if action.eq_ignore_ascii_case("open") {
            if let Some(app_id) = control_id.strip_prefix("app:") {
                return self.launch_app(app_id, &[]).await;
            }
        }
        if action.eq_ignore_ascii_case("label") {
            return Ok(json!({
                "labeled": true,
                "control_id": control_id,
                "window_id": window_id,
                "value": value,
            }));
        }
        Err(self.restricted_op(&format!("direct_invoke:{action}")))
    }

    async fn set_window_lock(&self, window_id: Option<&str>) -> Result<WindowLockState, String> {
        self.require_enabled("window_lock")?;
        let locked_window_id = window_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.locked_window_id = locked_window_id.clone();
        Ok(WindowLockState { locked_window_id })
    }

    async fn window_lock_state(&self) -> Result<WindowLockState, String> {
        let locked_window_id = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked_window_id
            .clone();
        Ok(WindowLockState { locked_window_id })
    }

    async fn capture_frame(
        &self,
        display_id: Option<&str>,
        window_id: Option<&str>,
        _max_width: Option<u32>,
        format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        self.require_enabled("screenshot")?;
        if !self.has_session() || !self.runner.binary_available("grim") {
            return Err("wlroots grim capture helper unavailable".into());
        }
        let use_jpeg = matches!(
            format.map(str::to_ascii_lowercase).as_deref(),
            Some("jpeg" | "jpg")
        );
        let mut args: Vec<String> = Vec::new();
        if let Some(wid) = window_id {
            let win = self
                .list_windows(true)
                .await?
                .into_iter()
                .find(|w| w.id == wid)
                .filter(|w| w.bounds.width >= 1.0 && w.bounds.height >= 1.0)
                .ok_or_else(|| format!("window-scoped capture bounds unavailable for '{wid}'"))?;
            let (x, y) = (win.bounds.x.round() as i64, win.bounds.y.round() as i64);
            let (w, h) = (
                win.bounds.width.round() as i64,
                win.bounds.height.round() as i64,
            );
            args.push("-g".into());
            args.push(format!("{x},{y} {w}x{h}"));
        } else if let Some(did) = display_id {
            let trimmed = did.trim();
            if trimmed.is_empty()
                || trimmed.starts_with('-')
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            {
                return Err("invalid wlroots display identifier".into());
            }
            args.push("-o".into());
            args.push(trimmed.to_string());
        }
        args.push("-t".into());
        args.push(if use_jpeg { "jpeg" } else { "png" }.into());
        args.push("-".into());

        let env = self.wlroots_env();
        let bytes = self.runner.run("grim", &args, &env, CMD_TIMEOUT).await?;
        let img = image::load_from_memory(&bytes)
            .map_err(|e| format!("failed to decode captured wlroots frame: {e}"))?;
        Ok(CapturedFrame {
            mime_type: if use_jpeg { "image/jpeg" } else { "image/png" }.into(),
            width: img.width(),
            height: img.height(),
            data_base64: BASE64_STANDARD.encode(bytes),
            display_id: display_id.map(str::to_owned),
            window_id: window_id.map(str::to_owned),
        })
    }

    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String> {
        self.require_enabled("open")?;
        let validated = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.allowlist.validate(app_id, args)?
        };
        let pid = self.runner.spawn_allowlisted(&validated)?;
        Ok(json!({
            "launched": true,
            "pid": pid,
            "app_id": validated.app_id,
            "executable": validated.executable.to_string_lossy(),
        }))
    }

    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        let displays = if self.experimental_wlroots {
            self.list_displays().await.unwrap_or_default()
        } else {
            Vec::new()
        };
        let locked_window_id = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .locked_window_id
            .clone();
        Ok(DriverDiagnostics {
            platform: "linux".into(),
            driver_kind: self.driver_kind().into(),
            display_count: displays.len(),
            locked_window_id,
            held_modifiers: Vec::new(),
            permissions: json!({
                "experimental_wlroots": self.experimental_wlroots,
                "session_present": self.has_session(),
                "permitted_operations": if self.experimental_wlroots {
                    json!(["scroll", "copy_region", "screenshot", "open", "label"])
                } else {
                    json!([])
                },
                "restricted_operations": [
                    "mouse_move", "mouse_click", "mouse_drag", "type_text", "key_press", "key_combo"
                ],
            }),
            notes: vec![format!(
                "Experimental {} backend (local-only subset; fail-closed unless experimental_wlroots=true)",
                self.driver_kind()
            )],
        })
    }
}

#[cfg(test)]
#[path = "driver_wlroots_experimental_tests.rs"]
mod tests;
