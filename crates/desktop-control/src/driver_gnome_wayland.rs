//! Linux GNOME Wayland desktop driver via `org.freedesktop.portal.RemoteDesktop`,
//! `org.freedesktop.portal.ScreenCast`, PipeWire, `org.gnome.Mutter.IdleMonitor`,
//! XKB layout check with clipboard `Shift+Insert` fallback, `0o600` atomic
//! `restore_token` persistence, and 90-second idle auto-disconnect.

use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agistack_runtime::DesktopMouseButton;
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::clipboard::{paste_preserving_clipboard, ClipboardBackend, ClipboardSnapshot};
use crate::driver::{
    AppLaunchAllowlist, CapturedFrame, CursorPoint, DesktopControlNode, DesktopNativeDriver,
    DisplayInfo, DriverCapabilities, DriverDiagnostics, ForegroundWindowIdentity,
    HardwareActivityCounters, WindowInfo, WindowLockState,
};
use crate::linux_detect::{EnvSnapshot, LinuxCommandRunner, SystemLinuxCommandRunner};

#[path = "driver_gnome_wayland_portal.rs"]
mod portal;
#[path = "driver_gnome_wayland_session.rs"]
mod session;

use portal::{char_to_ascii_keysym, is_direct_keysym_ascii, map_key_to_xkb_keysym};
pub use portal::{
    parse_gdbus_uint64, parse_gsettings_input_sources, DbusGnomePortalBackend, GnomePortalBackend,
    GnomePortalCapabilities, GnomePortalSessionInfo, MonotonicClock, RestoreTokenStore,
    SystemMonotonicClock, XkbLayoutInfo, GNOME_IDLE_DISCONNECT_TIMEOUT, MUTTER_IDLE_BUS_NAME,
    MUTTER_IDLE_IFACE, MUTTER_IDLE_OBJECT_PATH, PORTAL_BUS_NAME, PORTAL_OBJECT_PATH,
    REMOTE_DESKTOP_IFACE, SCREEN_CAST_IFACE, XKB_KEY_ALT_L, XKB_KEY_CONTROL_L, XKB_KEY_INSERT,
    XKB_KEY_SHIFT_L, XKB_KEY_SUPER_L,
};
use session::{GnomeInner, GnomeInnerClipboard, GnomeState};

const BTN_LEFT: i32 = 0x110;
const BTN_RIGHT: i32 = 0x111;
const BTN_MIDDLE: i32 = 0x112;
const DEFAULT_WATCHDOG_POLL: Duration = Duration::from_secs(5);

/// Linux GNOME Wayland desktop driver.
pub struct GnomeWaylandDriver {
    inner: Arc<GnomeInner>,
}

impl GnomeWaylandDriver {
    pub fn new(data_dir: PathBuf, env: EnvSnapshot) -> Self {
        let runner: Arc<dyn LinuxCommandRunner> = Arc::new(SystemLinuxCommandRunner::new());
        let backend: Arc<dyn GnomePortalBackend> =
            Arc::new(DbusGnomePortalBackend::new(env, runner));
        Self::with_backend_and_clock(data_dir, backend, Arc::new(SystemMonotonicClock::new()))
    }

    pub fn with_backend_and_clock(
        data_dir: PathBuf,
        backend: Arc<dyn GnomePortalBackend>,
        clock: Arc<dyn MonotonicClock>,
    ) -> Self {
        Self::with_backend_clock_and_poll(data_dir, backend, clock, DEFAULT_WATCHDOG_POLL)
    }

    pub fn with_backend_clock_and_poll(
        data_dir: PathBuf,
        backend: Arc<dyn GnomePortalBackend>,
        clock: Arc<dyn MonotonicClock>,
        watchdog_poll: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(GnomeInner {
                token_store: RestoreTokenStore::new(data_dir),
                backend,
                clock,
                idle_timeout_ms: GNOME_IDLE_DISCONNECT_TIMEOUT.as_millis() as u64,
                watchdog_poll,
                session_op_lock: tokio::sync::Mutex::new(()),
                state: StdMutex::new(GnomeState {
                    active_session: None,
                    in_flight_ops: 0,
                    watchdog_running: false,
                    locked_window_id: None,
                    held_modifiers: Vec::new(),
                    held_buttons: Vec::new(),
                    last_cursor: CursorPoint::default(),
                    last_xkb: None,
                    last_mutter_idle_ms: None,
                    clipboard_ownership: None,
                    allowlist: AppLaunchAllowlist::default_platform(),
                }),
            }),
        }
    }

    pub fn restore_token_path(&self) -> PathBuf {
        self.inner.token_store.path().to_path_buf()
    }

    pub fn is_session_active(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_session
            .is_some()
    }

    /// Disconnects the active portal session ONLY if idle for `>= 90s` with no in-flight ops.
    pub async fn check_and_disconnect_if_idle(&self) -> Result<bool, String> {
        let _guard = self.inner.session_op_lock.lock().await;
        self.inner.check_and_disconnect_locked().await
    }

    fn button_code(button: DesktopMouseButton) -> i32 {
        match button {
            DesktopMouseButton::Left => BTN_LEFT,
            DesktopMouseButton::Right => BTN_RIGHT,
            DesktopMouseButton::Middle => BTN_MIDDLE,
        }
    }

    async fn move_pointer_on_session(
        &self,
        session: &GnomePortalSessionInfo,
        x: f64,
        y: f64,
    ) -> Result<(), String> {
        let node_id = session.pipewire_node_id.unwrap_or(0);
        self.inner
            .backend
            .notify_pointer_motion_absolute(&session.session_handle, node_id, x, y)
            .await?;
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.last_cursor = CursorPoint { x, y };
        Ok(())
    }

    async fn click_in_place_on_session(
        &self,
        session: &GnomePortalSessionInfo,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        let mod_syms = modifiers
            .iter()
            .map(|m| map_key_to_xkb_keysym(m))
            .collect::<Result<Vec<_>, _>>()?;
        let pressed = self
            .inner
            .press_keysyms_tracked(&session.session_handle, &mod_syms)
            .await?;

        let code = Self::button_code(button);
        let repeat = clicks.clamp(1, 3);
        let mut click_res = Ok(());
        for _ in 0..repeat {
            if let Err(err) = self
                .inner
                .press_pointer_button_tracked(&session.session_handle, code)
                .await
            {
                click_res = Err(err);
                break;
            }
            if let Err(err) = self
                .inner
                .release_pointer_button_tracked(&session.session_handle, code)
                .await
            {
                click_res = Err(err);
                break;
            }
        }

        self.inner
            .release_keysyms_tracked(&session.session_handle, &pressed)
            .await;
        click_res
    }
}

#[async_trait]
impl DesktopNativeDriver for GnomeWaylandDriver {
    fn platform(&self) -> &'static str {
        "linux"
    }

    fn driver_kind(&self) -> &'static str {
        "gnome-wayland"
    }

    async fn mouse_move(&self, x: f64, y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("mouse_move coordinates must be finite".into());
        }
        let lease = self.inner.ensure_session_lease().await?;
        self.move_pointer_on_session(&lease.session, x, y).await
    }

    async fn mouse_click(
        &self,
        x: f64,
        y: f64,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("mouse_click coordinates must be finite".into());
        }
        let lease = self.inner.ensure_session_lease().await?;
        self.move_pointer_on_session(&lease.session, x, y).await?;
        self.click_in_place_on_session(&lease.session, button, clicks, modifiers)
            .await
    }

    async fn mouse_click_in_place(
        &self,
        button: DesktopMouseButton,
        clicks: u8,
        modifiers: &[String],
    ) -> Result<(), String> {
        let lease = self.inner.ensure_session_lease().await?;
        self.click_in_place_on_session(&lease.session, button, clicks, modifiers)
            .await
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
        if !from_x.is_finite() || !from_y.is_finite() || !to_x.is_finite() || !to_y.is_finite() {
            return Err("mouse_drag coordinates must be finite".into());
        }
        let lease = self.inner.ensure_session_lease().await?;
        let code = Self::button_code(button);
        self.move_pointer_on_session(&lease.session, from_x, from_y)
            .await?;
        self.inner
            .press_pointer_button_tracked(&lease.session.session_handle, code)
            .await?;
        let move_res = self
            .move_pointer_on_session(&lease.session, to_x, to_y)
            .await;
        let up_res = self
            .inner
            .release_pointer_button_tracked(&lease.session.session_handle, code)
            .await;
        move_res?;
        up_res
    }

    async fn mouse_scroll(&self, x: f64, y: f64, delta_x: f64, delta_y: f64) -> Result<(), String> {
        if !x.is_finite() || !y.is_finite() || !delta_x.is_finite() || !delta_y.is_finite() {
            return Err("scroll coordinates and deltas must be finite".into());
        }
        let lease = self.inner.ensure_session_lease().await?;
        self.move_pointer_on_session(&lease.session, x, y).await?;
        self.inner
            .backend
            .notify_pointer_axis(&lease.session.session_handle, delta_x, delta_y)
            .await
    }

    async fn mouse_scroll_in_place(&self, delta_x: f64, delta_y: f64) -> Result<(), String> {
        if !delta_x.is_finite() || !delta_y.is_finite() {
            return Err("scroll deltas must be finite".into());
        }
        let lease = self.inner.ensure_session_lease().await?;
        self.inner
            .backend
            .notify_pointer_axis(&lease.session.session_handle, delta_x, delta_y)
            .await
    }

    async fn type_text(&self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let lease = self.inner.ensure_session_lease().await?;
        let xkb = self
            .inner
            .backend
            .active_xkb_layout()
            .await
            .unwrap_or_default();
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.last_xkb = Some(xkb.clone());
        }

        if xkb.is_ascii_safe() && is_direct_keysym_ascii(text) {
            for ch in text.chars() {
                let sym = char_to_ascii_keysym(ch);
                self.inner
                    .backend
                    .notify_keyboard_keysym(&lease.session.session_handle, sym, true)
                    .await?;
                self.inner
                    .backend
                    .notify_keyboard_keysym(&lease.session.session_handle, sym, false)
                    .await?;
            }
        } else {
            let clip_backend: Arc<dyn ClipboardBackend> =
                Arc::new(GnomeInnerClipboard(Arc::clone(&self.inner)));
            let inner_paste = Arc::clone(&self.inner);
            let handle_paste = lease.session.session_handle.clone();
            paste_preserving_clipboard(clip_backend, text, || async move {
                inner_paste.send_shift_insert(&handle_paste).await
            })
            .await?;
        }
        Ok(())
    }

    async fn key_press(&self, key: &str, modifiers: &[String]) -> Result<(), String> {
        let mut chord = modifiers.to_vec();
        chord.push(key.to_string());
        self.key_combo(&chord).await
    }

    async fn key_combo(&self, keys: &[String]) -> Result<(), String> {
        if keys.is_empty() {
            return Err("key_combo requires at least one key".into());
        }
        let lease = self.inner.ensure_session_lease().await?;
        let syms = keys
            .iter()
            .map(|k| map_key_to_xkb_keysym(k))
            .collect::<Result<Vec<_>, _>>()?;
        let pressed = self
            .inner
            .press_keysyms_tracked(&lease.session.session_handle, &syms)
            .await?;
        self.inner
            .release_keysyms_tracked(&lease.session.session_handle, &pressed)
            .await;
        Ok(())
    }

    async fn release_all_modifiers(&self) -> Result<(), String> {
        let (buttons_to_release, syms_to_release) = {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            let buttons = std::mem::take(&mut st.held_buttons);
            let mut syms = std::mem::take(&mut st.held_modifiers);
            for default_sym in [
                XKB_KEY_SHIFT_L,
                XKB_KEY_CONTROL_L,
                XKB_KEY_ALT_L,
                XKB_KEY_SUPER_L,
            ] {
                if !syms.contains(&default_sym) {
                    syms.push(default_sym);
                }
            }
            (buttons, syms)
        };
        if let Some(lease) = self.inner.try_acquire_existing_lease().await {
            for code in buttons_to_release.into_iter().rev() {
                let _ = self
                    .inner
                    .backend
                    .notify_pointer_button(&lease.session.session_handle, code, false)
                    .await;
            }
            for sym in syms_to_release {
                let _ = self
                    .inner
                    .backend
                    .notify_keyboard_keysym(&lease.session.session_handle, sym, false)
                    .await;
            }
        }
        Ok(())
    }

    async fn hardware_activity_counters(&self) -> Result<HardwareActivityCounters, String> {
        let cursor = self
            .inner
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
        let text = self.inner.backend.clipboard_read().await?;
        let ownership_marker = self.inner.resolve_clipboard_ownership(text.as_deref());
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
        self.inner.backend.clipboard_write(text).await?;
        self.inner.record_clipboard_ownership(text, marker);
        Ok(())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        self.inner.record_clipboard_ownership("", None);
        self.inner.backend.clipboard_clear().await
    }

    async fn capabilities(&self) -> Result<DriverCapabilities, String> {
        let caps = self.inner.backend.portal_capabilities().await;
        Ok(DriverCapabilities {
            platform: "linux".into(),
            driver_kind: "gnome-wayland".into(),
            input_available: caps.remote_desktop,
            accessibility_available: false,
            capture_available: caps.screen_cast && caps.pipewire_capture,
            window_lock_supported: true,
            app_launcher_supported: true,
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        self.inner.backend.list_displays().await
    }

    async fn list_windows(&self, include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        self.inner.backend.list_windows(include_minimized).await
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
        self.inner.backend.foreground_identity().await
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
        Err("AT-SPI direct control invoke is unavailable on this GNOME Wayland host".into())
    }

    async fn set_window_lock(&self, window_id: Option<&str>) -> Result<WindowLockState, String> {
        let locked_window_id = window_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.locked_window_id = locked_window_id.clone();
        Ok(WindowLockState { locked_window_id })
    }

    async fn window_lock_state(&self) -> Result<WindowLockState, String> {
        let locked_window_id = self
            .inner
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
        let lease = self.inner.ensure_session_lease().await?;
        let node_id = lease
            .session
            .pipewire_node_id
            .ok_or_else(|| "GNOME ScreenCast session has no PipeWire stream node".to_string())?;
        self.inner
            .backend
            .capture_pipewire_frame(node_id, display_id, window_id, format)
            .await
    }

    async fn launch_app(&self, app_id: &str, args: &[String]) -> Result<Value, String> {
        let validated = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.allowlist.validate(app_id, args)?
        };
        let pid = self.inner.backend.spawn_allowlisted(&validated)?;
        Ok(json!({
            "launched": true,
            "pid": pid,
            "app_id": validated.app_id,
            "executable": validated.executable.to_string_lossy(),
        }))
    }

    async fn diagnostics(&self) -> Result<DriverDiagnostics, String> {
        let displays = self.list_displays().await.unwrap_or_default();
        let caps = self.inner.backend.portal_capabilities().await;
        let (
            locked_window_id,
            held_modifiers,
            session_active,
            in_flight_ops,
            last_xkb,
            mutter_idle,
        ) = {
            let st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            (
                st.locked_window_id.clone(),
                st.held_modifiers
                    .iter()
                    .map(|k| format!("0x{k:x}"))
                    .collect(),
                st.active_session.is_some(),
                st.in_flight_ops,
                st.last_xkb
                    .as_ref()
                    .map(|x| format!("{}:{}", x.source_type, x.layout)),
                st.last_mutter_idle_ms,
            )
        };
        Ok(DriverDiagnostics {
            platform: "linux".into(),
            driver_kind: "gnome-wayland".into(),
            display_count: displays.len(),
            locked_window_id,
            held_modifiers,
            permissions: json!({
                "remote_desktop_portal": caps.remote_desktop,
                "screen_cast_portal": caps.screen_cast,
                "pipewire_capture": caps.pipewire_capture,
                "mutter_idle_monitor": caps.idle_monitor,
                "session_active": session_active,
                "in_flight_ops": in_flight_ops,
                "last_mutter_idle_ms": mutter_idle,
                "restore_token_present": self.inner.token_store.exists_safe(),
                "idle_disconnect_secs": GNOME_IDLE_DISCONNECT_TIMEOUT.as_secs(),
                "last_xkb_layout": last_xkb,
            }),
            notes: vec!["Linux GNOME Wayland RemoteDesktop/ScreenCast portal driver".into()],
        })
    }
}

#[cfg(test)]
#[path = "driver_gnome_wayland_tests.rs"]
mod tests;

#[cfg(test)]
mod drag_cancel_tests {
    use tokio::sync::Notify;

    use super::*;
    use crate::arbiter::DesktopHardwareArbiter;
    use crate::driver::ValidatedAppLaunch;

    struct DragCancelPortalBackend {
        motion_count: StdMutex<usize>,
        second_motion_entered: Arc<Notify>,
        second_motion_release: Arc<Notify>,
        button_events: StdMutex<Vec<(i32, bool)>>,
    }

    #[async_trait]
    impl GnomePortalBackend for DragCancelPortalBackend {
        async fn portal_capabilities(&self) -> GnomePortalCapabilities {
            GnomePortalCapabilities {
                remote_desktop: true,
                screen_cast: true,
                pipewire_capture: true,
                idle_monitor: true,
            }
        }
        async fn open_session(
            &self,
            _restore_token: Option<&str>,
        ) -> Result<GnomePortalSessionInfo, String> {
            Ok(GnomePortalSessionInfo {
                session_handle: "/session/drag-1".into(),
                pipewire_node_id: Some(7),
                stream_width: 1920,
                stream_height: 1080,
                restore_token: None,
            })
        }
        async fn close_session(&self, _session_handle: &str) -> Result<(), String> {
            Ok(())
        }
        async fn notify_pointer_motion_absolute(
            &self,
            _session_handle: &str,
            _stream_node_id: u32,
            _x: f64,
            _y: f64,
        ) -> Result<(), String> {
            let count = {
                let mut g = self.motion_count.lock().unwrap();
                *g += 1;
                *g
            };
            if count == 2 {
                self.second_motion_entered.notify_one();
                self.second_motion_release.notified().await;
            }
            Ok(())
        }
        async fn notify_pointer_button(
            &self,
            _session_handle: &str,
            button_code: i32,
            pressed: bool,
        ) -> Result<(), String> {
            self.button_events
                .lock()
                .unwrap()
                .push((button_code, pressed));
            Ok(())
        }
        async fn notify_pointer_axis(
            &self,
            _session_handle: &str,
            _dx: f64,
            _dy: f64,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn notify_keyboard_keysym(
            &self,
            _session_handle: &str,
            _keysym: u32,
            _pressed: bool,
        ) -> Result<(), String> {
            Ok(())
        }
        async fn mutter_idle_time_ms(&self) -> Result<u64, String> {
            Ok(0)
        }
        async fn active_xkb_layout(&self) -> Result<XkbLayoutInfo, String> {
            Ok(XkbLayoutInfo::xkb("us"))
        }
        async fn capture_pipewire_frame(
            &self,
            _node_id: u32,
            _display_id: Option<&str>,
            _window_id: Option<&str>,
            _format: Option<&str>,
        ) -> Result<CapturedFrame, String> {
            Err("unused".into())
        }
        async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
            Ok(Vec::new())
        }
        async fn list_windows(&self, _include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
            Ok(Vec::new())
        }
        async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String> {
            Err("unused".into())
        }
        async fn clipboard_read(&self) -> Result<Option<String>, String> {
            Ok(None)
        }
        async fn clipboard_write(&self, _text: &str) -> Result<(), String> {
            Ok(())
        }
        async fn clipboard_clear(&self) -> Result<(), String> {
            Ok(())
        }
        fn spawn_allowlisted(&self, _validated: &ValidatedAppLaunch) -> Result<u32, String> {
            Ok(1)
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gnome_wayland_cancelled_drag_releases_pressed_pointer_button_before_unlock() {
        let data_dir =
            std::env::temp_dir().join(format!("agistack-gnome-drag-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&data_dir).unwrap();
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let backend = Arc::new(DragCancelPortalBackend {
            motion_count: StdMutex::new(0),
            second_motion_entered: Arc::clone(&entered),
            second_motion_release: Arc::clone(&release),
            button_events: StdMutex::new(Vec::new()),
        });
        let driver = Arc::new(GnomeWaylandDriver::with_backend_and_clock(
            data_dir.clone(),
            Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
            Arc::new(SystemMonotonicClock::new()),
        ));
        let arbiter = Arc::new(DesktopHardwareArbiter::new());

        let drv_op = Arc::clone(&driver);
        let drv_rel = Arc::clone(&driver);
        let arb_task = Arc::clone(&arbiter);
        let handle = tokio::spawn(async move {
            arb_task
                .run_with_epoch_guard(
                    move |_epoch| async move {
                        drv_op
                            .mouse_drag(10.0, 10.0, 200.0, 200.0, DesktopMouseButton::Left, None)
                            .await
                    },
                    move || async move {
                        let _ = drv_rel.release_all_modifiers().await;
                    },
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .expect("drag should enter second motion after button press");
        arbiter.bump_epoch();
        let res = tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("cancelled drag should return promptly")
            .unwrap();
        assert!(res.is_err());

        let events = backend.button_events.lock().unwrap().clone();
        assert_eq!(
            events,
            vec![(BTN_LEFT, true), (BTN_LEFT, false)],
            "cancelled drag must release pressed pointer button before unlocking arbiter"
        );
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
