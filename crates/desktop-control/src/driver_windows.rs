//! Windows native desktop driver (`#[cfg(target_os = "windows")]`).
//!
//! Strictly avoids `cmd.exe` and PowerShell interpolation; launches only
//! fixed-path allowlisted binaries with `env_clear()`. Unwired Win32/UIA
//! primitives fail closed rather than simulating in-memory state.

use std::sync::Mutex as StdMutex;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    spawn_allowlisted_app, AppLaunchAllowlist, CapturedFrame, CursorPoint, DesktopControlNode,
    DesktopNativeDriver, DisplayInfo, DriverCapabilities, DriverDiagnostics,
    ForegroundWindowIdentity, HardwareActivityCounters, WindowInfo, WindowLockState,
};

struct WindowsState {
    locked_window_id: Option<String>,
    held_modifiers: Vec<String>,
    last_cursor: CursorPoint,
    allowlist: AppLaunchAllowlist,
}

/// Windows native desktop driver behind [`DesktopNativeDriver`].
pub struct WindowsDesktopDriver {
    state: StdMutex<WindowsState>,
}

impl Default for WindowsDesktopDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsDesktopDriver {
    pub fn new() -> Self {
        Self {
            state: StdMutex::new(WindowsState {
                locked_window_id: None,
                held_modifiers: Vec::new(),
                last_cursor: CursorPoint::default(),
                allowlist: AppLaunchAllowlist::default_platform(),
            }),
        }
    }

    pub fn with_allowlist(allowlist: AppLaunchAllowlist) -> Self {
        Self {
            state: StdMutex::new(WindowsState {
                locked_window_id: None,
                held_modifiers: Vec::new(),
                last_cursor: CursorPoint::default(),
                allowlist,
            }),
        }
    }
}

#[async_trait]
impl DesktopNativeDriver for WindowsDesktopDriver {
    fn platform(&self) -> &'static str {
        "windows"
    }

    fn driver_kind(&self) -> &'static str {
        "windows"
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("mouse_move coordinates must be finite".into());
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_cursor = CursorPoint { x, y };
        Err("Windows SendInput mouse synthesis requires native UIA helper".into())
    }

    async fn mouse_click(
        &self,
        _x: f64,
        _y: f64,
        _button: DesktopMouseButton,
        _clicks: u8,
        _modifiers: &[String],
    ) -> Result<(), String> {
        Err("Windows SendInput mouse click requires native UIA helper".into())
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
        Err("Windows SendInput mouse drag requires native UIA helper".into())
    }

    async fn mouse_scroll(
        &self,
        _x: f64,
        _y: f64,
        _delta_x: f64,
        _delta_y: f64,
    ) -> Result<(), String> {
        Err("Windows SendInput mouse scroll requires native UIA helper".into())
    }

    async fn type_text(&self, _text: &str) -> Result<(), String> {
        Err("Windows SendInput keyboard synthesis requires native UIA helper".into())
    }

    async fn key_press(&self, _key: &str, _modifiers: &[String]) -> Result<(), String> {
        Err("Windows SendInput key press requires native UIA helper".into())
    }

    async fn key_combo(&self, _keys: &[String]) -> Result<(), String> {
        Err("Windows SendInput key combo requires native UIA helper".into())
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.held_modifiers.clear();
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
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
        Err("Windows clipboard read requires native Win32 helper".into())
    }

    async fn clipboard_write_with_marker(
        &self,
        _text: &str,
        _marker: Option<&str>,
    ) -> Result<(), String> {
        Err("Windows clipboard write requires native Win32 helper".into())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        Err("Windows clipboard clear requires native Win32 helper".into())
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        Ok(DriverCapabilities {
            platform: "windows".into(),
            driver_kind: "windows".into(),
            input_available: false,
            accessibility_available: false,
            capture_available: false,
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
        Err("Windows foreground identity requires native UIA helper".into())
    }

    async fn direct_invoke(
        &self,
        _control_id: &str,
        _action: &str,
        _window_id: Option<&str>,
        _value: Option<Value>,
    ) -> Result<Value, String> {
        Err("Windows UIA direct invoke requires native UIA helper".into())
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
        _display_id: Option<&str>,
        _window_id: Option<&str>,
        _max_width: Option<u32>,
        _format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        Err("Windows native capture requires Electron bridge or UIA helper".into())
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
        let (locked_window_id, held_modifiers) = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            (st.locked_window_id.clone(), st.held_modifiers.clone())
        };
        Ok(DriverDiagnostics {
            platform: "windows".into(),
            driver_kind: "windows".into(),
            display_count: 0,
            locked_window_id,
            held_modifiers,
            permissions: json!({}),
            notes: vec!["Windows native driver (env_clear, zero cmd.exe/PowerShell)".into()],
        })
    }
}
