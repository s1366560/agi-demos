//! Deterministic test double implementing [`DesktopNativeDriver`].
//!
//! Records every action, simulates human cursor hand-delta, hardware click/key
//! takeover counters, focus drift, concurrent user clipboard mutations, and
//! held modifier states with zero OS dependencies.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex as StdMutex};

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::{json, Value};

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    filter_password_controls, AppLaunchAllowlist, CapturedFrame, ControlBounds, CursorPoint,
    DesktopControlNode, DesktopNativeDriver, DisplayInfo, DriverCapabilities, DriverDiagnostics,
    ForegroundWindowIdentity, HardwareActivityCounters, WindowInfo, WindowLockState,
};

#[derive(Debug, Clone, PartialEq)]
pub enum FakeDesktopAction {
    MouseMove {
        x: f64,
        y: f64,
    },
    MouseClick {
        x: f64,
        y: f64,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: Vec<String>,
    },
    MouseDrag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        button: DesktopMouseButton,
    },
    MouseScroll {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    TypeText {
        text: String,
    },
    KeyPress {
        key: String,
        modifiers: Vec<String>,
    },
    KeyCombo {
        keys: Vec<String>,
    },
    ReleaseAllModifiers,
    ClipboardWrite {
        text: String,
        marker: Option<String>,
    },
    ClipboardClear,
    DirectInvoke {
        control_id: String,
        action: String,
    },
    WindowLock {
        window_id: Option<String>,
    },
    LaunchApp {
        app_id: String,
        executable: String,
        args: Vec<String>,
    },
}

pub type InputActionHook = Arc<dyn Fn(&FakeDesktopAction, &FakeDesktopDriver) + Send + Sync>;

struct FakeState {
    counters: HardwareActivityCounters,
    held_modifiers: Vec<String>,
    clipboard: ClipboardSnapshot,
    foreground: ForegroundWindowIdentity,
    displays: Vec<DisplayInfo>,
    windows: Vec<WindowInfo>,
    active_controls: Vec<DesktopControlNode>,
    background_controls: HashMap<String, Vec<DesktopControlNode>>,
    locked_window_id: Option<String>,
    capture_frame: CapturedFrame,
    allowlist: AppLaunchAllowlist,
    actions: Vec<FakeDesktopAction>,
    on_input_hook: Option<InputActionHook>,
}

/// Deterministic in-memory desktop driver for unit and integration tests.
pub struct FakeDesktopDriver {
    state: StdMutex<FakeState>,
}

impl Default for FakeDesktopDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDesktopDriver {
    pub fn new() -> Self {
        let default_display = DisplayInfo {
            id: "display-1".into(),
            name: "Primary Fake Display".into(),
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            scale_factor: 1.0,
            primary: true,
        };
        let default_window = WindowInfo {
            id: "win-1".into(),
            title: "Demo Window".into(),
            app_id: "demo.app".into(),
            pid: 4242,
            bounds: ControlBounds {
                x: 0.0,
                y: 0.0,
                width: 1280.0,
                height: 720.0,
            },
            minimized: false,
            display_id: Some("display-1".into()),
        };
        Self {
            state: StdMutex::new(FakeState {
                counters: HardwareActivityCounters::default(),
                held_modifiers: Vec::new(),
                clipboard: ClipboardSnapshot::default(),
                foreground: ForegroundWindowIdentity::new("win-1", "demo.app", "Demo Window", 4242),
                displays: vec![default_display],
                windows: vec![default_window],
                active_controls: Vec::new(),
                background_controls: HashMap::new(),
                locked_window_id: None,
                capture_frame: synthetic_png_frame(64, 64),
                allowlist: AppLaunchAllowlist::default_platform(),
                actions: Vec::new(),
                on_input_hook: None,
            }),
        }
    }

    pub fn set_cursor(&self, x: f64, y: f64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.counters.cursor = CursorPoint { x, y };
    }

    pub fn current_cursor(&self) -> CursorPoint {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .counters
            .cursor
    }

    pub fn simulate_human_cursor_delta(&self, dx: f64, dy: f64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.counters.cursor.x += dx;
        st.counters.cursor.y += dy;
    }

    pub fn simulate_human_click(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.counters.mouse_events = st.counters.mouse_events.saturating_add(1);
    }

    pub fn simulate_human_keypress(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.counters.key_events = st.counters.key_events.saturating_add(1);
    }

    pub fn hold_modifier(&self, modifier: impl Into<String>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let modifier = modifier.into();
        if !st.held_modifiers.contains(&modifier) {
            st.held_modifiers.push(modifier);
        }
    }

    pub fn held_modifiers(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .held_modifiers
            .clone()
    }

    pub fn set_on_input_hook(&self, hook: Option<InputActionHook>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.on_input_hook = hook;
    }

    pub fn set_clipboard_text(&self, text: Option<&str>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.clipboard = ClipboardSnapshot {
            text: text.map(str::to_owned),
            ownership_marker: None,
        };
    }

    pub fn simulate_user_clipboard_copy(&self, text: &str) {
        self.set_clipboard_text(Some(text));
    }

    pub fn clipboard_snapshot(&self) -> ClipboardSnapshot {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clipboard
            .clone()
    }

    pub fn set_foreground_identity(&self, window_id: &str, app_id: &str, title: &str, pid: u32) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.foreground = ForegroundWindowIdentity::new(window_id, app_id, title, pid);
    }

    pub fn simulate_focus_drift(&self, window_id: &str, app_id: &str, title: &str, pid: u32) {
        self.set_foreground_identity(window_id, app_id, title, pid);
    }

    pub fn set_controls(&self, active: Vec<DesktopControlNode>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.active_controls = active;
    }

    pub fn set_background_controls(&self, window_id: &str, controls: Vec<DesktopControlNode>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.background_controls
            .insert(window_id.to_string(), controls);
    }

    pub fn set_displays(&self, displays: Vec<DisplayInfo>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.displays = displays;
    }

    pub fn set_windows(&self, windows: Vec<WindowInfo>) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.windows = windows;
    }

    pub fn set_capture_frame(&self, frame: CapturedFrame) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.capture_frame = frame;
    }

    pub fn set_allowlist(&self, allowlist: AppLaunchAllowlist) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.allowlist = allowlist;
    }

    pub fn recorded_actions(&self) -> Vec<FakeDesktopAction> {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .actions
            .clone()
    }

    pub fn clear_actions(&self) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .actions
            .clear();
    }

    fn record_and_fire_hook(&self, action: FakeDesktopAction) {
        let hook = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.actions.push(action.clone());
            st.on_input_hook.clone()
        };
        if let Some(hook) = hook {
            hook(&action, self);
        }
    }
}

fn synthetic_png_frame(width: u32, height: u32) -> CapturedFrame {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]);
    }
    let mut buf = Cursor::new(Vec::new());
    let _ = img.write_to(&mut buf, ImageFormat::Png);
    CapturedFrame {
        mime_type: "image/png".into(),
        width,
        height,
        data_base64: BASE64_STANDARD.encode(buf.into_inner()),
        display_id: Some("display-1".into()),
        window_id: Some("win-1".into()),
    }
}

#[async_trait]
impl DesktopNativeDriver for FakeDesktopDriver {
    fn platform(&self) -> &'static str {
        "fake"
    }

    fn driver_kind(&self) -> &'static str {
        "fake"
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.counters.cursor = CursorPoint { x, y };
        }
        self.record_and_fire_hook(FakeDesktopAction::MouseMove { x, y });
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
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.counters.cursor = CursorPoint { x, y };
            for m in modifiers {
                if !st.held_modifiers.contains(m) {
                    st.held_modifiers.push(m.clone());
                }
            }
        }
        self.record_and_fire_hook(FakeDesktopAction::MouseClick {
            x,
            y,
            button,
            clicks,
            modifiers: modifiers.to_vec(),
        });
        Ok(())
    }

    async fn mouse_click_in_place(
        &self,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        let cursor = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for m in modifiers {
                if !st.held_modifiers.contains(m) {
                    st.held_modifiers.push(m.clone());
                }
            }
            st.counters.cursor
        };
        self.record_and_fire_hook(FakeDesktopAction::MouseClick {
            x: cursor.x,
            y: cursor.y,
            button,
            clicks,
            modifiers: modifiers.to_vec(),
        });
        Ok(())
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
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.counters.cursor = CursorPoint { x: to_x, y: to_y };
        }
        self.record_and_fire_hook(FakeDesktopAction::MouseDrag {
            from_x,
            from_y,
            to_x,
            to_y,
            button,
        });
        Ok(())
    }

    async fn mouse_scroll(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.counters.cursor = CursorPoint { x, y };
        }
        self.record_and_fire_hook(FakeDesktopAction::MouseScroll {
            x,
            y,
            delta_x,
            delta_y,
        });
        Ok(())
    }

    async fn mouse_scroll_in_place(&self, delta_x: f64, delta_y: f64) -> Result<(), String> {
        let cursor = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .counters
            .cursor;
        self.record_and_fire_hook(FakeDesktopAction::MouseScroll {
            x: cursor.x,
            y: cursor.y,
            delta_x,
            delta_y,
        });
        Ok(())
    }

    async fn type_text(&self, text: &str) -> Result<(), String> {
        self.record_and_fire_hook(FakeDesktopAction::TypeText {
            text: text.to_string(),
        });
        Ok(())
    }

    async fn key_press(&self, key: &str, modifiers: &[String]) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            for m in modifiers {
                if !st.held_modifiers.contains(m) {
                    st.held_modifiers.push(m.clone());
                }
            }
        }
        self.record_and_fire_hook(FakeDesktopAction::KeyPress {
            key: key.to_string(),
            modifiers: modifiers.to_vec(),
        });
        Ok(())
    }

    async fn key_combo(&self, keys: &[String]) -> Result<(), String> {
        self.record_and_fire_hook(FakeDesktopAction::KeyCombo {
            keys: keys.to_vec(),
        });
        Ok(())
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.held_modifiers.clear();
        }
        self.record_and_fire_hook(FakeDesktopAction::ReleaseAllModifiers);
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .counters)
    }

    async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clipboard
            .clone())
    }

    async fn clipboard_write_with_marker(
        &self,
        text: &str,
        marker: Option<&str>,
    ) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.clipboard = ClipboardSnapshot {
                text: Some(text.to_string()),
                ownership_marker: marker.map(str::to_owned),
            };
        }
        self.record_and_fire_hook(FakeDesktopAction::ClipboardWrite {
            text: text.to_string(),
            marker: marker.map(str::to_owned),
        });
        Ok(())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.clipboard = ClipboardSnapshot::default();
        }
        self.record_and_fire_hook(FakeDesktopAction::ClipboardClear);
        Ok(())
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        Ok(DriverCapabilities {
            platform: "fake".into(),
            driver_kind: "fake".into(),
            input_available: true,
            accessibility_available: true,
            capture_available: true,
            window_lock_supported: true,
            app_launcher_supported: true,
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .displays
            .clone())
    }

    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        let windows = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .windows
            .clone();
        Ok(windows
            .into_iter()
            .filter(|w| include_minimized || !w.minimized)
            .collect())
    }

    async fn active_controls(
        &self,
        _window_id: Option<&str>,
        _max_depth: Option<u32>,
    ) -> Result<Vec<DesktopControlNode>, String> {
        let nodes = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_controls
            .clone();
        // Password nodes are stripped centrally at DesktopControlPort::inspect_call
        // after recording the `focused_is_password` boolean metadata flag.
        Ok(nodes)
    }

    async fn background_controls(
        &self,
        window_id: &str,
        _max_depth: Option<u32>,
    ) -> Result<Vec<DesktopControlNode>, String> {
        let nodes = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .background_controls
            .get(window_id)
            .cloned()
            .unwrap_or_default();
        Ok(filter_password_controls(nodes))
    }

    async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .foreground
            .clone())
    }

    async fn direct_invoke(
        &self,
        control_id: &str,
        action: &str,
        window_id: Option<&str>,
        value: Option<Value>,
    ) -> Result<Value, String> {
        self.record_and_fire_hook(FakeDesktopAction::DirectInvoke {
            control_id: control_id.to_string(),
            action: action.to_string(),
        });
        Ok(json!({
            "invoked": true,
            "control_id": control_id,
            "action": action,
            "window_id": window_id,
            "value": value,
        }))
    }

    async fn set_window_lock(&self, window_id: Option<&str>) -> Result<WindowLockState, String> {
        let locked_window_id = window_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.locked_window_id = locked_window_id.clone();
        }
        self.record_and_fire_hook(FakeDesktopAction::WindowLock {
            window_id: locked_window_id.clone(),
        });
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
        _format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        let mut frame = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .capture_frame
            .clone();
        if let Some(did) = display_id {
            frame.display_id = Some(did.to_string());
        }
        if let Some(wid) = window_id {
            frame.window_id = Some(wid.to_string());
        }
        Ok(frame)
    }

    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String> {
        let validated = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.allowlist.validate(app_id, args)?
        };
        let executable = validated.executable.to_string_lossy().to_string();
        self.record_and_fire_hook(FakeDesktopAction::LaunchApp {
            app_id: validated.app_id.clone(),
            executable: executable.clone(),
            args: validated.args.clone(),
        });
        Ok(json!({
            "launched": true,
            "app_id": validated.app_id,
            "executable": executable,
            "args": validated.args,
        }))
    }

    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        Ok(DriverDiagnostics {
            platform: "fake".into(),
            driver_kind: "fake".into(),
            display_count: st.displays.len(),
            locked_window_id: st.locked_window_id.clone(),
            held_modifiers: st.held_modifiers.clone(),
            permissions: json!({
                "accessibility": true,
                "screen": "granted",
                "microphone": "granted",
            }),
            notes: vec!["deterministic fake desktop driver".into()],
        })
    }
}
