//! Linux X11 / Wayland native desktop driver.
//!
//! Strictly invokes fixed absolute executable paths with `env_clear()` and
//! allowlisted session environment variables — NEVER spawns `sh -c` or any shell.

use std::path::Path;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    spawn_allowlisted_app, AppLaunchAllowlist, CapturedFrame, ControlBounds, CursorPoint,
    DesktopControlNode, DesktopNativeDriver, DisplayInfo, DriverCapabilities, DriverDiagnostics,
    ForegroundWindowIdentity, HardwareActivityCounters, WindowInfo, WindowLockState,
};
use crate::process_guard::{run_clean_command_output, run_clean_command_with_stdin};

const XDOTOOL_BIN: &str = "/usr/bin/xdotool";
const XCLIP_BIN: &str = "/usr/bin/xclip";
const XRANDR_BIN: &str = "/usr/bin/xrandr";
const WMCTRL_BIN: &str = "/usr/bin/wmctrl";
const XPROP_BIN: &str = "/usr/bin/xprop";
const IMPORT_BIN: &str = "/usr/bin/import";
const CLIPBOARD_CMD_TIMEOUT: Duration = Duration::from_secs(2);

struct X11State {
    locked_window_id: Option<String>,
    held_modifiers: Vec<String>,
    held_buttons: Vec<String>,
    last_cursor: CursorPoint,
    /// `(written_text, uuid_ownership_marker)` for single-owner `xclip` correlation.
    clipboard_ownership: Option<(String, String)>,
    allowlist: AppLaunchAllowlist,
}

/// Linux native driver operating over X11 fixed-path utilities with `env_clear()`.
pub struct X11DesktopDriver {
    state: StdMutex<X11State>,
    #[cfg(test)]
    xdotool_bin_override: Option<std::path::PathBuf>,
}

impl Default for X11DesktopDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl X11DesktopDriver {
    pub fn new() -> Self {
        Self::with_allowlist(AppLaunchAllowlist::default_platform())
    }

    pub fn with_allowlist(allowlist: AppLaunchAllowlist) -> Self {
        Self {
            state: StdMutex::new(X11State {
                locked_window_id: None,
                held_modifiers: Vec::new(),
                held_buttons: Vec::new(),
                last_cursor: CursorPoint::default(),
                clipboard_ownership: None,
                allowlist,
            }),
            #[cfg(test)]
            xdotool_bin_override: None,
        }
    }

    #[cfg(test)]
    fn with_xdotool_override(path: std::path::PathBuf) -> Self {
        let mut drv = Self::new();
        drv.xdotool_bin_override = Some(path);
        drv
    }

    async fn run_xdotool(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        #[cfg(test)]
        if let Some(ref custom) = self.xdotool_bin_override {
            let bin = custom.to_string_lossy();
            return Self::run_fixed_tool(&bin, args).await;
        }
        Self::run_fixed_tool(XDOTOOL_BIN, args).await
    }

    fn can_run_xdotool(&self) -> bool {
        #[cfg(test)]
        if let Some(ref custom) = self.xdotool_bin_override {
            return custom.is_file();
        }
        Path::new(XDOTOOL_BIN).is_file() && Self::has_display()
    }

    fn has_display() -> bool {
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
    }

    async fn run_fixed_tool(bin: &str, args: &[&str]) -> Result<Vec<u8>, String> {
        let path = Path::new(bin);
        if !path.is_file() {
            return Err(format!("required desktop helper '{bin}' is not installed"));
        }
        let output = run_clean_command_output(path, args).await?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(format!("'{bin}' exited with error: {stderr}"));
        }
        Ok(output.stdout)
    }

    /// Writes `stdin_bytes` to a fixed-path tool with stdout/stderr redirected
    /// to `Stdio::null()` and bounded wait timeout so daemon-forking tools like
    /// `xclip -selection clipboard -i` never hang on inherited pipes.
    async fn run_fixed_tool_with_stdin(
        bin: &str,
        args: &[&str],
        stdin_bytes: &[u8],
    ) -> Result<(), String> {
        let path = Path::new(bin);
        if !path.is_file() {
            return Err(format!("required desktop helper '{bin}' is not installed"));
        }
        run_clean_command_with_stdin(path, args, stdin_bytes, CLIPBOARD_CMD_TIMEOUT).await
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

    fn set_button_held(&self, btn: &str, held: bool) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if held {
            if !st.held_buttons.iter().any(|b| b == btn) {
                st.held_buttons.push(btn.to_string());
            }
        } else {
            st.held_buttons.retain(|b| b != btn);
        }
    }

    fn x11_button(button: DesktopMouseButton) -> &'static str {
        match button {
            DesktopMouseButton::Left => "1",
            DesktopMouseButton::Middle => "2",
            DesktopMouseButton::Right => "3",
        }
    }

    fn sanitize_key_token(token: &str) -> Result<String, String> {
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
            "control" | "ctrl" => "Control_L",
            "shift" => "Shift_L",
            "alt" | "option" => "Alt_L",
            "meta" | "super" | "command" | "cmd" => "Super_L",
            "enter" | "return" => "Return",
            "esc" | "escape" => "Escape",
            "space" => "space",
            "tab" => "Tab",
            "backspace" => "BackSpace",
            _ => trimmed,
        };
        Ok(mapped.to_string())
    }
}

fn correlate_clipboard_marker(
    live_text: Option<&str>,
    ownership: Option<&(String, String)>,
) -> Option<String> {
    let (written_text, marker) = ownership?;
    if live_text == Some(written_text.as_str()) {
        Some(marker.clone())
    } else {
        None
    }
}

#[async_trait]
impl DesktopNativeDriver for X11DesktopDriver {
    fn platform(&self) -> &'static str {
        "linux"
    }

    fn driver_kind(&self) -> &'static str {
        "x11"
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("mouse_move coordinates must be finite".into());
        }
        let xs = (x.round() as i64).to_string();
        let ys = (y.round() as i64).to_string();
        self.run_xdotool(&["mousemove", "--sync", "--", &xs, &ys])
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
        self.mouse_move(x, y).await?;
        self.mouse_click_in_place(button, clicks, modifiers).await
    }

    async fn mouse_click_in_place(
        &self,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        let repeat = clicks.clamp(1, 3).to_string();
        let btn = Self::x11_button(button);
        let mapped_mods = modifiers
            .iter()
            .map(|m| Self::sanitize_key_token(m))
            .collect::<Result<Vec<_>, _>>()?;

        let mut pressed: Vec<String> = Vec::with_capacity(mapped_mods.len());
        for m in &mapped_mods {
            if let Err(err) = Self::run_fixed_tool(XDOTOOL_BIN, &["keydown", "--", m]).await {
                for held in pressed.iter().rev() {
                    let _ = Self::run_fixed_tool(XDOTOOL_BIN, &["keyup", "--", held]).await;
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.held_modifiers.retain(|existing| existing != held);
                }
                return Err(err);
            }
            {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.held_modifiers.contains(m) {
                    st.held_modifiers.push(m.clone());
                }
            }
            pressed.push(m.clone());
        }

        let click_res =
            Self::run_fixed_tool(XDOTOOL_BIN, &["click", "--repeat", &repeat, "--", btn]).await;
        for m in pressed.iter().rev() {
            let _ = Self::run_fixed_tool(XDOTOOL_BIN, &["keyup", "--", m]).await;
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.held_modifiers.retain(|existing| existing != m);
        }
        click_res.map(|_| ())
    }

    async fn mouse_drag(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        button: DesktopMouseButton,
        _duration_ms: Option<u64>,
    ) -> Result<(), String> {
        let btn = Self::x11_button(button);
        self.mouse_move(from_x, from_y).await?;
        self.set_button_held(btn, true);
        if let Err(err) = self.run_xdotool(&["mousedown", "--", btn]).await {
            self.set_button_held(btn, false);
            return Err(err);
        }
        let move_res = self.mouse_move(to_x, to_y).await;
        let up_res = self.run_xdotool(&["mouseup", "--", btn]).await;
        if up_res.is_ok() {
            self.set_button_held(btn, false);
        }
        move_res?;
        up_res.map(|_| ())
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
        if delta_y.abs() >= 0.5 {
            let btn = if delta_y > 0.0 { "5" } else { "4" };
            let steps = (delta_y.abs().round() as u32).clamp(1, 20).to_string();
            Self::run_fixed_tool(XDOTOOL_BIN, &["click", "--repeat", &steps, "--", btn]).await?;
        }
        if delta_x.abs() >= 0.5 {
            let btn = if delta_x > 0.0 { "7" } else { "6" };
            let steps = (delta_x.abs().round() as u32).clamp(1, 20).to_string();
            Self::run_fixed_tool(XDOTOOL_BIN, &["click", "--repeat", &steps, "--", btn]).await?;
        }
        Ok(())
    }

    async fn type_text(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        Self::run_fixed_tool(XDOTOOL_BIN, &["type", "--delay", "1", "--", text])
            .await
            .map(|_| ())
    }

    async fn key_press(&self, key: &str, modifiers: &[String]) -> Result<(), String> {
        let mut parts = Vec::with_capacity(modifiers.len() + 1);
        for m in modifiers {
            parts.push(Self::sanitize_key_token(m)?);
        }
        parts.push(Self::sanitize_key_token(key)?);
        let chord = parts.join("+");
        Self::run_fixed_tool(XDOTOOL_BIN, &["key", "--", &chord])
            .await
            .map(|_| ())
    }

    async fn key_combo(&self, keys: &[String]) -> Result<(), String> {
        if keys.is_empty() {
            return Err("key_combo requires at least one key".into());
        }
        let mapped = keys
            .iter()
            .map(|k| Self::sanitize_key_token(k))
            .collect::<Result<Vec<_>, _>>()?;
        let chord = mapped.join("+");
        Self::run_fixed_tool(XDOTOOL_BIN, &["key", "--", &chord])
            .await
            .map(|_| ())
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        let (buttons_to_release, mods_to_release) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let buttons = std::mem::take(&mut st.held_buttons);
            let mut mods = std::mem::take(&mut st.held_modifiers);
            for default_mod in ["Shift_L", "Control_L", "Alt_L", "Super_L"] {
                if !mods.iter().any(|m| m == default_mod) {
                    mods.push(default_mod.to_string());
                }
            }
            (buttons, mods)
        };
        if self.can_run_xdotool() {
            for btn in buttons_to_release.into_iter().rev() {
                let _ = self.run_xdotool(&["mouseup", "--", &btn]).await;
            }
            for modifier in mods_to_release {
                let _ = self.run_xdotool(&["keyup", "--", &modifier]).await;
            }
        }
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        if Path::new(XDOTOOL_BIN).is_file() && Self::has_display() {
            if let Ok(raw) =
                Self::run_fixed_tool(XDOTOOL_BIN, &["getmouselocation", "--shell"]).await
            {
                let text = String::from_utf8_lossy(&raw);
                let mut x = None;
                let mut y = None;
                for line in text.lines() {
                    if let Some(v) = line.strip_prefix("X=") {
                        x = v.trim().parse::<f64>().ok();
                    } else if let Some(v) = line.strip_prefix("Y=") {
                        y = v.trim().parse::<f64>().ok();
                    }
                }
                if let (Some(cx), Some(cy)) = (x, y) {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.last_cursor = CursorPoint { x: cx, y: cy };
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
        let text = tokio::time::timeout(
            CLIPBOARD_CMD_TIMEOUT,
            Self::run_fixed_tool(XCLIP_BIN, &["-selection", "clipboard", "-o"]),
        )
        .await
        .ok()
        .and_then(Result::ok)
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
        // Write plain UTF-8 clipboard payload once (a second xclip invocation would
        // evict the first selection owner and wipe out the pasted text).
        Self::run_fixed_tool_with_stdin(
            XCLIP_BIN,
            &["-selection", "clipboard", "-i"],
            text.as_bytes(),
        )
        .await?;
        self.record_clipboard_ownership(text, marker);
        Ok(())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        self.record_clipboard_ownership("", None);
        Self::run_fixed_tool_with_stdin(XCLIP_BIN, &["-selection", "clipboard", "-i"], b"").await
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        let has_display = Self::has_display();
        Ok(DriverCapabilities {
            platform: "linux".into(),
            driver_kind: "x11".into(),
            input_available: has_display && Path::new(XDOTOOL_BIN).is_file(),
            accessibility_available: false,
            capture_available: has_display && Path::new(IMPORT_BIN).is_file(),
            window_lock_supported: true,
            app_launcher_supported: true,
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        if !Self::has_display() || !Path::new(XRANDR_BIN).is_file() {
            return Ok(Vec::new());
        }
        let raw = Self::run_fixed_tool(XRANDR_BIN, &["--query"]).await?;
        let text = String::from_utf8_lossy(&raw);
        let mut displays = Vec::new();
        for line in text.lines() {
            if !line.contains(" connected") {
                continue;
            }
            let parts: Vec<&str> = line.split_whitespace().collect();
            let Some(name) = parts.first() else {
                continue;
            };
            let primary = parts.contains(&"primary");
            let geom = parts
                .iter()
                .find(|p| p.contains('x') && p.contains('+'))
                .copied();
            if let Some(geom) = geom {
                if let Some((w, h, x, y)) = parse_xrandr_geometry(geom) {
                    displays.push(DisplayInfo {
                        id: (*name).to_string(),
                        name: (*name).to_string(),
                        x,
                        y,
                        width: w,
                        height: h,
                        scale_factor: 1.0,
                        primary,
                    });
                }
            }
        }
        Ok(displays)
    }

    async fn list_windows(&self, _include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        if !Self::has_display() || !Path::new(WMCTRL_BIN).is_file() {
            return Ok(Vec::new());
        }
        let raw = Self::run_fixed_tool(WMCTRL_BIN, &["-lGp"]).await?;
        let text = String::from_utf8_lossy(&raw);
        let mut out = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 8 {
                continue;
            }
            let parse_f = |i: usize| parts[i].parse::<f64>().unwrap_or(0.0);
            out.push(WindowInfo {
                id: parts[0].to_string(),
                title: parts[8..].join(" "),
                app_id: parts[7].to_string(),
                pid: parts[2].parse::<u32>().unwrap_or(0),
                bounds: ControlBounds {
                    x: parse_f(3),
                    y: parse_f(4),
                    width: parse_f(5),
                    height: parse_f(6),
                },
                minimized: false,
                display_id: None,
            });
        }
        Ok(out)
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
        if !Self::has_display() || !Path::new(XDOTOOL_BIN).is_file() {
            return Err("X11 display or xdotool unavailable".into());
        }
        let win_id = String::from_utf8_lossy(
            &Self::run_fixed_tool(XDOTOOL_BIN, &["getactivewindow"]).await?,
        )
        .trim()
        .to_string();
        let pid = Self::run_fixed_tool(XDOTOOL_BIN, &["getwindowpid", "--", &win_id])
            .await
            .ok()
            .and_then(|b| String::from_utf8_lossy(&b).trim().parse::<u32>().ok())
            .unwrap_or(0);
        let title = Self::run_fixed_tool(XDOTOOL_BIN, &["getwindowname", "--", &win_id])
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).trim().to_string())
            .unwrap_or_default();
        let app_id = if Path::new(XPROP_BIN).is_file() {
            Self::run_fixed_tool(XPROP_BIN, &["-id", &win_id, "WM_CLASS"])
                .await
                .ok()
                .map(|b| String::from_utf8_lossy(&b).trim().to_string())
                .unwrap_or_else(|| "x11.window".into())
        } else {
            "x11.window".into()
        };
        Ok(ForegroundWindowIdentity::new(win_id, app_id, title, pid))
    }

    async fn direct_invoke(
        &self,
        _control_id: &str,
        _action: &str,
        _window_id: Option<&str>,
        _value: Option<Value>,
    ) -> Result<Value, String> {
        Err("AT-SPI direct control invoke is unavailable on this X11 host".into())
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
        let locked_window_id = {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .locked_window_id
                .clone()
        };
        let effective_window_id =
            resolve_x11_capture_window(locked_window_id.as_deref(), window_id)?;
        let args = build_x11_import_args(display_id, effective_window_id.as_deref(), format)?;

        if !Self::has_display() || !Path::new(IMPORT_BIN).is_file() {
            return Err("X11 screen capture helper unavailable".into());
        }
        let use_jpeg = matches!(
            format.map(str::to_ascii_lowercase).as_deref(),
            Some("jpeg" | "jpg")
        );
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let bytes = Self::run_fixed_tool(IMPORT_BIN, &arg_refs).await?;
        let img = image::load_from_memory(&bytes)
            .map_err(|e| format!("failed to decode captured X11 frame: {e}"))?;
        Ok(CapturedFrame {
            mime_type: if use_jpeg { "image/jpeg" } else { "image/png" }.into(),
            width: img.width(),
            height: img.height(),
            data_base64: BASE64_STANDARD.encode(bytes),
            display_id: display_id.map(str::to_owned),
            window_id: effective_window_id,
        })
    }

    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String> {
        let validated = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.allowlist.validate(app_id, args)?
        };
        let pid = spawn_allowlisted_app(&validated)?;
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
            driver_kind: "x11".into(),
            display_count: displays.len(),
            locked_window_id,
            held_modifiers,
            permissions: json!({
                "display_env": Self::has_display(),
                "xdotool": Path::new(XDOTOOL_BIN).is_file(),
                "xclip": Path::new(XCLIP_BIN).is_file(),
                "xrandr": Path::new(XRANDR_BIN).is_file(),
                "wmctrl": Path::new(WMCTRL_BIN).is_file(),
                "import": Path::new(IMPORT_BIN).is_file(),
            }),
            notes: vec!["Linux X11 fixed-path driver (env_clear, zero shell)".into()],
        })
    }
}

fn parse_xrandr_geometry(geom: &str) -> Option<(u32, u32, i32, i32)> {
    let (size, rest) = geom.split_once('+')?;
    let (w_str, h_str) = size.split_once('x')?;
    let (x_str, y_str) = rest.split_once('+')?;
    Some((
        w_str.parse().ok()?,
        h_str.parse().ok()?,
        x_str.parse().ok()?,
        y_str.parse().ok()?,
    ))
}

/// Resolves the effective capture window against any active window lock on X11.
pub fn resolve_x11_capture_window(
    locked_window_id: Option<&str>,
    requested_window_id: Option<&str>,
) -> Result<Option<String>, String> {
    let locked = locked_window_id.map(str::trim).filter(|s| !s.is_empty());
    let requested = match requested_window_id {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("invalid empty X11 window_id".into());
            }
            Some(trimmed)
        }
        None => None,
    };
    match (locked, requested) {
        (Some(lock_id), Some(req_id)) if req_id != lock_id => Err(format!(
            "window_lock_violation: requested X11 capture window '{req_id}' does not match locked window '{lock_id}'"
        )),
        (Some(lock_id), _) => Ok(Some(lock_id.to_owned())),
        (None, Some(req_id)) => Ok(Some(req_id.to_owned())),
        (None, None) => Ok(None),
    }
}

fn canonicalize_x11_window_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return None;
    }
    if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        if hex.is_empty() || hex.len() > 16 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let val = u64::from_str_radix(hex, 16).ok()?;
        return (val > 0).then(|| format!("0x{val:x}"));
    }
    if !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val = trimmed.parse::<u64>().ok()?;
    (val > 0).then(|| val.to_string())
}

/// Builds strict `/usr/bin/import` arguments honoring window and display scope.
///
/// - Positive numeric/hex X11 window IDs pass `-window <id>`.
/// - Non-numeric window IDs (e.g. `"root"`, Electron source IDs) and any
///   `display_id` without a window target fail closed so `DesktopControlPort`
///   delegates to the scoped Electron capture bridge instead of capturing `root`.
pub fn build_x11_import_args(
    display_id: Option<&str>,
    effective_window_id: Option<&str>,
    format: Option<&str>,
) -> Result<Vec<String>, String> {
    let use_jpeg = matches!(
        format.map(str::to_ascii_lowercase).as_deref(),
        Some("jpeg" | "jpg")
    );
    let out_arg = if use_jpeg { "jpeg:-" } else { "png:-" };

    if let Some(raw_wid) = effective_window_id {
        let Some(wid) = canonicalize_x11_window_id(raw_wid) else {
            return Err(
                "X11 native import requires numeric/hex window_id; delegate to scoped bridge"
                    .into(),
            );
        };
        return Ok(vec!["-window".into(), wid, out_arg.into()]);
    }

    if let Some(raw_did) = display_id {
        if raw_did.trim().is_empty() {
            return Err("invalid empty X11 display_id".into());
        }
        return Err(
            "X11 native import cannot scope capture to display_id without a window target; delegate to scoped bridge"
                .into(),
        );
    }

    Ok(vec!["-window".into(), "root".into(), out_arg.into()])
}

#[cfg(test)]
#[path = "driver_x11_tests.rs"]
mod tests;
