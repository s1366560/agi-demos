//! macOS native desktop driver (`#[cfg(target_os = "macos")]`).
//!
//! Invokes fixed macOS system binaries with `env_clear()` and allowlisted
//! session environment variables; zero shell execution and zero OS keychain deps.

use std::path::Path;
use std::process::Stdio;
use std::sync::Mutex as StdMutex;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    build_clean_command, spawn_allowlisted_app, AppLaunchAllowlist, CapturedFrame, CursorPoint,
    DesktopControlNode, DesktopNativeDriver, DisplayInfo, DriverCapabilities, DriverDiagnostics,
    ForegroundWindowIdentity, HardwareActivityCounters, WindowInfo, WindowLockState,
};

const PBCOPY_BIN: &str = "/usr/bin/pbcopy";
const PBPASTE_BIN: &str = "/usr/bin/pbpaste";
const SCREENCAPTURE_BIN: &str = "/usr/sbin/screencapture";

struct MacOsState {
    locked_window_id: Option<String>,
    held_modifiers: Vec<String>,
    last_cursor: CursorPoint,
    last_marker: Option<(String, String)>,
    allowlist: AppLaunchAllowlist,
}

/// macOS native desktop driver behind [`DesktopNativeDriver`].
pub struct MacOsDesktopDriver {
    state: StdMutex<MacOsState>,
}

impl Default for MacOsDesktopDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl MacOsDesktopDriver {
    pub fn new() -> Self {
        Self {
            state: StdMutex::new(MacOsState {
                locked_window_id: None,
                held_modifiers: Vec::new(),
                last_cursor: CursorPoint::default(),
                last_marker: None,
                allowlist: AppLaunchAllowlist::default_platform(),
            }),
        }
    }

    pub fn with_allowlist(allowlist: AppLaunchAllowlist) -> Self {
        Self {
            state: StdMutex::new(MacOsState {
                locked_window_id: None,
                held_modifiers: Vec::new(),
                last_cursor: CursorPoint::default(),
                last_marker: None,
                allowlist,
            }),
        }
    }
}

#[async_trait]
impl DesktopNativeDriver for MacOsDesktopDriver {
    fn platform(&self) -> &'static str {
        "macos"
    }

    fn driver_kind(&self) -> &'static str {
        "macos"
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("mouse_move coordinates must be finite".into());
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_cursor = CursorPoint { x, y };
        Err("macOS CGEvent mouse synthesis requires Accessibility helper".into())
    }

    async fn mouse_click(
        &self,
        _x: f64,
        _y: f64,
        _button: DesktopMouseButton,
        _clicks: u8,
        _modifiers: &[String],
    ) -> Result<(), String> {
        Err("macOS CGEvent mouse click requires Accessibility helper".into())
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
        Err("macOS CGEvent mouse drag requires Accessibility helper".into())
    }

    async fn mouse_scroll(
        &self,
        _x: f64,
        _y: f64,
        _delta_x: f64,
        _delta_y: f64,
    ) -> Result<(), String> {
        Err("macOS CGEvent mouse scroll requires Accessibility helper".into())
    }

    async fn type_text(&self, _text: &str) -> Result<(), String> {
        Err("macOS CGEvent keyboard synthesis requires Accessibility helper".into())
    }

    async fn key_press(&self, _key: &str, _modifiers: &[String]) -> Result<(), String> {
        Err("macOS CGEvent key press requires Accessibility helper".into())
    }

    async fn key_combo(&self, _keys: &[String]) -> Result<(), String> {
        Err("macOS CGEvent key combo requires Accessibility helper".into())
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
        let path = Path::new(PBPASTE_BIN);
        if !path.is_file() {
            return Err("pbpaste unavailable".into());
        }
        let output = build_clean_command(path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("failed to execute pbpaste: {e}"))?;
        let text = String::from_utf8_lossy(&output.stdout).to_string();
        let ownership_marker = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_marker
                .as_ref()
                .filter(|(saved_text, _)| saved_text == &text)
                .map(|(_, marker)| marker.clone())
        };
        Ok(ClipboardSnapshot {
            text: (!text.is_empty()).then_some(text),
            ownership_marker,
        })
    }

    async fn clipboard_write_with_marker(
        &self,
        text: &str,
        marker: Option<&str>,
    ) -> Result<(), String> {
        let path = Path::new(PBCOPY_BIN);
        if !path.is_file() {
            return Err("pbcopy unavailable".into());
        }
        let mut child = build_clean_command(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("failed to spawn pbcopy: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .await
                .map_err(|e| format!("failed writing pbcopy stdin: {e}"))?;
        }
        let status = child
            .wait()
            .await
            .map_err(|e| format!("failed waiting on pbcopy: {e}"))?;
        if !status.success() {
            return Err("pbcopy exited with failure".into());
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_marker = marker.map(|m| (text.to_string(), m.to_string()));
        Ok(())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        self.clipboard_write_with_marker("", None).await
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        Ok(DriverCapabilities {
            platform: "macos".into(),
            driver_kind: "macos".into(),
            input_available: false,
            accessibility_available: false,
            capture_available: Path::new(SCREENCAPTURE_BIN).is_file(),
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
        Err("macOS foreground identity requires Accessibility helper".into())
    }

    async fn direct_invoke(
        &self,
        _control_id: &str,
        _action: &str,
        _window_id: Option<&str>,
        _value: Option<Value>,
    ) -> Result<Value, String> {
        Err("macOS AX direct invoke requires Accessibility helper".into())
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
        let path = Path::new(SCREENCAPTURE_BIN);
        if !path.is_file() {
            return Err("screencapture unavailable".into());
        }
        let use_jpeg = matches!(
            format.map(str::to_ascii_lowercase).as_deref(),
            Some("jpeg" | "jpg")
        );
        let ext = if use_jpeg { "jpg" } else { "png" };
        let tmp = std::env::temp_dir().join(format!("agistack-cap-{}.{ext}", uuid::Uuid::new_v4()));
        let tmp_str = tmp.to_string_lossy().to_string();
        let status = build_clean_command(path)
            .args(["-x", "-t", ext, &tmp_str])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .map_err(|e| format!("failed to run screencapture: {e}"))?;
        let bytes = tokio::fs::read(&tmp).await;
        let _ = tokio::fs::remove_file(&tmp).await;
        if !status.success() {
            return Err("screencapture failed".into());
        }
        let bytes = bytes.map_err(|e| format!("failed reading capture output: {e}"))?;
        let img = image::load_from_memory(&bytes)
            .map_err(|e| format!("failed decoding macOS capture frame: {e}"))?;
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
            platform: "macos".into(),
            driver_kind: "macos".into(),
            display_count: 0,
            locked_window_id,
            held_modifiers,
            permissions: json!({
                "screencapture": Path::new(SCREENCAPTURE_BIN).is_file(),
                "pbcopy": Path::new(PBCOPY_BIN).is_file(),
                "pbpaste": Path::new(PBPASTE_BIN).is_file(),
            }),
            notes: vec!["macOS native driver (env_clear, zero shell, zero keychain)".into()],
        })
    }
}
