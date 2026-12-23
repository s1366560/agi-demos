//! Linux Hyprland Wayland desktop driver.
//!
//! Invokes strictly allowlisted fixed binaries (`hyprctl`, `grim`, `wlrctl`,
//! `wtype`, `wl-copy`, `wl-paste`) with `env_clear()` and allowlisted Wayland
//! environment variables (`WAYLAND_DISPLAY`, `HYPRLAND_INSTANCE_SIGNATURE`,
//! `XDG_RUNTIME_DIR`, `PATH`). Zero shell execution.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    AppLaunchAllowlist, CapturedFrame, ControlBounds, CursorPoint, DesktopControlNode,
    DesktopNativeDriver, DisplayInfo, DriverCapabilities, DriverDiagnostics,
    ForegroundWindowIdentity, HardwareActivityCounters, WindowInfo, WindowLockState,
};
use crate::linux_detect::{
    correlate_clipboard_marker, EnvSnapshot, LinuxCommandRunner, SystemLinuxCommandRunner,
    HYPRLAND_ENV_ALLOWLIST, WAYLAND_CLIPBOARD_TEXT_MIME,
};

const CMD_TIMEOUT: Duration = Duration::from_secs(5);
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);

struct HyprlandState {
    locked_window_id: Option<String>,
    held_modifiers: Vec<String>,
    last_cursor: CursorPoint,
    clipboard_ownership: Option<(String, String)>,
    allowlist: AppLaunchAllowlist,
}

/// Linux Hyprland Wayland desktop driver.
pub struct HyprlandDriver {
    env: EnvSnapshot,
    runner: Arc<dyn LinuxCommandRunner>,
    state: StdMutex<HyprlandState>,
}

impl HyprlandDriver {
    pub fn new(env: EnvSnapshot) -> Self {
        Self::with_runner(env, Arc::new(SystemLinuxCommandRunner::new()))
    }

    pub fn with_runner(env: EnvSnapshot, runner: Arc<dyn LinuxCommandRunner>) -> Self {
        Self::with_runner_and_allowlist(env, runner, AppLaunchAllowlist::default_platform())
    }

    pub fn with_runner_and_allowlist(
        env: EnvSnapshot,
        runner: Arc<dyn LinuxCommandRunner>,
        allowlist: AppLaunchAllowlist,
    ) -> Self {
        Self {
            env,
            runner,
            state: StdMutex::new(HyprlandState {
                locked_window_id: None,
                held_modifiers: Vec::new(),
                last_cursor: CursorPoint::default(),
                clipboard_ownership: None,
                allowlist,
            }),
        }
    }

    fn wayland_env(&self) -> Vec<(String, String)> {
        self.env.allowlisted_env(HYPRLAND_ENV_ALLOWLIST)
    }

    fn has_session(&self) -> bool {
        self.env
            .hyprland_instance_signature
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || self
                .env
                .wayland_display
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    async fn run_cmd(
        &self,
        bin: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let env = self.wayland_env();
        let owned_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.runner.run(bin, &owned_args, &env, timeout).await
    }

    async fn run_cmd_stdin(
        &self,
        bin: &str,
        args: &[&str],
        stdin: &[u8],
        timeout: Duration,
    ) -> Result<(), String> {
        let env = self.wayland_env();
        let owned_args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
        self.runner
            .run_with_stdin(bin, &owned_args, stdin, &env, timeout)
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

    fn wlrctl_button(button: DesktopMouseButton) -> &'static str {
        match button {
            DesktopMouseButton::Left => "left",
            DesktopMouseButton::Middle => "middle",
            DesktopMouseButton::Right => "right",
        }
    }

    fn sanitize_wtype_modifier(token: &str) -> Result<&'static str, String> {
        match token.trim().to_ascii_lowercase().as_str() {
            "shift" | "shift_l" | "shift_r" => Ok("shift"),
            "ctrl" | "control" | "control_l" | "control_r" => Ok("ctrl"),
            "alt" | "option" | "alt_l" | "alt_r" => Ok("alt"),
            "meta" | "super" | "command" | "cmd" | "logo" | "super_l" | "super_r" => Ok("logo"),
            _ => Err(format!("unsupported Hyprland modifier '{token}'")),
        }
    }

    fn sanitize_wtype_key(token: &str) -> Result<String, String> {
        let trimmed = token.trim();
        if trimmed.is_empty()
            || trimmed.len() > 32
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(format!("invalid key token '{token}'"));
        }
        let mapped = match trimmed.to_ascii_lowercase().as_str() {
            "enter" | "return" => "Return",
            "esc" | "escape" => "Escape",
            "space" => "space",
            "tab" => "Tab",
            "backspace" => "BackSpace",
            "delete" | "del" => "Delete",
            "insert" => "Insert",
            "up" => "Up",
            "down" => "Down",
            "left" => "Left",
            "right" => "Right",
            "home" => "Home",
            "end" => "End",
            "pageup" | "page_up" => "Prior",
            "pagedown" | "page_down" => "Next",
            _ => trimmed,
        };
        Ok(mapped.to_string())
    }
}

#[async_trait]
impl DesktopNativeDriver for HyprlandDriver {
    fn platform(&self) -> &'static str {
        "linux"
    }

    fn driver_kind(&self) -> &'static str {
        "hyprland"
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("mouse_move coordinates must be finite".into());
        }
        let xs = (x.round() as i64).to_string();
        let ys = (y.round() as i64).to_string();
        self.run_cmd(
            "hyprctl",
            &["--", "dispatch", "movecursor", &xs, &ys],
            CMD_TIMEOUT,
        )
        .await?;
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_cursor = CursorPoint { x, y };
        Ok(())
    }

    async fn mouse_click(
        &self,
        x: f64,
        y: f64,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        if !modifiers.is_empty() {
            return Err(
                "modified pointer clicks are not supported on Hyprland via separate wtype/wlrctl processes"
                    .into(),
            );
        }
        self.mouse_move(x, y).await?;
        self.mouse_click_in_place(button, clicks, modifiers).await
    }

    async fn mouse_click_in_place(
        &self,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        // Wayland destroys wtype's virtual keyboard as soon as wtype exits, so
        // splitting modifier press/release across separate processes would
        // silently execute an unmodified click. Fail closed instead.
        if !modifiers.is_empty() {
            return Err(
                "modified pointer clicks are not supported on Hyprland via separate wtype/wlrctl processes"
                    .into(),
            );
        }

        let btn = Self::wlrctl_button(button);
        let repeat = clicks.clamp(1, 3);
        for _ in 0..repeat {
            self.run_cmd("wlrctl", &["pointer", "click", btn], CMD_TIMEOUT)
                .await?;
        }
        Ok(())
    }

    async fn mouse_drag(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        _button: DesktopMouseButton,
        _duration_ms: Option<u64>,
    ) -> Result<(), String> {
        if !from_x.is_finite() || !from_y.is_finite() || !to_x.is_finite() || !to_y.is_finite() {
            return Err("mouse_drag coordinates must be finite".into());
        }
        Err("Hyprland wlrctl driver does not support sustained pointer drag".into())
    }

    async fn mouse_scroll(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err("scroll deltas must be finite".into());
        }
        self.mouse_move(x, y).await?;
        self.mouse_scroll_in_place(delta_x, delta_y).await
    }

    async fn mouse_scroll_in_place(&self, delta_x: f64, delta_y: f64) -> Result<(), String> {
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

    async fn type_text(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        self.run_cmd("wtype", &["--", text], CMD_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn key_press(&self, key: &str, modifiers: &[String]) -> Result<(), String> {
        let mapped_mods = modifiers
            .iter()
            .map(|m| Self::sanitize_wtype_modifier(m))
            .collect::<Result<Vec<_>, _>>()?;
        let mapped_key = Self::sanitize_wtype_key(key)?;
        let mut args: Vec<String> = Vec::with_capacity(mapped_mods.len() * 4 + 2);
        for &m in &mapped_mods {
            args.push("-M".into());
            args.push(m.into());
        }
        args.push("-k".into());
        args.push(mapped_key);
        for &m in mapped_mods.iter().rev() {
            args.push("-m".into());
            args.push(m.into());
        }
        let env = self.wayland_env();
        self.runner
            .run("wtype", &args, &env, CMD_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn key_combo(&self, keys: &[String]) -> Result<(), String> {
        if keys.is_empty() {
            return Err("key_combo requires at least one key".into());
        }
        let mut mods: Vec<&'static str> = Vec::new();
        let mut regular: Vec<String> = Vec::new();
        for key in keys {
            if let Ok(m) = Self::sanitize_wtype_modifier(key) {
                mods.push(m);
            } else {
                regular.push(Self::sanitize_wtype_key(key)?);
            }
        }
        let mut args: Vec<String> = Vec::new();
        for &m in &mods {
            args.push("-M".into());
            args.push(m.into());
        }
        for k in &regular {
            args.push("-k".into());
            args.push(k.clone());
        }
        for &m in mods.iter().rev() {
            args.push("-m".into());
            args.push(m.into());
        }
        let env = self.wayland_env();
        self.runner
            .run("wtype", &args, &env, CMD_TIMEOUT)
            .await
            .map(|_| ())
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        let to_release = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut mods = std::mem::take(&mut st.held_modifiers);
            for default_mod in ["shift", "ctrl", "alt", "logo"] {
                if !mods.iter().any(|m| m == default_mod) {
                    mods.push(default_mod.to_string());
                }
            }
            mods
        };
        if self.has_session() && self.runner.binary_available("wtype") {
            let mut args: Vec<String> = Vec::with_capacity(to_release.len() * 2);
            for m in &to_release {
                args.push("-m".into());
                args.push(m.clone());
            }
            let env = self.wayland_env();
            let _ = self.runner.run("wtype", &args, &env, CMD_TIMEOUT).await;
        }
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        if self.has_session() && self.runner.binary_available("hyprctl") {
            if let Ok(raw) = self
                .run_cmd("hyprctl", &["-j", "cursorpos"], CMD_TIMEOUT)
                .await
            {
                if let Ok(val) = serde_json::from_slice::<Value>(&raw) {
                    if let (Some(cx), Some(cy)) = (
                        val.get("x").and_then(Value::as_f64),
                        val.get("y").and_then(Value::as_f64),
                    ) {
                        if cx.is_finite() && cy.is_finite() {
                            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.last_cursor = CursorPoint { x: cx, y: cy };
                        }
                    }
                }
            }
        }
        let cursor = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_cursor;
        Ok(HardwareActivityCounters {
            mouse_events: 0,
            key_events: 0,
            cursor,
        })
    }

    async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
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
        self.record_clipboard_ownership("", None);
        self.run_cmd_stdin("wl-copy", &["--clear"], b"", CLIPBOARD_TIMEOUT)
            .await
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        let session = self.has_session();
        let has_hyprctl = self.runner.binary_available("hyprctl");
        let has_input =
            self.runner.binary_available("wlrctl") || self.runner.binary_available("wtype");
        Ok(DriverCapabilities {
            platform: "linux".into(),
            driver_kind: "hyprland".into(),
            input_available: session && has_hyprctl && has_input,
            accessibility_available: false,
            capture_available: session && self.runner.binary_available("grim"),
            window_lock_supported: true,
            app_launcher_supported: true,
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        if !self.has_session() || !self.runner.binary_available("hyprctl") {
            return Ok(Vec::new());
        }
        let raw = self
            .run_cmd("hyprctl", &["-j", "monitors"], CMD_TIMEOUT)
            .await?;
        let parsed: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid hyprctl monitors JSON: {e}"))?;
        let Some(arr) = parsed.as_array() else {
            return Ok(Vec::new());
        };
        let mut displays = Vec::with_capacity(arr.len());
        for m in arr {
            let name = m
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            displays.push(DisplayInfo {
                id: name.clone(),
                name,
                x: m.get("x").and_then(Value::as_i64).unwrap_or(0) as i32,
                y: m.get("y").and_then(Value::as_i64).unwrap_or(0) as i32,
                width: m.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
                height: m.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
                scale_factor: m.get("scale").and_then(Value::as_f64).unwrap_or(1.0),
                primary: m.get("focused").and_then(Value::as_bool).unwrap_or(false),
            });
        }
        if !displays.is_empty() && !displays.iter().any(|d| d.primary) {
            displays[0].primary = true;
        }
        Ok(displays)
    }

    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        if !self.has_session() || !self.runner.binary_available("hyprctl") {
            return Ok(Vec::new());
        }
        let raw = self
            .run_cmd("hyprctl", &["-j", "clients"], CMD_TIMEOUT)
            .await?;
        let parsed: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid hyprctl clients JSON: {e}"))?;
        let Some(arr) = parsed.as_array() else {
            return Ok(Vec::new());
        };
        let mut windows = Vec::with_capacity(arr.len());
        for c in arr {
            let mapped = c.get("mapped").and_then(Value::as_bool).unwrap_or(true);
            let hidden = c.get("hidden").and_then(Value::as_bool).unwrap_or(false);
            let minimized = !mapped || hidden;
            if !include_minimized && minimized {
                continue;
            }
            let id = c
                .get("address")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if id.is_empty() {
                continue;
            }
            let at = c.get("at").and_then(Value::as_array);
            let size = c.get("size").and_then(Value::as_array);
            let x = at
                .and_then(|a| a.first())
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let y = at
                .and_then(|a| a.get(1))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let width = size
                .and_then(|a| a.first())
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let height = size
                .and_then(|a| a.get(1))
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            windows.push(WindowInfo {
                id,
                title: c
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .into(),
                app_id: c
                    .get("class")
                    .and_then(Value::as_str)
                    .unwrap_or("hyprland.window")
                    .into(),
                pid: c.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32,
                bounds: ControlBounds {
                    x,
                    y,
                    width,
                    height,
                },
                minimized,
                display_id: c
                    .get("monitor")
                    .and_then(Value::as_i64)
                    .map(|m| m.to_string()),
            });
        }
        Ok(windows)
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
        if !self.has_session() || !self.runner.binary_available("hyprctl") {
            return Err("Hyprland session or hyprctl unavailable".into());
        }
        let raw = self
            .run_cmd("hyprctl", &["-j", "activewindow"], CMD_TIMEOUT)
            .await?;
        let val: Value = serde_json::from_slice(&raw)
            .map_err(|e| format!("invalid hyprctl activewindow JSON: {e}"))?;
        let id = val
            .get("address")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "no active Hyprland window".to_string())?;
        let app_id = val
            .get("class")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("hyprland.window");
        let title = val.get("title").and_then(Value::as_str).unwrap_or_default();
        let pid = val.get("pid").and_then(Value::as_u64).unwrap_or(0) as u32;
        Ok(ForegroundWindowIdentity::new(id, app_id, title, pid))
    }

    async fn direct_invoke(
        &self,
        control_id: &str,
        action: &str,
        _window_id: Option<&str>,
        _value: Option<Value>,
    ) -> Result<Value, String> {
        if action.eq_ignore_ascii_case("open") {
            if let Some(app_id) = control_id.strip_prefix("app:") {
                return self.launch_app(app_id, &[]).await;
            }
        }
        Err("AT-SPI direct control invoke is unavailable on this Hyprland host".into())
    }

    async fn set_window_lock(&self, window_id: Option<&str>) -> Result<WindowLockState, String> {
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
        if !self.has_session() || !self.runner.binary_available("grim") {
            return Err("Hyprland grim screen capture helper unavailable".into());
        }
        let use_jpeg = matches!(
            format.map(str::to_ascii_lowercase).as_deref(),
            Some("jpeg" | "jpg")
        );
        let mut args: Vec<String> = Vec::new();
        if let Some(wid) = window_id {
            let windows = self.list_windows(true).await?;
            let win = windows
                .into_iter()
                .find(|w| w.id == wid)
                .ok_or_else(|| format!("Hyprland window '{wid}' not found for capture"))?;
            let w = (win.bounds.width.round() as i64).max(1);
            let h = (win.bounds.height.round() as i64).max(1);
            let x = win.bounds.x.round() as i64;
            let y = win.bounds.y.round() as i64;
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
                return Err("invalid Hyprland display identifier".into());
            }
            args.push("-o".into());
            args.push(trimmed.to_string());
        }
        args.push("-t".into());
        args.push(if use_jpeg { "jpeg" } else { "png" }.into());
        args.push("-".into());

        let env = self.wayland_env();
        let bytes = self.runner.run("grim", &args, &env, CMD_TIMEOUT).await?;
        let img = image::load_from_memory(&bytes)
            .map_err(|e| format!("failed to decode captured Hyprland frame: {e}"))?;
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
        let displays = self.list_displays().await.unwrap_or_default();
        let (locked_window_id, held_modifiers) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.locked_window_id.clone(), st.held_modifiers.clone())
        };
        Ok(DriverDiagnostics {
            platform: "linux".into(),
            driver_kind: "hyprland".into(),
            display_count: displays.len(),
            locked_window_id,
            held_modifiers,
            permissions: json!({
                "hyprland_session": self.has_session(),
                "hyprctl": self.runner.binary_available("hyprctl"),
                "grim": self.runner.binary_available("grim"),
                "wlrctl": self.runner.binary_available("wlrctl"),
                "wtype": self.runner.binary_available("wtype"),
                "wl_copy": self.runner.binary_available("wl-copy"),
                "wl_paste": self.runner.binary_available("wl-paste"),
            }),
            notes: vec![
                "Linux Hyprland Wayland fixed-binary driver (env_clear, zero shell)".into(),
            ],
        })
    }
}

#[cfg(test)]
#[path = "driver_hyprland_tests.rs"]
mod tests;
