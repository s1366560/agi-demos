//! GNOME Wayland Portal/D-Bus trait, production `gdbus`/`gsettings` backend,
//! XKB layout detector, monotonic clock, and `0o600` atomic `restore_token` store.

use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use crate::driver::{
    CapturedFrame, DisplayInfo, ForegroundWindowIdentity, ValidatedAppLaunch, WindowInfo,
};
use crate::linux_detect::{
    EnvSnapshot, LinuxCommandRunner, GNOME_WAYLAND_ENV_ALLOWLIST, WAYLAND_CLIPBOARD_TEXT_MIME,
};

pub const GNOME_IDLE_DISCONNECT_TIMEOUT: Duration = Duration::from_secs(90);
pub const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";
pub const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";
pub const REMOTE_DESKTOP_IFACE: &str = "org.freedesktop.portal.RemoteDesktop";
pub const SCREEN_CAST_IFACE: &str = "org.freedesktop.portal.ScreenCast";
pub const MUTTER_IDLE_BUS_NAME: &str = "org.gnome.Mutter.IdleMonitor";
pub const MUTTER_IDLE_OBJECT_PATH: &str = "/org/gnome/Mutter/IdleMonitor/Core";
pub const MUTTER_IDLE_IFACE: &str = "org.gnome.Mutter.IdleMonitor";

pub const XKB_KEY_SHIFT_L: u32 = 0xffe1;
pub const XKB_KEY_CONTROL_L: u32 = 0xffe3;
pub const XKB_KEY_ALT_L: u32 = 0xffe9;
pub const XKB_KEY_SUPER_L: u32 = 0xffeb;
pub const XKB_KEY_INSERT: u32 = 0xff63;

pub(crate) fn is_direct_keysym_ascii(text: &str) -> bool {
    text.chars()
        .all(|c| (' '..='~').contains(&c) || matches!(c, '\n' | '\t'))
}

pub(crate) fn char_to_ascii_keysym(ch: char) -> u32 {
    match ch {
        '\n' => 0xff0d,
        '\t' => 0xff09,
        c => c as u32,
    }
}

pub(crate) fn map_key_to_xkb_keysym(token: &str) -> Result<u32, String> {
    let trimmed = token.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(format!("invalid key token '{token}'"));
    }
    if trimmed.chars().count() == 1 {
        let ch = trimmed.chars().next().unwrap_or_default();
        if (' '..='~').contains(&ch) {
            return Ok(ch as u32);
        }
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "shift" | "shift_l" => Ok(XKB_KEY_SHIFT_L),
        "control" | "ctrl" | "control_l" => Ok(XKB_KEY_CONTROL_L),
        "alt" | "option" | "alt_l" => Ok(XKB_KEY_ALT_L),
        "meta" | "super" | "command" | "cmd" | "super_l" => Ok(XKB_KEY_SUPER_L),
        "insert" => Ok(XKB_KEY_INSERT),
        "enter" | "return" => Ok(0xff0d),
        "esc" | "escape" => Ok(0xff1b),
        "space" => Ok(0x0020),
        "tab" => Ok(0xff09),
        "backspace" => Ok(0xff08),
        "delete" | "del" => Ok(0xffff),
        "up" => Ok(0xff52),
        "down" => Ok(0xff54),
        "left" => Ok(0xff51),
        "right" => Ok(0xff53),
        "home" => Ok(0xff50),
        "end" => Ok(0xff57),
        _ => Err(format!("unsupported GNOME XKB key token '{token}'")),
    }
}

const DBUS_TIMEOUT: Duration = Duration::from_secs(5);
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_RESTORE_TOKEN_LEN: usize = 4096;

const ASCII_SAFE_XKB_BASES: &[&str] = &[
    "us", "gb", "ie", "au", "nz", "ca", "de", "fr", "es", "it", "pt", "nl", "se", "no", "dk", "fi",
    "ch", "be", "at", "br", "pl",
];
const ASCII_SAFE_XKB_VARIANTS: &[&str] = &[
    "",
    "basic",
    "qwerty",
    "dvorak",
    "colemak",
    "workman",
    "nodeadkeys",
];

/// Injectable monotonic millisecond clock for deterministic idle-disconnect testing.
pub trait MonotonicClock: Send + Sync {
    fn now_ms(&self) -> u64;
}

/// Production monotonic millisecond clock backed by [`std::time::Instant`].
pub struct SystemMonotonicClock {
    epoch: Instant,
}

impl Default for SystemMonotonicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl SystemMonotonicClock {
    pub fn new() -> Self {
        Self {
            epoch: Instant::now(),
        }
    }
}

impl MonotonicClock for SystemMonotonicClock {
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }
}

/// Active GNOME input source / XKB keyboard layout descriptor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XkbLayoutInfo {
    pub source_type: String,
    pub layout: String,
}

impl XkbLayoutInfo {
    pub fn xkb(layout: impl Into<String>) -> Self {
        Self {
            source_type: "xkb".into(),
            layout: layout.into(),
        }
    }

    /// Returns `true` strictly when the active layout is an ASCII-compatible XKB
    /// Latin layout without dead-key or non-Latin variants (fail-closed).
    pub fn is_ascii_safe(&self) -> bool {
        if !self.source_type.trim().eq_ignore_ascii_case("xkb") {
            return false;
        }
        let normalized = self.layout.trim().to_ascii_lowercase();
        let (base, variant) = match normalized.split_once('+') {
            Some((b, v)) => (b, v),
            None => (normalized.as_str(), ""),
        };
        ASCII_SAFE_XKB_BASES.contains(&base) && ASCII_SAFE_XKB_VARIANTS.contains(&variant)
    }
}

/// Parses `gsettings get org.gnome.desktop.input-sources mru-sources` GVariant output.
pub fn parse_gsettings_input_sources(raw: &str) -> Option<XkbLayoutInfo> {
    let trimmed = raw.trim();
    let start = trimmed.find('(')?;
    let inner = &trimmed[start + 1..];
    let end = inner.find(')')?;
    let pair = &inner[..end];
    let (lhs, rhs) = pair.split_once(',')?;
    let unquote = |s: &str| {
        s.trim()
            .trim_matches('\'')
            .trim_matches('"')
            .trim()
            .to_string()
    };
    let source_type = unquote(lhs);
    let layout = unquote(rhs);
    if source_type.is_empty() || layout.is_empty() {
        return None;
    }
    Some(XkbLayoutInfo {
        source_type,
        layout,
    })
}

/// Parses a `gdbus call` `(uint64 N,)` numeric response.
pub fn parse_gdbus_uint64(raw: &str) -> Option<u64> {
    let trimmed = raw
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim()
        .trim_end_matches(',')
        .trim();
    trimmed.split_whitespace().last()?.parse::<u64>().ok()
}

/// Atomic, symlink-checked `0o600` persistence store for GNOME portal `restore_token`.
#[derive(Debug, Clone)]
pub struct RestoreTokenStore {
    dir: PathBuf,
    path: PathBuf,
}

impl RestoreTokenStore {
    pub fn new(data_dir: PathBuf) -> Self {
        let dir = data_dir.join("desktop-control");
        let path = dir.join("gnome_restore_token");
        Self { dir, path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists_safe(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .map(|m| m.file_type().is_file())
            .unwrap_or(false)
    }

    fn validate_token(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > MAX_RESTORE_TOKEN_LEN {
            return Err("invalid GNOME portal restore_token length".into());
        }
        if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
            return Err("invalid GNOME portal restore_token control characters".into());
        }
        Ok(trimmed.to_string())
    }

    fn check_not_symlink(path: &Path, label: &str) -> Result<(), String> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() => {
                Err(format!("refusing to access symlink for {label}"))
            }
            Ok(_) | Err(_) => Ok(()),
        }
    }

    /// Persists `token` atomically at mode `0o600` using temp file + chmod + rename.
    pub fn save(&self, token: &str) -> Result<(), String> {
        let clean = Self::validate_token(token)?;
        Self::check_not_symlink(&self.dir, "restore_token directory")?;
        if let Ok(meta) = fs::symlink_metadata(&self.dir) {
            if !meta.is_dir() {
                return Err("restore_token directory path is not a directory".into());
            }
        } else {
            fs::create_dir_all(&self.dir)
                .map_err(|e| format!("failed creating restore_token dir: {e}"))?;
        }
        fs::set_permissions(&self.dir, Permissions::from_mode(0o700))
            .map_err(|e| format!("failed setting 0700 on restore_token dir: {e}"))?;
        Self::check_not_symlink(&self.path, "restore_token file")?;

        let tmp_path = self
            .dir
            .join(format!(".gnome_restore_token.tmp.{}", uuid::Uuid::new_v4()));
        let write_result = (|| -> Result<(), String> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp_path)
                .map_err(|e| format!("failed creating temp restore_token file: {e}"))?;
            file.set_permissions(Permissions::from_mode(0o600))
                .map_err(|e| format!("failed setting 0600 on temp restore_token file: {e}"))?;
            file.write_all(clean.as_bytes())
                .and_then(|_| file.write_all(b"\n"))
                .and_then(|_| file.sync_all())
                .map_err(|e| format!("failed writing temp restore_token file: {e}"))?;
            drop(file);

            Self::check_not_symlink(&self.path, "restore_token file")?;
            fs::rename(&tmp_path, &self.path)
                .map_err(|e| format!("failed atomically renaming restore_token file: {e}"))?;
            Ok(())
        })();

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Loads persisted `restore_token`, failing closed on symlinks or group/other permissions.
    pub fn load(&self) -> Result<Option<String>, String> {
        Self::check_not_symlink(&self.dir, "restore_token directory")?;
        let meta = match fs::symlink_metadata(&self.path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("failed inspecting restore_token file: {e}")),
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err("refusing to read symlink or non-file restore_token".into());
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "restore_token permissions {mode:04o} are too permissive; expected 0600"
            ));
        }
        let raw = fs::read_to_string(&self.path)
            .map_err(|e| format!("failed reading restore_token: {e}"))?;
        let clean = Self::validate_token(&raw)?;
        Ok(Some(clean))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GnomePortalSessionInfo {
    pub session_handle: String,
    pub pipewire_node_id: Option<u32>,
    pub stream_width: u32,
    pub stream_height: u32,
    pub restore_token: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GnomePortalCapabilities {
    pub remote_desktop: bool,
    pub screen_cast: bool,
    pub pipewire_capture: bool,
    pub idle_monitor: bool,
}

/// Mockable GNOME RemoteDesktop / ScreenCast / PipeWire / Mutter / XKB backend trait.
#[async_trait]
pub trait GnomePortalBackend: Send + Sync {
    async fn portal_capabilities(&self) -> GnomePortalCapabilities;
    async fn open_session(
        &self,
        restore_token: Option<&str>,
    ) -> Result<GnomePortalSessionInfo, String>;
    async fn close_session(&self, session_handle: &str) -> Result<(), String>;
    async fn notify_pointer_motion_absolute(
        &self,
        session_handle: &str,
        stream_node_id: u32,
        x: f64,
        y: f64,
    ) -> Result<(), String>;
    async fn notify_pointer_button(
        &self,
        session_handle: &str,
        button_code: i32,
        pressed: bool,
    ) -> Result<(), String>;
    async fn notify_pointer_axis(
        &self,
        session_handle: &str,
        dx: f64,
        dy: f64,
    ) -> Result<(), String>;
    async fn notify_keyboard_keysym(
        &self,
        session_handle: &str,
        keysym: u32,
        pressed: bool,
    ) -> Result<(), String>;
    async fn mutter_idle_time_ms(&self) -> Result<u64, String>;
    async fn active_xkb_layout(&self) -> Result<XkbLayoutInfo, String>;
    async fn capture_pipewire_frame(
        &self,
        node_id: u32,
        display_id: Option<&str>,
        window_id: Option<&str>,
        format: Option<&str>,
    ) -> Result<CapturedFrame, String>;
    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String>;
    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String>;
    async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String>;
    async fn clipboard_read(&self) -> Result<Option<String>, String>;
    async fn clipboard_write(&self, text: &str) -> Result<(), String>;
    async fn clipboard_clear(&self) -> Result<(), String>;
    fn spawn_allowlisted(&self, validated: &ValidatedAppLaunch) -> Result<u32, String>;
}

/// Production GNOME portal backend invoking fixed non-shell `gdbus`/`gsettings`/`wl-copy`/`wl-paste`.
pub struct DbusGnomePortalBackend {
    env: EnvSnapshot,
    runner: Arc<dyn LinuxCommandRunner>,
}

impl DbusGnomePortalBackend {
    pub fn new(env: EnvSnapshot, runner: Arc<dyn LinuxCommandRunner>) -> Self {
        Self { env, runner }
    }

    fn dbus_env(&self) -> Vec<(String, String)> {
        self.env.allowlisted_env(GNOME_WAYLAND_ENV_ALLOWLIST)
    }

    fn has_session_bus(&self) -> bool {
        self.env
            .wayland_display
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            && (self
                .env
                .dbus_session_bus_address
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                || self
                    .env
                    .xdg_runtime_dir
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty()))
    }

    fn validate_session_handle(handle: &str) -> Result<&str, String> {
        let trimmed = handle.trim();
        if !trimmed.starts_with("/org/freedesktop/portal/")
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_'))
        {
            return Err("invalid GNOME portal session object path".into());
        }
        Ok(trimmed)
    }

    async fn gdbus_call(
        &self,
        dest: &str,
        path: &str,
        method: &str,
        extra: &[&str],
    ) -> Result<String, String> {
        let mut args = vec![
            "call".to_string(),
            "--session".to_string(),
            "--dest".to_string(),
            dest.to_string(),
            "--object-path".to_string(),
            path.to_string(),
            "--method".to_string(),
            method.to_string(),
        ];
        if !extra.is_empty() {
            args.push("--".to_string());
            args.extend(extra.iter().map(|s| (*s).to_string()));
        }
        let env = self.dbus_env();
        let out = self.runner.run("gdbus", &args, &env, DBUS_TIMEOUT).await?;
        Ok(String::from_utf8_lossy(&out).trim().to_string())
    }
}

#[async_trait]
impl GnomePortalBackend for DbusGnomePortalBackend {
    async fn portal_capabilities(&self) -> GnomePortalCapabilities {
        let idle_ready = self.has_session_bus() && self.runner.binary_available("gdbus");
        // Fail-closed honesty: interactive RemoteDesktop/ScreenCast session setup
        // requires a persistent D-Bus portal Request::Response signal loop.
        GnomePortalCapabilities {
            remote_desktop: false,
            screen_cast: false,
            pipewire_capture: false,
            idle_monitor: idle_ready,
        }
    }

    async fn open_session(
        &self,
        _restore_token: Option<&str>,
    ) -> Result<GnomePortalSessionInfo, String> {
        // Fail closed cleanly without firing an orphan RemoteDesktop.CreateSession call.
        Err(
            "GNOME Wayland RemoteDesktop/ScreenCast portal requires a persistent D-Bus signal loop"
                .into(),
        )
    }

    async fn close_session(&self, session_handle: &str) -> Result<(), String> {
        let path = Self::validate_session_handle(session_handle)?;
        self.gdbus_call(
            PORTAL_BUS_NAME,
            path,
            "org.freedesktop.portal.Session.Close",
            &[],
        )
        .await
        .map(|_| ())
    }

    async fn notify_pointer_motion_absolute(
        &self,
        session_handle: &str,
        stream_node_id: u32,
        x: f64,
        y: f64,
    ) -> Result<(), String> {
        let path = Self::validate_session_handle(session_handle)?;
        let node = stream_node_id.to_string();
        let xs = format!("{x:.3}");
        let ys = format!("{y:.3}");
        self.gdbus_call(
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            &format!("{REMOTE_DESKTOP_IFACE}.NotifyPointerMotionAbsolute"),
            &[path, "{}", &node, &xs, &ys],
        )
        .await
        .map(|_| ())
    }

    async fn notify_pointer_button(
        &self,
        session_handle: &str,
        button_code: i32,
        pressed: bool,
    ) -> Result<(), String> {
        let path = Self::validate_session_handle(session_handle)?;
        let code = button_code.to_string();
        let state = if pressed { "1" } else { "0" };
        self.gdbus_call(
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            &format!("{REMOTE_DESKTOP_IFACE}.NotifyPointerButton"),
            &[path, "{}", &code, state],
        )
        .await
        .map(|_| ())
    }

    async fn notify_pointer_axis(
        &self,
        session_handle: &str,
        dx: f64,
        dy: f64,
    ) -> Result<(), String> {
        let path = Self::validate_session_handle(session_handle)?;
        let dxs = format!("{dx:.3}");
        let dys = format!("{dy:.3}");
        self.gdbus_call(
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            &format!("{REMOTE_DESKTOP_IFACE}.NotifyPointerAxis"),
            &[path, "{}", &dxs, &dys],
        )
        .await
        .map(|_| ())
    }

    async fn notify_keyboard_keysym(
        &self,
        session_handle: &str,
        keysym: u32,
        pressed: bool,
    ) -> Result<(), String> {
        let path = Self::validate_session_handle(session_handle)?;
        let sym = keysym.to_string();
        let state = if pressed { "1" } else { "0" };
        self.gdbus_call(
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            &format!("{REMOTE_DESKTOP_IFACE}.NotifyKeyboardKeysym"),
            &[path, "{}", &sym, state],
        )
        .await
        .map(|_| ())
    }

    async fn mutter_idle_time_ms(&self) -> Result<u64, String> {
        let out = self
            .gdbus_call(
                MUTTER_IDLE_BUS_NAME,
                MUTTER_IDLE_OBJECT_PATH,
                &format!("{MUTTER_IDLE_IFACE}.GetIdletime"),
                &[],
            )
            .await?;
        parse_gdbus_uint64(&out)
            .ok_or_else(|| "unable to parse Mutter.IdleMonitor GetIdletime response".into())
    }

    async fn active_xkb_layout(&self) -> Result<XkbLayoutInfo, String> {
        let env = self.dbus_env();
        let args: Vec<String> = ["get", "org.gnome.desktop.input-sources", "mru-sources"]
            .into_iter()
            .map(String::from)
            .collect();
        let raw = self
            .runner
            .run("gsettings", &args, &env, DBUS_TIMEOUT)
            .await?;
        let text = String::from_utf8_lossy(&raw);
        parse_gsettings_input_sources(&text)
            .ok_or_else(|| "unable to parse GNOME input-sources XKB layout".into())
    }

    async fn capture_pipewire_frame(
        &self,
        _node_id: u32,
        _display_id: Option<&str>,
        _window_id: Option<&str>,
        _format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        Err("PipeWire frame grabber requires an active ScreenCast PipeWire stream".into())
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        Ok(Vec::new())
    }

    async fn list_windows(&self, _include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        Ok(Vec::new())
    }

    async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String> {
        Err("GNOME Wayland foreground window inspection requires an active portal session".into())
    }

    async fn clipboard_read(&self) -> Result<Option<String>, String> {
        let env = self.dbus_env();
        let args = vec![
            "--no-newline".to_string(),
            "--type".to_string(),
            WAYLAND_CLIPBOARD_TEXT_MIME.to_string(),
        ];
        Ok(self
            .runner
            .run("wl-paste", &args, &env, CLIPBOARD_TIMEOUT)
            .await
            .ok()
            .map(|b| String::from_utf8_lossy(&b).to_string()))
    }

    async fn clipboard_write(&self, text: &str) -> Result<(), String> {
        let env = self.dbus_env();
        let args = vec![
            "--type".to_string(),
            WAYLAND_CLIPBOARD_TEXT_MIME.to_string(),
        ];
        self.runner
            .run_with_stdin("wl-copy", &args, text.as_bytes(), &env, CLIPBOARD_TIMEOUT)
            .await
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        let env = self.dbus_env();
        let args = vec!["--clear".to_string()];
        self.runner
            .run_with_stdin("wl-copy", &args, b"", &env, CLIPBOARD_TIMEOUT)
            .await
    }

    fn spawn_allowlisted(&self, validated: &ValidatedAppLaunch) -> Result<u32, String> {
        self.runner.spawn_allowlisted(validated)
    }
}
