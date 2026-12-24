//! Linux Wayland / X11 session detection, fail-closed unsupported session
//! driver, backend factory selector, and hardened zero-shell command runner.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use crate::clipboard::ClipboardSnapshot;
use crate::driver::{
    spawn_allowlisted_app, CapturedFrame, DesktopControlNode, DesktopNativeDriver, DisplayInfo,
    DriverCapabilities, DriverDiagnostics, ForegroundWindowIdentity, HardwareActivityCounters,
    ValidatedAppLaunch, WindowInfo, WindowLockState,
};
use crate::driver_gnome_wayland::GnomeWaylandDriver;
use crate::driver_hyprland::HyprlandDriver;
use crate::driver_wlroots_experimental::{WlrootsCompositor, WlrootsExperimentalDriver};
use crate::driver_x11::X11DesktopDriver;

/// Allowlisted environment variables for Hyprland Wayland utilities.
pub const HYPRLAND_ENV_ALLOWLIST: &[&str] = &[
    "WAYLAND_DISPLAY",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "XDG_RUNTIME_DIR",
    "PATH",
];

/// Allowlisted environment variables for GNOME Wayland Portal utilities.
pub const GNOME_WAYLAND_ENV_ALLOWLIST: &[&str] = &[
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "PATH",
];

/// Allowlisted environment variables for experimental niri/Sway utilities.
pub const WLROOTS_ENV_ALLOWLIST: &[&str] = &[
    "WAYLAND_DISPLAY",
    "NIRI_SOCKET",
    "SWAYSOCK",
    "XDG_RUNTIME_DIR",
    "PATH",
];

/// Explicit MIME type for `wl-copy` and `wl-paste` to prevent MIME sniffing and binary decoding.
pub(crate) const WAYLAND_CLIPBOARD_TEXT_MIME: &str = "text/plain;charset=utf-8";

const ALLOWED_LINUX_ENV_KEYS: &[&str] = &[
    "WAYLAND_DISPLAY",
    "HYPRLAND_INSTANCE_SIGNATURE",
    "NIRI_SOCKET",
    "SWAYSOCK",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
    "PATH",
];

const ALLOWED_LINUX_TOOL_BINARIES: &[&str] = &[
    "hyprctl",
    "grim",
    "wlrctl",
    "wtype",
    "wl-copy",
    "wl-paste",
    "niri",
    "swaymsg",
    "gdbus",
    "gsettings",
];

const FIXED_BINARY_DIRS: &[&str] = &["/usr/bin", "/usr/local/bin", "/bin"];

const FORBIDDEN_SHELL_TARGETS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ash", "ksh", "csh", "tcsh", "busybox",
];

/// Pure snapshot of Linux desktop session environment variables (zero shell).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvSnapshot {
    pub hyprland_instance_signature: Option<String>,
    pub niri_socket: Option<String>,
    pub swaysock: Option<String>,
    pub wayland_display: Option<String>,
    pub xdg_current_desktop: Option<String>,
    pub desktop_session: Option<String>,
    pub xdg_session_type: Option<String>,
    pub display: Option<String>,
    pub xdg_runtime_dir: Option<String>,
    pub dbus_session_bus_address: Option<String>,
    pub path: Option<String>,
    pub experimental_wlroots: bool,
}

impl EnvSnapshot {
    /// Captures relevant Linux desktop environment variables from the current process.
    pub fn from_process_env() -> Self {
        let read = |key: &str| {
            std::env::var(key)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let experimental_wlroots = read("AGISTACK_EXPERIMENTAL_WLROOTS")
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        Self {
            hyprland_instance_signature: read("HYPRLAND_INSTANCE_SIGNATURE"),
            niri_socket: read("NIRI_SOCKET"),
            swaysock: read("SWAYSOCK"),
            wayland_display: read("WAYLAND_DISPLAY"),
            xdg_current_desktop: read("XDG_CURRENT_DESKTOP"),
            desktop_session: read("DESKTOP_SESSION"),
            xdg_session_type: read("XDG_SESSION_TYPE"),
            display: read("DISPLAY"),
            xdg_runtime_dir: read("XDG_RUNTIME_DIR"),
            dbus_session_bus_address: read("DBUS_SESSION_BUS_ADDRESS"),
            path: read("PATH"),
            experimental_wlroots,
        }
    }

    /// Returns only the requested, non-empty, strictly allowlisted environment pairs.
    pub fn allowlisted_env(&self, keys: &[&str]) -> Vec<(String, String)> {
        let mut out = Vec::with_capacity(keys.len());
        for &key in keys {
            if !ALLOWED_LINUX_ENV_KEYS.contains(&key) {
                continue;
            }
            let val = match key {
                "WAYLAND_DISPLAY" => self.wayland_display.as_deref(),
                "HYPRLAND_INSTANCE_SIGNATURE" => self.hyprland_instance_signature.as_deref(),
                "NIRI_SOCKET" => self.niri_socket.as_deref(),
                "SWAYSOCK" => self.swaysock.as_deref(),
                "DBUS_SESSION_BUS_ADDRESS" => self.dbus_session_bus_address.as_deref(),
                "XDG_RUNTIME_DIR" => self.xdg_runtime_dir.as_deref(),
                "PATH" => self.path.as_deref(),
                _ => None,
            };
            if let Some(v) = val.map(str::trim).filter(|v| !v.is_empty()) {
                out.push((key.to_string(), v.to_string()));
            }
        }
        out
    }
}

/// Detected Linux display server / Wayland compositor backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxDesktopBackend {
    X11,
    Hyprland,
    GnomeWayland,
    NiriExperimental,
    SwayExperimental,
    Unsupported,
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn desktop_tokens(env: &EnvSnapshot) -> Vec<String> {
    let mut tokens = Vec::new();
    if let Some(xdg) = non_empty(&env.xdg_current_desktop) {
        for part in xdg.split(':') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                tokens.push(trimmed.to_ascii_lowercase());
            }
        }
    }
    if let Some(session) = non_empty(&env.desktop_session) {
        tokens.push(session.to_ascii_lowercase());
    }
    tokens
}

fn is_gnome_token(token: &str) -> bool {
    token == "gnome" || token.starts_with("gnome-") || token.ends_with("-gnome")
}

/// Detects the active Linux desktop session purely from an [`EnvSnapshot`]
/// without spawning any shell or external process.
pub fn detect_linux_session(env: &EnvSnapshot) -> LinuxDesktopBackend {
    if non_empty(&env.hyprland_instance_signature).is_some() {
        return LinuxDesktopBackend::Hyprland;
    }
    if non_empty(&env.niri_socket).is_some() {
        return LinuxDesktopBackend::NiriExperimental;
    }
    if non_empty(&env.swaysock).is_some() {
        return LinuxDesktopBackend::SwayExperimental;
    }

    if non_empty(&env.wayland_display).is_some() {
        let tokens = desktop_tokens(env);
        if tokens.iter().any(|t| t == "hyprland") {
            return LinuxDesktopBackend::Hyprland;
        }
        if tokens.iter().any(|t| t == "niri") {
            return LinuxDesktopBackend::NiriExperimental;
        }
        if tokens.iter().any(|t| t == "sway") {
            return LinuxDesktopBackend::SwayExperimental;
        }
        if tokens.iter().any(|t| is_gnome_token(t)) {
            return LinuxDesktopBackend::GnomeWayland;
        }
        return LinuxDesktopBackend::Unsupported;
    }

    if non_empty(&env.display).is_some() {
        return LinuxDesktopBackend::X11;
    }

    LinuxDesktopBackend::Unsupported
}

/// Correlates live clipboard text against single-write UUID ownership state.
pub(crate) fn correlate_clipboard_marker(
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

/// Injectable zero-shell command runner for Linux desktop utilities.
#[async_trait]
pub trait LinuxCommandRunner: Send + Sync {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<Vec<u8>, String>;

    async fn run_with_stdin(
        &self,
        program: &str,
        args: &[String],
        stdin: &[u8],
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<(), String>;

    fn binary_available(&self, program: &str) -> bool;

    fn spawn_allowlisted(&self, validated: &ValidatedAppLaunch) -> Result<u32, String>;
}

/// Production command runner resolving fixed non-shell executables with `env_clear()`.
#[derive(Debug, Default)]
pub struct SystemLinuxCommandRunner;

impl SystemLinuxCommandRunner {
    pub fn new() -> Self {
        Self
    }

    /// Resolves `program` strictly from the fixed allowlist and system directories.
    pub fn resolve_fixed_binary(program: &str) -> Result<PathBuf, String> {
        if !ALLOWED_LINUX_TOOL_BINARIES.contains(&program) {
            return Err(format!(
                "desktop helper '{program}' is not in the Linux fixed binary allowlist"
            ));
        }
        for dir in FIXED_BINARY_DIRS {
            let candidate = Path::new(dir).join(program);
            if !candidate.is_file() {
                continue;
            }
            if let Ok(canonical) = std::fs::canonicalize(&candidate) {
                let target_name = canonical
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if FORBIDDEN_SHELL_TARGETS.contains(&target_name.as_str()) {
                    return Err(format!(
                        "desktop helper '{program}' resolves to forbidden shell binary '{target_name}'"
                    ));
                }
            }
            return Ok(candidate);
        }
        Err(format!(
            "required desktop helper '{program}' is not installed"
        ))
    }

    fn build_command(
        path: &Path,
        args: &[String],
        env: &[(String, String)],
    ) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new(path);
        cmd.env_clear();
        for (k, v) in env {
            if ALLOWED_LINUX_ENV_KEYS.contains(&k.as_str()) {
                cmd.env(k, v);
            }
        }
        cmd.args(args);
        cmd.kill_on_drop(true);
        cmd
    }
}

#[async_trait]
impl LinuxCommandRunner for SystemLinuxCommandRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        let path = Self::resolve_fixed_binary(program)?;
        let mut cmd = Self::build_command(&path, args, env);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn '{program}': {e}"))?;
        let output = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| format!("'{program}' timed out after {timeout:?}"))?
            .map_err(|e| format!("failed awaiting '{program}': {e}"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(format!("'{program}' exited with error: {stderr}"));
        }
        Ok(output.stdout)
    }

    async fn run_with_stdin(
        &self,
        program: &str,
        args: &[String],
        stdin_bytes: &[u8],
        env: &[(String, String)],
        timeout: Duration,
    ) -> Result<(), String> {
        let path = Self::resolve_fixed_binary(program)?;
        let mut cmd = Self::build_command(&path, args, env);
        // Redirect stdout/stderr to null so background clipboard holders like
        // `wl-copy` never hang awaiting inherited pipe closure.
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn '{program}': {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            tokio::time::timeout(timeout, stdin.write_all(stdin_bytes))
                .await
                .map_err(|_| format!("writing stdin to '{program}' timed out after {timeout:?}"))?
                .map_err(|e| format!("failed writing stdin to '{program}': {e}"))?;
            let _ = stdin.shutdown().await;
            drop(stdin);
        }
        match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(status)) => Err(format!("'{program}' exited with status {status}")),
            Ok(Err(e)) => Err(format!("failed awaiting '{program}': {e}")),
            Err(_) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                Err(format!("'{program}' timed out after {timeout:?}"))
            }
        }
    }

    fn binary_available(&self, program: &str) -> bool {
        Self::resolve_fixed_binary(program).is_ok()
    }

    fn spawn_allowlisted(&self, validated: &ValidatedAppLaunch) -> Result<u32, String> {
        spawn_allowlisted_app(validated)
    }
}

/// Fail-closed driver returned on unsupported or headless Linux sessions.
pub struct UnsupportedLinuxDriver {
    reason: String,
}

impl UnsupportedLinuxDriver {
    pub fn from_env(env: &EnvSnapshot) -> Self {
        let reason = if non_empty(&env.wayland_display).is_some() {
            let desktop = non_empty(&env.xdg_current_desktop)
                .or_else(|| non_empty(&env.desktop_session))
                .unwrap_or("unknown");
            format!("unsupported Wayland compositor session '{desktop}'")
        } else {
            "no supported Linux X11 or Wayland desktop session detected".into()
        };
        Self { reason }
    }

    fn err(&self, op: &str) -> String {
        format!(
            "unsupported_linux_session: {} (cannot run '{op}')",
            self.reason
        )
    }
}

#[async_trait]
impl DesktopNativeDriver for UnsupportedLinuxDriver {
    fn platform(&self) -> &'static str {
        "linux"
    }

    fn driver_kind(&self) -> &'static str {
        "linux-unsupported"
    }

    async fn mouse_move(&self, _x: f64, _y: f64) -> Result<(), String> {
        Err(self.err("mouse_move"))
    }

    async fn mouse_click(
        &self,
        _x: f64,
        _y: f64,
        _button: DesktopMouseButton,
        _clicks: u8,
        _modifiers: &[String],
    ) -> Result<(), String> {
        Err(self.err("mouse_click"))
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
        Err(self.err("mouse_drag"))
    }

    async fn mouse_scroll(&self, _x: f64, _y: f64, _dx: f64, _dy: f64) -> Result<(), String> {
        Err(self.err("mouse_scroll"))
    }

    async fn type_text(&self, _text: &str) -> Result<(), String> {
        Err(self.err("type_text"))
    }

    async fn key_press(&self, _key: &str, _modifiers: &[String]) -> Result<(), String> {
        Err(self.err("key_press"))
    }

    async fn key_combo(&self, _keys: &[String]) -> Result<(), String> {
        Err(self.err("key_combo"))
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        Ok(HardwareActivityCounters::default())
    }

    async fn clipboard_read_snapshot(&self) -> Result<ClipboardSnapshot, String> {
        Ok(ClipboardSnapshot::default())
    }

    async fn clipboard_write_with_marker(&self, _t: &str, _m: Option<&str>) -> Result<(), String> {
        Err(self.err("clipboard_write"))
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        Err(self.err("clipboard_clear"))
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        Ok(DriverCapabilities {
            platform: "linux".into(),
            driver_kind: "linux-unsupported".into(),
            input_available: false,
            accessibility_available: false,
            capture_available: false,
            window_lock_supported: false,
            app_launcher_supported: false,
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
        Err(self.err("foreground_identity"))
    }

    async fn direct_invoke(
        &self,
        _control_id: &str,
        _action: &str,
        _window_id: Option<&str>,
        _value: Option<Value>,
    ) -> Result<Value, String> {
        Err(self.err("direct_invoke"))
    }

    async fn set_window_lock(&self, _window_id: Option<&str>) -> Result<WindowLockState, String> {
        Err(self.err("set_window_lock"))
    }

    async fn window_lock_state(&self) -> Result<WindowLockState, String> {
        Ok(WindowLockState {
            locked_window_id: None,
        })
    }

    async fn capture_frame(
        &self,
        _display_id: Option<&str>,
        _window_id: Option<&str>,
        _max_width: Option<u32>,
        _format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        Err(self.err("capture_frame"))
    }

    async fn launch_app(&self, _app_id: &str, _args: &[String]) -> Result<Value, String> {
        Err(self.err("launch_app"))
    }

    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        Ok(DriverDiagnostics {
            platform: "linux".into(),
            driver_kind: "linux-unsupported".into(),
            display_count: 0,
            locked_window_id: None,
            held_modifiers: Vec::new(),
            permissions: json!({ "supported": false }),
            notes: vec![self.reason.clone()],
        })
    }
}

/// Selects the appropriate Linux native driver from an explicit [`EnvSnapshot`].
pub fn select_linux_driver(
    env: &EnvSnapshot,
    data_dir: PathBuf,
    experimental_wlroots: bool,
) -> Arc<dyn DesktopNativeDriver> {
    match detect_linux_session(env) {
        LinuxDesktopBackend::Hyprland => Arc::new(HyprlandDriver::new(env.clone())),
        LinuxDesktopBackend::GnomeWayland => {
            Arc::new(GnomeWaylandDriver::new(data_dir, env.clone()))
        }
        LinuxDesktopBackend::NiriExperimental => Arc::new(WlrootsExperimentalDriver::new(
            WlrootsCompositor::Niri,
            env.clone(),
            experimental_wlroots,
        )),
        LinuxDesktopBackend::SwayExperimental => Arc::new(WlrootsExperimentalDriver::new(
            WlrootsCompositor::Sway,
            env.clone(),
            experimental_wlroots,
        )),
        LinuxDesktopBackend::X11 => Arc::new(X11DesktopDriver::new()),
        LinuxDesktopBackend::Unsupported => Arc::new(UnsupportedLinuxDriver::from_env(env)),
    }
}

/// Selects the Linux native driver using the current process environment.
pub fn default_linux_driver(data_dir: PathBuf) -> Arc<dyn DesktopNativeDriver> {
    let env = EnvSnapshot::from_process_env();
    select_linux_driver(&env, data_dir, env.experimental_wlroots)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_hyprland_gnome_wayland_niri_sway_and_x11_without_shell() {
        let hyprland = EnvSnapshot {
            hyprland_instance_signature: Some("sig-abc123".into()),
            wayland_display: Some("wayland-1".into()),
            display: Some(":0".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            detect_linux_session(&hyprland),
            LinuxDesktopBackend::Hyprland
        );

        let gnome = EnvSnapshot {
            wayland_display: Some("wayland-0".into()),
            xdg_current_desktop: Some("ubuntu:GNOME".into()),
            display: Some(":0".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            detect_linux_session(&gnome),
            LinuxDesktopBackend::GnomeWayland
        );

        let gnome_session = EnvSnapshot {
            wayland_display: Some("wayland-0".into()),
            desktop_session: Some("gnome-wayland".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            detect_linux_session(&gnome_session),
            LinuxDesktopBackend::GnomeWayland
        );

        let niri = EnvSnapshot {
            niri_socket: Some("/run/user/1000/niri.wayland-1.sock".into()),
            wayland_display: Some("wayland-1".into()),
            display: Some(":0".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            detect_linux_session(&niri),
            LinuxDesktopBackend::NiriExperimental
        );

        let sway = EnvSnapshot {
            swaysock: Some("/run/user/1000/sway-ipc.sock".into()),
            wayland_display: Some("wayland-1".into()),
            display: Some(":0".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            detect_linux_session(&sway),
            LinuxDesktopBackend::SwayExperimental
        );

        let x11 = EnvSnapshot {
            display: Some(":0".into()),
            xdg_session_type: Some("x11".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(detect_linux_session(&x11), LinuxDesktopBackend::X11);

        let unknown_wayland = EnvSnapshot {
            wayland_display: Some("wayland-0".into()),
            xdg_current_desktop: Some("KDE".into()),
            display: Some(":0".into()),
            ..EnvSnapshot::default()
        };
        assert_eq!(
            detect_linux_session(&unknown_wayland),
            LinuxDesktopBackend::Unsupported
        );

        assert_eq!(
            detect_linux_session(&EnvSnapshot::default()),
            LinuxDesktopBackend::Unsupported
        );
    }

    #[test]
    fn select_linux_driver_maps_all_backends_and_rejects_shell_helpers() {
        let data_dir = PathBuf::from("/tmp/agistack-select-test");

        let hypr = select_linux_driver(
            &EnvSnapshot {
                hyprland_instance_signature: Some("sig".into()),
                ..EnvSnapshot::default()
            },
            data_dir.clone(),
            false,
        );
        assert_eq!(hypr.driver_kind(), "hyprland");

        let gnome = select_linux_driver(
            &EnvSnapshot {
                wayland_display: Some("wayland-0".into()),
                xdg_current_desktop: Some("GNOME".into()),
                ..EnvSnapshot::default()
            },
            data_dir.clone(),
            false,
        );
        assert_eq!(gnome.driver_kind(), "gnome-wayland");

        let niri = select_linux_driver(
            &EnvSnapshot {
                niri_socket: Some("/run/user/1000/niri.sock".into()),
                ..EnvSnapshot::default()
            },
            data_dir.clone(),
            false,
        );
        assert_eq!(niri.driver_kind(), "niri-experimental");

        let sway = select_linux_driver(
            &EnvSnapshot {
                swaysock: Some("/run/user/1000/sway.sock".into()),
                ..EnvSnapshot::default()
            },
            data_dir.clone(),
            false,
        );
        assert_eq!(sway.driver_kind(), "sway-experimental");

        let x11 = select_linux_driver(
            &EnvSnapshot {
                display: Some(":0".into()),
                ..EnvSnapshot::default()
            },
            data_dir.clone(),
            false,
        );
        assert_eq!(x11.driver_kind(), "x11");

        let unsupported = select_linux_driver(&EnvSnapshot::default(), data_dir, false);
        assert_eq!(unsupported.driver_kind(), "linux-unsupported");

        assert!(SystemLinuxCommandRunner::resolve_fixed_binary("sh").is_err());
        assert!(SystemLinuxCommandRunner::resolve_fixed_binary("bash").is_err());
        assert!(SystemLinuxCommandRunner::resolve_fixed_binary("../hyprctl").is_err());
    }
}
