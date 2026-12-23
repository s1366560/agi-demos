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
        let locked_window_id = {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .locked_window_id
                .clone()
        };
        let effective_window_id =
            resolve_macos_capture_window(locked_window_id.as_deref(), window_id)?;

        let use_jpeg = matches!(
            format.map(str::to_ascii_lowercase).as_deref(),
            Some("jpeg" | "jpg")
        );
        let ext = if use_jpeg { "jpg" } else { "png" };
        let tmp = std::env::temp_dir().join(format!("agistack-cap-{}.{ext}", uuid::Uuid::new_v4()));
        let tmp_str = tmp.to_string_lossy().to_string();
        let args =
            build_screencapture_args(display_id, effective_window_id.as_deref(), format, &tmp_str)?;

        let path = Path::new(SCREENCAPTURE_BIN);
        if !path.is_file() {
            return Err("screencapture unavailable".into());
        }
        let status = build_clean_command(path)
            .args(&args)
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

/// Resolves the effective capture window against any active window lock on macOS.
pub fn resolve_macos_capture_window(
    locked_window_id: Option<&str>,
    requested_window_id: Option<&str>,
) -> Result<Option<String>, String> {
    let locked = locked_window_id.map(str::trim).filter(|s| !s.is_empty());
    let requested = match requested_window_id {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("invalid empty macOS window_id".into());
            }
            Some(trimmed)
        }
        None => None,
    };
    match (locked, requested) {
        (Some(lock_id), Some(req_id)) if req_id != lock_id => Err(format!(
            "window_lock_violation: requested macOS capture window '{req_id}' does not match locked window '{lock_id}'"
        )),
        (Some(lock_id), _) => Ok(Some(lock_id.to_owned())),
        (None, Some(req_id)) => Ok(Some(req_id.to_owned())),
        (None, None) => Ok(None),
    }
}

/// Builds strict `/usr/sbin/screencapture` arguments honoring requested window
/// and display restrictions.
///
/// - When `effective_window_id` is a positive ASCII decimal `CGWindowID`, uses
///   `-l <windowid>` (canonicalized without leading zeros, with `-o` to omit
///   drop-shadow chrome) so only that window is captured.
/// - When `effective_window_id` is non-numeric (e.g. an Electron source ID such
///   as `window:42:0`), fails closed so `DesktopControlPort::capture_frame_with_fallback`
///   delegates to the scoped Electron capture bridge rather than leaking an
///   unrestricted screen capture.
/// - When `display_id` is requested without a window target, fails closed so
///   the scoped Electron bridge resolves the display ID instead of silently
///   capturing the wrong display or entire desktop.
pub fn build_screencapture_args(
    display_id: Option<&str>,
    effective_window_id: Option<&str>,
    format: Option<&str>,
    output_path: &str,
) -> Result<Vec<String>, String> {
    let use_jpeg = matches!(
        format.map(str::to_ascii_lowercase).as_deref(),
        Some("jpeg" | "jpg")
    );
    let ext = if use_jpeg { "jpg" } else { "png" };

    if let Some(raw_wid) = effective_window_id {
        let trimmed = raw_wid.trim();
        let parsed_wid = (!trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()))
            .then(|| trimmed.parse::<u32>().ok())
            .flatten()
            .filter(|&n| n > 0);
        let Some(wid) = parsed_wid else {
            return Err(
                "macOS native screencapture requires numeric CGWindowID; delegate to scoped bridge"
                    .into(),
            );
        };
        return Ok(vec![
            "-x".into(),
            "-o".into(),
            "-l".into(),
            wid.to_string(),
            "-t".into(),
            ext.into(),
            output_path.into(),
        ]);
    }

    if let Some(raw_did) = display_id {
        if raw_did.trim().is_empty() {
            return Err("invalid empty macOS display_id".into());
        }
        return Err(
            "macOS native screencapture cannot resolve opaque display_id; delegate to scoped bridge"
                .into(),
        );
    }

    Ok(vec![
        "-x".into(),
        "-t".into(),
        ext.into(),
        output_path.into(),
    ])
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use agistack_runtime::{
        DesktopInspectRequest, DesktopLeaseScope, PrincipalContext, ScopedDesktopPort,
    };
    use serde_json::json;

    use super::*;
    use crate::arbiter::DesktopHardwareArbiter;
    use crate::bridge_client::FakeSurfaceBridge;
    use crate::consent::ConsentTokenRegistry;
    use crate::port::DesktopControlPort;

    #[test]
    fn numeric_window_id_uses_screencapture_dash_l() {
        let args =
            build_screencapture_args(Some("display-1"), Some("4242"), Some("png"), "/tmp/out.png")
                .expect("numeric CGWindowID should build -l args");
        assert_eq!(
            args,
            vec!["-x", "-o", "-l", "4242", "-t", "png", "/tmp/out.png"]
        );
        let canonical = build_screencapture_args(None, Some("0042"), Some("png"), "/tmp/out.png")
            .expect("leading-zero CGWindowID should canonicalize");
        assert_eq!(
            canonical,
            vec!["-x", "-o", "-l", "42", "-t", "png", "/tmp/out.png"]
        );
    }

    #[test]
    fn non_numeric_window_id_fails_closed_for_bridge_fallback() {
        for bad in ["window:42:0", "0", "-5", "123;rm", "", "   "] {
            let err = build_screencapture_args(None, Some(bad), Some("png"), "/tmp/out.png")
                .expect_err(&format!(
                    "window_id '{bad}' must not run unrestricted capture"
                ));
            assert!(err.contains("CGWindowID") || err.contains("bridge"));
        }
    }

    #[test]
    fn display_id_without_window_id_fails_closed_instead_of_unrestricted_capture() {
        let err = build_screencapture_args(Some("69733248"), None, Some("jpeg"), "/tmp/out.jpg")
            .expect_err("display_id must not be silently ignored");
        assert!(err.contains("display_id"));
    }

    #[test]
    fn unrestricted_capture_allowed_only_when_no_window_or_display_specified() {
        let args = build_screencapture_args(None, None, Some("jpeg"), "/tmp/out.jpg")
            .expect("unrestricted capture args");
        assert_eq!(args, vec!["-x", "-t", "jpg", "/tmp/out.jpg"]);
    }

    #[test]
    fn resolve_window_rejects_lock_mismatch_and_inherits_locked_window() {
        assert_eq!(
            resolve_macos_capture_window(Some("100"), None).unwrap(),
            Some("100".into())
        );
        let err = resolve_macos_capture_window(Some("100"), Some("200"))
            .expect_err("mismatched window must fail with window_lock_violation");
        assert!(err.contains("window_lock_violation"));
        let empty_err = resolve_macos_capture_window(None, Some("   "))
            .expect_err("whitespace-only window_id must fail closed");
        assert!(empty_err.contains("window_id"));
    }

    #[tokio::test]
    async fn port_delegates_non_numeric_window_and_display_capture_to_scoped_bridge() {
        let driver = Arc::new(MacOsDesktopDriver::new());
        driver.set_window_lock(Some("window:77:0")).await.unwrap();
        let bridge = Arc::new(FakeSurfaceBridge::new());
        bridge.set_handler(Arc::new(|method, _scope, params| {
            if method == "capture.frame" {
                assert_eq!(params["window_id"], "window:77:0");
                return Ok(json!({
                    "mime_type": "image/png",
                    "width": 16,
                    "height": 16,
                    "data_base64": "iVBORw0KGgo=",
                    "window_id": "window:77:0",
                }));
            }
            Ok(json!({ "ok": true }))
        }));
        let port = DesktopControlPort::new(
            Arc::new(DesktopHardwareArbiter::new()),
            Arc::new(ConsentTokenRegistry::new()),
            driver as Arc<dyn DesktopNativeDriver>,
            Arc::clone(&bridge) as Arc<dyn crate::bridge_client::SurfaceBridgeTransport>,
        );
        let scope = DesktopLeaseScope {
            plugin_id: "agistack.opensky".into(),
            generation: 1,
            lease_id: "lease-1".into(),
        };
        let resp = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                scope.clone(),
                DesktopInspectRequest::CaptureFrame {
                    display_id: None,
                    window_id: None,
                    max_width: None,
                    format: Some("png".into()),
                },
            )
            .await
            .expect("bridge fallback should succeed for locked non-numeric window");
        assert!(resp.ok);
        assert_eq!(resp.data["window_id"], "window:77:0");
        assert!(bridge
            .recorded_calls()
            .iter()
            .any(|c| c.method == "capture.frame"));

        // Mismatched window_id under lock MUST fail closed without reaching the bridge.
        let calls_before_mismatch = bridge.recorded_calls().len();
        let mismatch = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                scope.clone(),
                DesktopInspectRequest::CaptureFrame {
                    display_id: None,
                    window_id: Some("window:99:0".into()),
                    max_width: None,
                    format: Some("png".into()),
                },
            )
            .await
            .expect("inspect_call returns structured error response");
        assert!(!mismatch.ok);
        assert!(mismatch
            .error
            .as_deref()
            .unwrap_or("")
            .contains("window_lock_violation"));
        assert_eq!(bridge.recorded_calls().len(), calls_before_mismatch);

        // Release lock and request a specific display_id -> delegates to scoped bridge with display_id.
        let _ = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                scope.clone(),
                DesktopInspectRequest::WindowLock {
                    window_id: None,
                    release: true,
                },
            )
            .await
            .unwrap();
        bridge.set_handler(Arc::new(|method, _scope, params| {
            if method == "capture.frame" {
                assert_eq!(params["display_id"], "69733248");
                assert!(params["window_id"].is_null());
                return Ok(json!({
                    "mime_type": "image/png",
                    "width": 16,
                    "height": 16,
                    "data_base64": "iVBORw0KGgo=",
                    "display_id": "69733248",
                }));
            }
            Ok(json!({ "ok": true }))
        }));
        let disp_resp = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                scope,
                DesktopInspectRequest::CaptureFrame {
                    display_id: Some("69733248".into()),
                    window_id: None,
                    max_width: None,
                    format: Some("png".into()),
                },
            )
            .await
            .expect("display-scoped capture should delegate to scoped bridge");
        assert!(disp_resp.ok);
        assert_eq!(disp_resp.data["display_id"], "69733248");
    }
}
