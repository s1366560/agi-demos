//! Unified Desktop Hardware & Epoch Arbiter, single-use Consent Token Registry,
//! Electron Surface Bridge WS client, and native OS drivers behind
//! [`agistack_runtime::ScopedDesktopPort`].

pub mod arbiter;
pub mod bridge_client;
pub mod clipboard;
pub mod consent;
pub mod driver;
pub mod driver_fake;
#[cfg(target_os = "linux")]
pub mod driver_gnome_wayland;
#[cfg(target_os = "linux")]
pub mod driver_hyprland;
#[cfg(any(target_os = "macos", test))]
pub mod driver_macos;
#[cfg(target_os = "windows")]
pub mod driver_windows;
#[cfg(target_os = "linux")]
pub mod driver_wlroots_experimental;
#[cfg(any(target_os = "linux", test))]
pub mod driver_x11;
#[cfg(target_os = "linux")]
pub mod linux_detect;
pub mod port;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) mod process_guard;

pub use arbiter::DesktopHardwareArbiter;
pub use bridge_client::{
    FakeSurfaceBridge, NoopUnavailableBridge, SurfaceBridgeClient, SurfaceBridgeNotification,
    SurfaceBridgeTransport, SURFACE_BRIDGE_PATH,
};
pub use clipboard::{
    paste_preserving_clipboard, ClipboardBackend, ClipboardGuard, ClipboardRestoreOutcome,
    ClipboardSnapshot,
};
pub use consent::{AudioMuteGuard, ConsentTokenRegistry};
pub use driver::{
    crop_captured_frame, default_native_driver, filter_password_controls, with_borrowed_cursor,
    with_borrowed_cursor_threshold, AppLaunchAllowlist, CapturedFrame, ControlBounds,
    CursorBorrowResult, CursorPoint, DesktopControlNode, DesktopNativeDriver, DisplayInfo,
    DriverCapabilities, DriverClipboardAdapter, DriverDiagnostics, ForegroundWindowIdentity,
    HardwareActivityCounters, ValidatedAppLaunch, WindowInfo, WindowLockState,
    ALLOWED_LAUNCH_ENV_VARS,
};
pub use driver_fake::{FakeDesktopAction, FakeDesktopDriver};
#[cfg(target_os = "linux")]
pub use driver_gnome_wayland::{
    DbusGnomePortalBackend, GnomePortalBackend, GnomePortalCapabilities, GnomePortalSessionInfo,
    GnomeWaylandDriver, MonotonicClock, RestoreTokenStore, SystemMonotonicClock, XkbLayoutInfo,
    GNOME_IDLE_DISCONNECT_TIMEOUT,
};
#[cfg(target_os = "linux")]
pub use driver_hyprland::HyprlandDriver;
#[cfg(target_os = "linux")]
pub use driver_wlroots_experimental::{WlrootsCompositor, WlrootsExperimentalDriver};
#[cfg(target_os = "linux")]
pub use linux_detect::{
    default_linux_driver, detect_linux_session, select_linux_driver, EnvSnapshot,
    LinuxCommandRunner, LinuxDesktopBackend, SystemLinuxCommandRunner, UnsupportedLinuxDriver,
    GNOME_WAYLAND_ENV_ALLOWLIST, HYPRLAND_ENV_ALLOWLIST, WLROOTS_ENV_ALLOWLIST,
};
pub use port::events::{
    normalize_bridge_displays, TOPIC_DESKTOP_EPOCH_BUMPED, TOPIC_DESKTOP_SURFACE_HOTKEY,
    TOPIC_DESKTOP_SURFACE_TRAY_ASK,
};
pub use port::DesktopControlPort;
