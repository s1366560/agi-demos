//! Native OS desktop driver abstraction, cursor borrow math, password-field
//! exclusion, crop helper, and allowlisted zero-shell app launcher.

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Cursor;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use image::ImageFormat;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::clipboard::{ClipboardBackend, ClipboardSnapshot};

/// Strict environment variable allowlist passed to spawned desktop tools and apps.
/// Host credentials, IPC secrets, and API tokens are NEVER forwarded.
pub const ALLOWED_LAUNCH_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_TYPE",
    "DBUS_SESSION_BUS_ADDRESS",
    "XAUTHORITY",
    "SystemRoot",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "LOCALAPPDATA",
];

const FORBIDDEN_SHELL_BASENAMES: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "fish",
    "dash",
    "ash",
    "ksh",
    "csh",
    "tcsh",
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
    "pwsh.exe",
    "wscript",
    "wscript.exe",
    "cscript",
    "cscript.exe",
    "mshta",
    "mshta.exe",
    "osascript",
];

const PASSWORD_FIELD_ROLES: &[&str] = &[
    "axsecuretextfield",
    "securetextfield",
    "secure_text_field",
    "passwordtext",
    "password_text",
    "password",
    "passwordbox",
    "edit_password",
    "password_entry",
];

const MAX_LAUNCH_ARGS: usize = 32;
const MAX_LAUNCH_ARG_LEN: usize = 1024;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CursorPoint {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HardwareActivityCounters {
    pub mouse_events: u64,
    pub key_events: u64,
    pub cursor: CursorPoint,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CursorBorrowResult {
    pub restored_to: CursorPoint,
    pub human_delta: CursorPoint,
    pub human_takeover: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopControlNode {
    pub id: String,
    pub role: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    pub bounds: ControlBounds,
    pub enabled: bool,
    pub focused: bool,
    #[serde(default)]
    pub is_password: bool,
    #[serde(default)]
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForegroundWindowIdentity {
    pub window_id: String,
    pub app_id: String,
    pub title: String,
    pub pid: u32,
    pub identity_hash: String,
}

impl ForegroundWindowIdentity {
    pub fn compute_hash(window_id: &str, app_id: &str, pid: u32, title: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(window_id.as_bytes());
        hasher.update([0u8]);
        hasher.update(app_id.as_bytes());
        hasher.update([0u8]);
        hasher.update(pid.to_le_bytes());
        hasher.update([0u8]);
        hasher.update(title.as_bytes());
        let digest = hasher.finalize();
        let mut out = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    pub fn new(
        window_id: impl Into<String>,
        app_id: impl Into<String>,
        title: impl Into<String>,
        pid: u32,
    ) -> Self {
        let window_id = window_id.into();
        let app_id = app_id.into();
        let title = title.into();
        let identity_hash = Self::compute_hash(&window_id, &app_id, pid, &title);
        Self {
            window_id,
            app_id,
            title,
            pid,
            identity_hash,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: String,
    pub title: String,
    pub app_id: String,
    pub pid: u32,
    pub bounds: ControlBounds,
    pub minimized: bool,
    pub display_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFrame {
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowLockState {
    pub locked_window_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverCapabilities {
    pub platform: String,
    pub driver_kind: String,
    pub input_available: bool,
    pub accessibility_available: bool,
    pub capture_available: bool,
    pub window_lock_supported: bool,
    pub app_launcher_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriverDiagnostics {
    pub platform: String,
    pub driver_kind: String,
    pub display_count: usize,
    pub locked_window_id: Option<String>,
    pub held_modifiers: Vec<String>,
    pub permissions: Value,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedAppLaunch {
    pub app_id: String,
    pub executable: PathBuf,
    pub args: Vec<String>,
}

/// Allowlist mapping logical app IDs to fixed absolute executable paths.
#[derive(Debug, Clone, Default)]
pub struct AppLaunchAllowlist {
    entries: BTreeMap<String, PathBuf>,
}

impl AppLaunchAllowlist {
    /// Returns the default platform fixed-path/XDG allowlist (zero shell binaries).
    pub fn default_platform() -> Self {
        let mut list = Self::default();
        #[cfg(target_os = "linux")]
        {
            for (id, path) in [
                ("firefox", "/usr/bin/firefox"),
                ("chromium", "/usr/bin/chromium"),
                ("google-chrome", "/usr/bin/google-chrome"),
                ("code", "/usr/bin/code"),
                ("calculator", "/usr/bin/gnome-calculator"),
                ("files", "/usr/bin/nautilus"),
                ("text-editor", "/usr/bin/gedit"),
            ] {
                list.entries.insert(id.into(), PathBuf::from(path));
            }
        }
        #[cfg(target_os = "macos")]
        {
            for (id, path) in [
                ("safari", "/Applications/Safari.app/Contents/MacOS/Safari"),
                (
                    "calculator",
                    "/System/Applications/Calculator.app/Contents/MacOS/Calculator",
                ),
                (
                    "notes",
                    "/System/Applications/Notes.app/Contents/MacOS/Notes",
                ),
                (
                    "textedit",
                    "/System/Applications/TextEdit.app/Contents/MacOS/TextEdit",
                ),
            ] {
                list.entries.insert(id.into(), PathBuf::from(path));
            }
        }
        #[cfg(target_os = "windows")]
        {
            for (id, path) in [
                ("notepad", r"C:\Windows\System32\notepad.exe"),
                ("calculator", r"C:\Windows\System32\calc.exe"),
            ] {
                list.entries.insert(id.into(), PathBuf::from(path));
            }
        }
        list
    }

    #[must_use]
    pub fn with_entry(mut self, id: impl Into<String>, path: impl Into<PathBuf>) -> Self {
        self.entries
            .insert(id.into().trim().to_ascii_lowercase(), path.into());
        self
    }

    /// Validates an application target and arguments strictly against the allowlist
    /// and rejects shell executables, path traversal, and shell metacharacters.
    pub fn validate(&self, target: &str, args: &[String]) -> Result<ValidatedAppLaunch, String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err("app launcher target must be non-empty".into());
        }
        if contains_forbidden_metacharacters(trimmed) {
            return Err("app launcher target contains forbidden shell metacharacters".into());
        }
        if Path::new(trimmed)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err("app launcher target must not contain path traversal".into());
        }
        if is_forbidden_shell_binary(trimmed) {
            return Err(format!(
                "shell execution binary '{trimmed}' is strictly forbidden"
            ));
        }

        let normalized_key = trimmed.to_ascii_lowercase();
        let (app_id, executable) = if let Some(path) = self.entries.get(&normalized_key) {
            (normalized_key, path.clone())
        } else if let Some((id, path)) = self.entries.iter().find(|(_, p)| p.as_os_str() == trimmed)
        {
            (id.clone(), path.clone())
        } else {
            return Err(format!("application '{trimmed}' is not in the allowlist"));
        };

        validate_executable_path(&executable)?;

        if args.len() > MAX_LAUNCH_ARGS {
            return Err(format!(
                "app launcher accepts at most {MAX_LAUNCH_ARGS} arguments"
            ));
        }
        let mut validated_args = Vec::with_capacity(args.len());
        for arg in args {
            if arg.len() > MAX_LAUNCH_ARG_LEN {
                return Err("app launcher argument exceeds maximum length".into());
            }
            if contains_forbidden_metacharacters(arg) {
                return Err("app launcher argument contains forbidden shell metacharacters".into());
            }
            validated_args.push(arg.clone());
        }

        Ok(ValidatedAppLaunch {
            app_id,
            executable,
            args: validated_args,
        })
    }
}

/// Spawns a pre-validated allowlisted executable directly with `env_clear()` and
/// strictly allowlisted display/session environment variables (zero shell).
pub fn spawn_allowlisted_app(validated: &ValidatedAppLaunch) -> Result<u32, String> {
    validate_executable_path(&validated.executable)?;
    let canonical = std::fs::canonicalize(&validated.executable).map_err(|_| {
        format!(
            "allowlisted application binary '{}' is not installed",
            validated.executable.display()
        )
    })?;
    validate_executable_path(&canonical)?;
    if !canonical.is_file() {
        return Err(format!(
            "allowlisted application binary '{}' is not installed",
            validated.executable.display()
        ));
    }
    let mut cmd = std::process::Command::new(&canonical);
    cmd.env_clear();
    for key in ALLOWED_LAUNCH_ENV_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.args(&validated.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch '{}': {e}", validated.app_id))?;
    let pid = child.id();
    let _ = std::thread::Builder::new()
        .name("agistack-app-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(pid)
}

/// Builds a `tokio::process::Command` with `env_clear()`, `kill_on_drop(true)`,
/// and only [`ALLOWED_LAUNCH_ENV_VARS`].
pub fn build_clean_command(program: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.env_clear();
    for key in ALLOWED_LAUNCH_ENV_VARS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    cmd.kill_on_drop(true);
    cmd
}

fn validate_executable_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("allowlisted executable path must be absolute".into());
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("allowlisted executable path must not contain traversal".into());
    }
    let path_str = path.to_string_lossy();
    if contains_forbidden_metacharacters(&path_str) {
        return Err("allowlisted executable path contains forbidden characters".into());
    }
    let basename = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    if basename.is_empty() || is_forbidden_shell_binary(basename) {
        return Err("shell binaries are strictly forbidden in app allowlist".into());
    }
    Ok(())
}

fn contains_forbidden_metacharacters(value: &str) -> bool {
    value.bytes().any(|b| b < 0x20 || b == 0x7f)
        || value.chars().any(|c| {
            matches!(
                c,
                ';' | '|'
                    | '&'
                    | '`'
                    | '$'
                    | '('
                    | ')'
                    | '<'
                    | '>'
                    | '*'
                    | '?'
                    | '{'
                    | '}'
                    | '!'
                    | '~'
                    | '\''
                    | '"'
            )
        })
}

fn is_forbidden_shell_binary(raw: &str) -> bool {
    let candidate = Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(raw)
        .to_ascii_lowercase();
    FORBIDDEN_SHELL_BASENAMES.contains(&candidate.as_str())
}

/// Core platform-independent interface implemented by fake and native OS drivers.
#[async_trait]
pub trait DesktopNativeDriver: Send + Sync {
    fn platform(&self) -> &'static str;
    fn driver_kind(&self) -> &'static str;

    /// Whether [`crate::DesktopControlPort`] should borrow/restore the OS cursor
    /// via `mouse_move` around scroll calls (`false` on restricted backends).
    fn supports_cursor_borrow(&self) -> bool {
        true
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String>;
    async fn mouse_click(
        &self,
        x: f64,
        y: f64,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String>;
    /// Clicks at the already-positioned cursor without re-moving the pointer
    /// (preserves concurrent human hand delta measured by `with_borrowed_cursor`).
    async fn mouse_click_in_place(
        &self,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        let cursor = self.hardware_activity_counters().await?.cursor;
        self.mouse_click(cursor.x, cursor.y, button, clicks, modifiers)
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
    ) -> Result<(), String>;
    async fn mouse_scroll(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String>;
    /// Scrolls at the already-positioned cursor without re-moving the pointer.
    async fn mouse_scroll_in_place(&self, delta_x: f64, delta_y: f64) -> Result<(), String> {
        let cursor = self.hardware_activity_counters().await?.cursor;
        self.mouse_scroll(cursor.x, cursor.y, delta_x, delta_y)
            .await
    }
    async fn type_text(&self, text: &str) -> Result<(), String>;
    async fn key_press(&self, key: &str, modifiers: &[String]) -> Result<(), String>;
    async fn key_combo(&self, keys: &[String]) -> Result<(), String>;
    async fn release_all_modifiers(&self) -> Result<(), String>;

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String>;

    async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String>;
    async fn clipboard_write_with_marker(
        &self,
        text: &str,
        marker: Option<&str>,
    ) -> Result<(), String>;
    async fn clipboard_clear(&self) -> Result<(), String>;

    async fn capabilities(&self) -> Result<DriverCapabilities, String>;
    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String>;
    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String>;
    async fn active_controls(
        &self,
        window_id: Option<&str>,
        max_depth: Option<u32>,
    ) -> Result<Vec<DesktopControlNode>, String>;
    async fn background_controls(
        &self,
        window_id: &str,
        max_depth: Option<u32>,
    ) -> Result<Vec<DesktopControlNode>, String>;
    async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String>;
    async fn direct_invoke(
        &self,
        control_id: &str,
        action: &str,
        window_id: Option<&str>,
        value: Option<Value>,
    ) -> Result<Value, String>;

    async fn set_window_lock(&self, window_id: Option<&str>) -> Result<WindowLockState, String>;
    async fn window_lock_state(&self) -> Result<WindowLockState, String>;

    async fn capture_frame(
        &self,
        display_id: Option<&str>,
        window_id: Option<&str>,
        max_width: Option<u32>,
        format: Option<&str>,
    ) -> Result<CapturedFrame, String>;

    async fn capture_crop(
        &self,
        region: ControlBounds,
        display_id: Option<&str>,
        window_id: Option<&str>,
        format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        let frame = self
            .capture_frame(display_id, window_id, None, format)
            .await?;
        crop_captured_frame(&frame, region, format)
    }

    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String>;
    async fn diagnostics(&self) -> Result<DriverDiagnostics, String>;
}

/// Bridges any [`DesktopNativeDriver`] to [`ClipboardBackend`] for [`crate::ClipboardGuard`].
pub struct DriverClipboardAdapter {
    driver: Arc<dyn DesktopNativeDriver>,
}

impl DriverClipboardAdapter {
    pub fn new(driver: Arc<dyn DesktopNativeDriver>) -> Self {
        Self { driver }
    }
}

#[async_trait]
impl ClipboardBackend for DriverClipboardAdapter {
    async fn read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
        self.driver.clipboard_read_snapshot().await
    }

    async fn write_with_marker(&self, text: &str, marker: Option<&str>) -> Result<(), String> {
        self.driver.clipboard_write_with_marker(text, marker).await
    }

    async fn clear_clipboard(&self) -> Result<(), String> {
        self.driver.clipboard_clear().await
    }
}

/// Borrows the OS pointer at `target`, runs `op`, measures any concurrent human
/// mouse movement (`human_delta`) and hardware HID click/key takeover counters,
/// and restores the cursor to `start + human_delta` (or yields immediately on takeover).
pub async fn with_borrowed_cursor<D, F, Fut, T>(
    driver: &D,
    target: CursorPoint,
    op: F,
) -> Result<(T, CursorBorrowResult), String>
where
    D: DesktopNativeDriver + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    with_borrowed_cursor_threshold(driver, target, None, op).await
}

/// Like [`with_borrowed_cursor`], also treating human pointer displacement at or
/// above `takeover_threshold_px` as an explicit human takeover.
pub async fn with_borrowed_cursor_threshold<D, F, Fut, T>(
    driver: &D,
    target: CursorPoint,
    takeover_threshold_px: Option<f64>,
    op: F,
) -> Result<(T, CursorBorrowResult), String>
where
    D: DesktopNativeDriver + ?Sized,
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    if !target.x.is_finite() || !target.y.is_finite() {
        return Err("target cursor coordinates must be finite".into());
    }
    let before = driver.hardware_activity_counters().await?;
    driver.mouse_move(target.x, target.y).await?;
    let op_result = op().await;
    let after = driver.hardware_activity_counters().await?;

    let human_delta = CursorPoint {
        x: after.cursor.x - target.x,
        y: after.cursor.y - target.y,
    };
    let displacement_takeover = takeover_threshold_px
        .filter(|t| t.is_finite() && *t > 0.0)
        .is_some_and(|threshold| human_delta.x.hypot(human_delta.y) >= threshold);
    let human_takeover = after.mouse_events > before.mouse_events
        || after.key_events > before.key_events
        || displacement_takeover;

    let restored_to = if human_takeover {
        after.cursor
    } else {
        let dest = CursorPoint {
            x: before.cursor.x + human_delta.x,
            y: before.cursor.y + human_delta.y,
        };
        let _ = driver.mouse_move(dest.x, dest.y).await;
        dest
    };

    op_result.map(|value| {
        (
            value,
            CursorBorrowResult {
                restored_to,
                human_delta,
                human_takeover,
            },
        )
    })
}

/// Excludes OS accessibility password / secure-text controls before returning
/// any control tree to a plugin.
pub fn filter_password_controls(nodes: Vec<DesktopControlNode>) -> Vec<DesktopControlNode> {
    nodes
        .into_iter()
        .filter(|node| !is_password_control(node))
        .collect()
}

pub fn is_password_control(node: &DesktopControlNode) -> bool {
    if node.is_password {
        return true;
    }
    let normalized = node.role.trim().to_ascii_lowercase();
    PASSWORD_FIELD_ROLES.contains(&normalized.as_str())
}

/// Crops a base64-encoded PNG/JPEG [`CapturedFrame`] to `region`.
pub fn crop_captured_frame(
    frame: &CapturedFrame,
    region: ControlBounds,
    format: Option<&str>,
) -> Result<CapturedFrame, String> {
    let ControlBounds {
        x,
        y,
        width,
        height,
    } = region;
    if !x.is_finite()
        || !y.is_finite()
        || !width.is_finite()
        || !height.is_finite()
        || x < 0.0
        || y < 0.0
        || width <= 0.0
        || height <= 0.0
    {
        return Err("crop rectangle must have finite non-negative origin and positive size".into());
    }
    let raw = BASE64_STANDARD
        .decode(frame.data_base64.trim())
        .map_err(|e| format!("invalid base64 image frame: {e}"))?;
    let img = image::load_from_memory(&raw)
        .map_err(|e| format!("failed to decode capture frame: {e}"))?;
    let cx = x.floor() as u32;
    let cy = y.floor() as u32;
    if cx >= img.width() || cy >= img.height() {
        return Err("crop origin lies outside captured frame bounds".into());
    }
    let cw = (width.round() as u32).min(img.width().saturating_sub(cx));
    let ch = (height.round() as u32).min(img.height().saturating_sub(cy));
    if cw == 0 || ch == 0 {
        return Err("cropped frame has zero area".into());
    }
    let cropped = img.crop_imm(cx, cy, cw, ch);
    let use_jpeg = matches!(
        format.map(str::to_ascii_lowercase).as_deref(),
        Some("jpeg" | "jpg")
    );
    let mut out = Cursor::new(Vec::new());
    let (img_fmt, mime_type) = if use_jpeg {
        (ImageFormat::Jpeg, "image/jpeg")
    } else {
        (ImageFormat::Png, "image/png")
    };
    cropped
        .write_to(&mut out, img_fmt)
        .map_err(|e| format!("failed to encode cropped frame: {e}"))?;
    Ok(CapturedFrame {
        mime_type: mime_type.into(),
        width: cw,
        height: ch,
        data_base64: BASE64_STANDARD.encode(out.into_inner()),
        display_id: frame.display_id.clone(),
        window_id: frame.window_id.clone(),
    })
}

/// Constructs the default OS native driver for the current compilation target.
///
/// `data_dir` is used on Linux GNOME Wayland to store the `0o600` portal
/// `restore_token` under `<data_dir>/desktop-control/gnome_restore_token`.
pub fn default_native_driver(data_dir: PathBuf) -> Arc<dyn DesktopNativeDriver> {
    #[cfg(target_os = "linux")]
    {
        crate::linux_detect::default_linux_driver(data_dir)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = data_dir;
        Arc::new(crate::driver_macos::MacOsDesktopDriver::new())
    }
    #[cfg(target_os = "windows")]
    {
        let _ = data_dir;
        Arc::new(crate::driver_windows::WindowsDesktopDriver::new())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = data_dir;
        Arc::new(crate::driver_fake::FakeDesktopDriver::new())
    }
}
