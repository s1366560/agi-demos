//! Unit tests for [`GnomeWaylandDriver`]: 0o600 atomic restore_token persistence,
//! symlink/permission hardening, 90-second idle auto-disconnect, in-flight op
//! protection, non-thrashing active capture under Mutter idle, stale close recovery,
//! non-ASCII XKB clipboard `Shift+Insert` fallback, honest `DbusGnomePortalBackend`,
//! `gdbus --` option termination, explicit UTF-8 clipboard MIME, and parsers.

use std::fs::{self, Permissions};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use async_trait::async_trait;
use tokio::sync::Notify;

use super::*;
use crate::driver::ValidatedAppLaunch;
use crate::linux_detect::{EnvSnapshot, LinuxCommandRunner, WAYLAND_CLIPBOARD_TEXT_MIME};

struct FakeClock {
    now: AtomicU64,
}

impl FakeClock {
    fn new(start_ms: u64) -> Self {
        Self {
            now: AtomicU64::new(start_ms),
        }
    }

    fn advance_secs(&self, secs: u64) {
        self.now.fetch_add(secs * 1000, Ordering::SeqCst);
    }
}

impl MonotonicClock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum MockPortalCall {
    OpenSession { restore_token: Option<String> },
    CloseSession { handle: String },
    Keysym { keysym: u32, pressed: bool },
    ClipboardWrite { text: String },
    ClipboardClear,
}

struct MockPortalState {
    next_session_num: u32,
    next_restore_token: Option<String>,
    idle_ms: u64,
    xkb_layout: XkbLayoutInfo,
    clipboard: Option<String>,
    fail_close_once: bool,
    calls: Vec<MockPortalCall>,
}

struct MockGnomePortalBackend {
    state: StdMutex<MockPortalState>,
    capture_entered: Option<Arc<Notify>>,
    capture_release: Option<Arc<Notify>>,
}

impl MockGnomePortalBackend {
    fn new(xkb_layout: XkbLayoutInfo, restore_token: Option<&str>) -> Self {
        Self {
            state: StdMutex::new(MockPortalState {
                next_session_num: 1,
                next_restore_token: restore_token.map(str::to_owned),
                idle_ms: 0,
                xkb_layout,
                clipboard: None,
                fail_close_once: false,
                calls: Vec::new(),
            }),
            capture_entered: None,
            capture_release: None,
        }
    }

    fn with_capture_barrier(mut self, entered: Arc<Notify>, release: Arc<Notify>) -> Self {
        self.capture_entered = Some(entered);
        self.capture_release = Some(release);
        self
    }

    fn set_idle_ms(&self, ms: u64) {
        self.state.lock().unwrap().idle_ms = ms;
    }

    fn set_xkb_layout(&self, layout: XkbLayoutInfo) {
        self.state.lock().unwrap().xkb_layout = layout;
    }

    fn set_fail_close_once(&self, fail: bool) {
        self.state.lock().unwrap().fail_close_once = fail;
    }

    fn set_clipboard(&self, text: Option<&str>) {
        self.state.lock().unwrap().clipboard = text.map(str::to_owned);
    }

    fn clipboard(&self) -> Option<String> {
        self.state.lock().unwrap().clipboard.clone()
    }

    fn calls(&self) -> Vec<MockPortalCall> {
        self.state.lock().unwrap().calls.clone()
    }

    fn clear_calls(&self) {
        self.state.lock().unwrap().calls.clear();
    }
}

#[async_trait]
impl GnomePortalBackend for MockGnomePortalBackend {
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
        restore_token: Option<&str>,
    ) -> Result<GnomePortalSessionInfo, String> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(MockPortalCall::OpenSession {
            restore_token: restore_token.map(str::to_owned),
        });
        let num = st.next_session_num;
        st.next_session_num += 1;
        let token = st.next_restore_token.clone();
        Ok(GnomePortalSessionInfo {
            session_handle: format!("/org/freedesktop/portal/desktop/session/test/{num}"),
            pipewire_node_id: Some(42),
            stream_width: 1920,
            stream_height: 1080,
            restore_token: token,
        })
    }

    async fn close_session(&self, session_handle: &str) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.calls.push(MockPortalCall::CloseSession {
            handle: session_handle.to_string(),
        });
        if st.fail_close_once {
            st.fail_close_once = false;
            return Err("org.freedesktop.DBus.Error.UnknownObject: stale session".into());
        }
        Ok(())
    }

    async fn notify_pointer_motion_absolute(
        &self,
        _session_handle: &str,
        _stream_node_id: u32,
        _x: f64,
        _y: f64,
    ) -> Result<(), String> {
        Ok(())
    }

    async fn notify_pointer_button(
        &self,
        _session_handle: &str,
        _button_code: i32,
        _pressed: bool,
    ) -> Result<(), String> {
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
        keysym: u32,
        pressed: bool,
    ) -> Result<(), String> {
        self.state
            .lock()
            .unwrap()
            .calls
            .push(MockPortalCall::Keysym { keysym, pressed });
        Ok(())
    }

    async fn mutter_idle_time_ms(&self) -> Result<u64, String> {
        Ok(self.state.lock().unwrap().idle_ms)
    }

    async fn active_xkb_layout(&self) -> Result<XkbLayoutInfo, String> {
        Ok(self.state.lock().unwrap().xkb_layout.clone())
    }

    async fn capture_pipewire_frame(
        &self,
        _node_id: u32,
        display_id: Option<&str>,
        window_id: Option<&str>,
        _format: Option<&str>,
    ) -> Result<CapturedFrame, String> {
        if let (Some(entered), Some(release)) = (&self.capture_entered, &self.capture_release) {
            entered.notify_one();
            release.notified().await;
        }
        Ok(CapturedFrame {
            mime_type: "image/png".into(),
            width: 4,
            height: 4,
            data_base64: String::new(),
            display_id: display_id.map(str::to_owned),
            window_id: window_id.map(str::to_owned),
        })
    }

    async fn list_displays(&self) -> Result<Vec<DisplayInfo>, String> {
        Ok(Vec::new())
    }

    async fn list_windows(&self, _include_minimized: bool) -> Result<Vec<WindowInfo>, String> {
        Ok(Vec::new())
    }

    async fn foreground_identity(&self) -> Result<ForegroundWindowIdentity, String> {
        Ok(ForegroundWindowIdentity::new(
            "win-1",
            "org.gnome.TextEditor",
            "Notes",
            100,
        ))
    }

    async fn clipboard_read(&self) -> Result<Option<String>, String> {
        Ok(self.state.lock().unwrap().clipboard.clone())
    }

    async fn clipboard_write(&self, text: &str) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.clipboard = Some(text.to_string());
        st.calls.push(MockPortalCall::ClipboardWrite {
            text: text.to_string(),
        });
        Ok(())
    }

    async fn clipboard_clear(&self) -> Result<(), String> {
        let mut st = self.state.lock().unwrap();
        st.clipboard = None;
        st.calls.push(MockPortalCall::ClipboardClear);
        Ok(())
    }

    fn spawn_allowlisted(&self, _validated: &ValidatedAppLaunch) -> Result<u32, String> {
        Ok(999)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedDbusCmd {
    program: String,
    args: Vec<String>,
}

struct MockDbusRunner {
    cmds: StdMutex<Vec<RecordedDbusCmd>>,
}

impl MockDbusRunner {
    fn new() -> Self {
        Self {
            cmds: StdMutex::new(Vec::new()),
        }
    }

    fn cmds(&self) -> Vec<RecordedDbusCmd> {
        self.cmds.lock().unwrap().clone()
    }
}

#[async_trait]
impl LinuxCommandRunner for MockDbusRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        _env: &[(String, String)],
        _timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        self.cmds.lock().unwrap().push(RecordedDbusCmd {
            program: program.to_string(),
            args: args.to_vec(),
        });
        if program == "wl-paste" {
            Ok(b"hello".to_vec())
        } else {
            Ok(Vec::new())
        }
    }

    async fn run_with_stdin(
        &self,
        program: &str,
        args: &[String],
        _stdin: &[u8],
        _env: &[(String, String)],
        _timeout: Duration,
    ) -> Result<(), String> {
        self.cmds.lock().unwrap().push(RecordedDbusCmd {
            program: program.to_string(),
            args: args.to_vec(),
        });
        Ok(())
    }

    fn binary_available(&self, _program: &str) -> bool {
        true
    }

    fn spawn_allowlisted(&self, _validated: &ValidatedAppLaunch) -> Result<u32, String> {
        Ok(123)
    }
}

#[tokio::test]
async fn gnome_wayland_persists_restore_token_with_0600_mode_and_disconnects_after_90s_idle() {
    let data_dir = std::env::temp_dir().join(format!("agistack-gnome-t8-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&data_dir).unwrap();

    let clock = Arc::new(FakeClock::new(1_000));
    let backend = Arc::new(MockGnomePortalBackend::new(
        XkbLayoutInfo::xkb("us"),
        Some("tok-secret-restore-1"),
    ));
    let driver = GnomeWaylandDriver::with_backend_and_clock(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::clone(&clock) as Arc<dyn MonotonicClock>,
    );

    driver.mouse_move(120.0, 240.0).await.unwrap();
    assert!(driver.is_session_active());

    let token_path = driver.restore_token_path();
    assert!(token_path.is_file());
    let mode = fs::metadata(&token_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);
    assert_eq!(
        fs::read_to_string(&token_path).unwrap().trim(),
        "tok-secret-restore-1"
    );

    let diag = driver.diagnostics().await.unwrap();
    assert!(!diag
        .permissions
        .to_string()
        .contains("tok-secret-restore-1"));
    assert_eq!(
        diag.permissions.get("restore_token_present"),
        Some(&json!(true))
    );

    clock.advance_secs(89);
    backend.set_idle_ms(89_000);
    assert!(!driver.check_and_disconnect_if_idle().await.unwrap());
    assert!(driver.is_session_active());

    clock.advance_secs(1);
    backend.set_idle_ms(90_000);
    assert!(driver.check_and_disconnect_if_idle().await.unwrap());
    assert!(!driver.is_session_active());
    assert!(backend
        .calls()
        .iter()
        .any(|c| matches!(c, MockPortalCall::CloseSession { .. })));

    backend.set_idle_ms(0);
    driver.mouse_move(10.0, 20.0).await.unwrap();
    assert!(backend.calls().contains(&MockPortalCall::OpenSession {
        restore_token: Some("tok-secret-restore-1".into()),
    }));

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn gnome_wayland_falls_back_to_clipboard_shift_insert_on_non_ascii_xkb() {
    let data_dir =
        std::env::temp_dir().join(format!("agistack-gnome-xkb-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&data_dir).unwrap();

    let clock = Arc::new(FakeClock::new(1_000));
    let backend = Arc::new(MockGnomePortalBackend::new(XkbLayoutInfo::xkb("ru"), None));
    backend.set_clipboard(Some("user-original-clipboard"));
    let driver = GnomeWaylandDriver::with_backend_and_clock(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::clone(&clock) as Arc<dyn MonotonicClock>,
    );

    driver.type_text("hello").await.unwrap();

    let calls = backend.calls();
    assert!(calls.contains(&MockPortalCall::ClipboardWrite {
        text: "hello".into(),
    }));
    assert!(calls.contains(&MockPortalCall::Keysym {
        keysym: XKB_KEY_SHIFT_L,
        pressed: true,
    }));
    assert!(calls.contains(&MockPortalCall::Keysym {
        keysym: XKB_KEY_INSERT,
        pressed: true,
    }));
    assert!(calls.contains(&MockPortalCall::Keysym {
        keysym: XKB_KEY_INSERT,
        pressed: false,
    }));
    assert!(calls.contains(&MockPortalCall::Keysym {
        keysym: XKB_KEY_SHIFT_L,
        pressed: false,
    }));
    assert_eq!(
        backend.clipboard().as_deref(),
        Some("user-original-clipboard"),
        "original user clipboard must be restored after Shift+Insert fallback"
    );

    backend.clear_calls();
    backend.set_xkb_layout(XkbLayoutInfo::xkb("us"));
    driver.type_text("ab").await.unwrap();
    let ascii_calls = backend.calls();
    assert!(!ascii_calls
        .iter()
        .any(|c| matches!(c, MockPortalCall::ClipboardWrite { .. })));
    assert!(ascii_calls.contains(&MockPortalCall::Keysym {
        keysym: 'a' as u32,
        pressed: true,
    }));
    assert!(ascii_calls.contains(&MockPortalCall::Keysym {
        keysym: 'b' as u32,
        pressed: false,
    }));

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn dbus_gnome_portal_backend_is_honest_uses_double_dash_and_utf8_clipboard_mime() {
    let env = EnvSnapshot {
        wayland_display: Some("wayland-0".into()),
        dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".into()),
        xdg_runtime_dir: Some("/run/user/1000".into()),
        ..EnvSnapshot::default()
    };
    let runner = Arc::new(MockDbusRunner::new());
    let backend = Arc::new(DbusGnomePortalBackend::new(
        env,
        Arc::clone(&runner) as Arc<dyn LinuxCommandRunner>,
    ));

    let portal_caps = backend.portal_capabilities().await;
    assert!(!portal_caps.remote_desktop);
    assert!(!portal_caps.screen_cast);
    assert!(!portal_caps.pipewire_capture);

    let data_dir =
        std::env::temp_dir().join(format!("agistack-gnome-dbus-{}", uuid::Uuid::new_v4()));
    let driver = GnomeWaylandDriver::with_backend_and_clock(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::new(SystemMonotonicClock::new()),
    );
    let caps = driver.capabilities().await.unwrap();
    assert!(!caps.input_available);
    assert!(!caps.capture_available);

    // open_session fails closed with ZERO orphan D-Bus calls.
    assert!(backend.open_session(None).await.is_err());
    assert!(
        runner.cmds().is_empty(),
        "open_session must fail closed without firing CreateSession on D-Bus"
    );

    // Negative coordinates and scroll deltas are protected by `--` before positional args.
    let session_path = "/org/freedesktop/portal/desktop/session/u/1";
    backend
        .notify_pointer_motion_absolute(session_path, 42, -120.5, -40.0)
        .await
        .unwrap();
    backend
        .notify_pointer_axis(session_path, -3.0, -5.0)
        .await
        .unwrap();
    backend.clipboard_write("hello").await.unwrap();
    assert_eq!(
        backend.clipboard_read().await.unwrap().as_deref(),
        Some("hello")
    );

    let cmds = runner.cmds();
    assert_eq!(cmds[0].program, "gdbus");
    let dd_idx = cmds[0].args.iter().position(|a| a == "--").unwrap();
    assert_eq!(cmds[0].args[dd_idx - 2], "--method");
    assert_eq!(cmds[0].args[dd_idx + 1], session_path);
    assert_eq!(cmds[0].args[dd_idx + 4], "-120.500");
    assert_eq!(cmds[0].args[dd_idx + 5], "-40.000");

    assert_eq!(cmds[1].program, "gdbus");
    let dd_axis = cmds[1].args.iter().position(|a| a == "--").unwrap();
    assert_eq!(cmds[1].args[dd_axis + 3], "-3.000");
    assert_eq!(cmds[1].args[dd_axis + 4], "-5.000");

    assert_eq!(cmds[2].program, "wl-copy");
    assert_eq!(cmds[2].args, vec!["--type", WAYLAND_CLIPBOARD_TEXT_MIME]);
    assert_eq!(cmds[3].program, "wl-paste");
    assert_eq!(
        cmds[3].args,
        vec!["--no-newline", "--type", WAYLAND_CLIPBOARD_TEXT_MIME]
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn gnome_wayland_in_flight_op_blocks_idle_disconnect_and_preserves_session() {
    let data_dir =
        std::env::temp_dir().join(format!("agistack-gnome-inflight-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&data_dir).unwrap();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let clock = Arc::new(FakeClock::new(1_000));
    let backend = Arc::new(
        MockGnomePortalBackend::new(XkbLayoutInfo::xkb("us"), Some("tok-inflight"))
            .with_capture_barrier(Arc::clone(&entered), Arc::clone(&release)),
    );
    let driver = Arc::new(GnomeWaylandDriver::with_backend_and_clock(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::clone(&clock) as Arc<dyn MonotonicClock>,
    ));

    let drv_task = Arc::clone(&driver);
    let op_handle =
        tokio::spawn(async move { drv_task.capture_frame(None, None, None, None).await });
    entered.notified().await;

    // Even if 120s passes while the portal op is in flight, idle disconnect MUST NOT tear down.
    clock.advance_secs(120);
    backend.set_idle_ms(120_000);
    assert!(!driver.check_and_disconnect_if_idle().await.unwrap());
    assert!(driver.is_session_active());
    assert!(!backend
        .calls()
        .iter()
        .any(|c| matches!(c, MockPortalCall::CloseSession { .. })));

    release.notify_one();
    op_handle.await.unwrap().unwrap();

    // Dropping the in-flight lease refreshes last_activity_ms, so still active right after completion.
    assert!(!driver.check_and_disconnect_if_idle().await.unwrap());
    assert!(driver.is_session_active());

    // After 90s with zero in-flight ops, idle disconnect succeeds cleanly.
    clock.advance_secs(90);
    assert!(driver.check_and_disconnect_if_idle().await.unwrap());
    assert!(!driver.is_session_active());

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn gnome_wayland_active_capture_does_not_thrash_when_mutter_idle_exceeds_90s() {
    let data_dir =
        std::env::temp_dir().join(format!("agistack-gnome-thrash-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&data_dir).unwrap();

    let clock = Arc::new(FakeClock::new(1_000));
    let backend = Arc::new(MockGnomePortalBackend::new(
        XkbLayoutInfo::xkb("us"),
        Some("tok-active"),
    ));
    let driver = GnomeWaylandDriver::with_backend_and_clock(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::clone(&clock) as Arc<dyn MonotonicClock>,
    );

    driver.capture_frame(None, None, None, None).await.unwrap();
    backend.set_idle_ms(180_000);

    for _ in 0..3 {
        clock.advance_secs(5);
        driver.capture_frame(None, None, None, None).await.unwrap();
    }

    let calls = backend.calls();
    let opens = calls
        .iter()
        .filter(|c| matches!(c, MockPortalCall::OpenSession { .. }))
        .count();
    let closes = calls
        .iter()
        .filter(|c| matches!(c, MockPortalCall::CloseSession { .. }))
        .count();
    assert_eq!(
        opens, 1,
        "active capture must reuse session without reopening"
    );
    assert_eq!(
        closes, 0,
        "active capture must not thrash/close session on human HID idle"
    );

    let _ = fs::remove_dir_all(&data_dir);
}

#[tokio::test]
async fn gnome_wayland_recovers_with_fresh_session_when_stale_close_errors() {
    let data_dir =
        std::env::temp_dir().join(format!("agistack-gnome-stale-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&data_dir).unwrap();

    let clock = Arc::new(FakeClock::new(1_000));
    let backend = Arc::new(MockGnomePortalBackend::new(
        XkbLayoutInfo::xkb("us"),
        Some("tok-stale-recover"),
    ));
    let driver = GnomeWaylandDriver::with_backend_and_clock(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::clone(&clock) as Arc<dyn MonotonicClock>,
    );

    driver.mouse_move(10.0, 20.0).await.unwrap();
    clock.advance_secs(95);
    backend.set_fail_close_once(true);

    // Even though close_session errors on the stale handle, ensure_session recovers with a fresh session.
    driver.mouse_move(30.0, 40.0).await.unwrap();
    assert!(driver.is_session_active());
    let calls = backend.calls();
    assert!(calls
        .iter()
        .any(|c| matches!(c, MockPortalCall::CloseSession { .. })));
    assert!(calls.contains(&MockPortalCall::OpenSession {
        restore_token: Some("tok-stale-recover".into()),
    }));

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn restore_token_store_rejects_symlinks_and_permissive_modes() {
    let data_dir =
        std::env::temp_dir().join(format!("agistack-gnome-sym-{}", uuid::Uuid::new_v4()));
    let store = RestoreTokenStore::new(data_dir.clone());
    let dir = data_dir.join("desktop-control");
    fs::create_dir_all(&dir).unwrap();

    let decoy = data_dir.join("decoy");
    fs::write(&decoy, "do-not-overwrite").unwrap();
    symlink(&decoy, store.path()).unwrap();

    assert!(store.save("tok-1").is_err());
    assert!(store.load().is_err());
    assert_eq!(fs::read_to_string(&decoy).unwrap(), "do-not-overwrite");

    fs::remove_file(store.path()).unwrap();
    store.save("tok-valid").unwrap();
    assert_eq!(store.load().unwrap().as_deref(), Some("tok-valid"));

    fs::set_permissions(store.path(), Permissions::from_mode(0o644)).unwrap();
    assert!(store.load().is_err());

    let _ = fs::remove_dir_all(&data_dir);
}

#[test]
fn gsettings_xkb_and_gdbus_parsers_handle_real_outputs() {
    assert_eq!(
        parse_gsettings_input_sources("[('xkb', 'us'), ('xkb', 'ru')]"),
        Some(XkbLayoutInfo::xkb("us"))
    );
    assert!(parse_gsettings_input_sources("[('xkb', 'us')]")
        .unwrap()
        .is_ascii_safe());
    assert!(!parse_gsettings_input_sources("[('xkb', 'ru')]")
        .unwrap()
        .is_ascii_safe());
    assert!(!parse_gsettings_input_sources("[('ibus', 'rime')]")
        .unwrap()
        .is_ascii_safe());
    assert!(!XkbLayoutInfo::xkb("us+intl").is_ascii_safe());
    assert_eq!(parse_gdbus_uint64("(uint64 91250,)"), Some(91_250));
    assert_eq!(parse_gdbus_uint64("(0,)"), Some(0));
    assert_eq!(parse_gdbus_uint64("(uint64 bad,)"), None);
}

#[tokio::test]
async fn gnome_wayland_background_watchdog_auto_disconnects_after_90s_idle() {
    let data_dir = std::env::temp_dir().join(format!("agistack-gnome-wd-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&data_dir).unwrap();

    let clock = Arc::new(FakeClock::new(5_000));
    let backend = Arc::new(MockGnomePortalBackend::new(
        XkbLayoutInfo::xkb("us"),
        Some("tok-wd-1"),
    ));
    let driver = GnomeWaylandDriver::with_backend_clock_and_poll(
        data_dir.clone(),
        Arc::clone(&backend) as Arc<dyn GnomePortalBackend>,
        Arc::clone(&clock) as Arc<dyn MonotonicClock>,
        Duration::from_millis(10),
    );

    driver.mouse_move(1.0, 2.0).await.unwrap();
    assert!(driver.is_session_active());

    clock.advance_secs(90);
    for _ in 0..30 {
        if !driver.is_session_active() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !driver.is_session_active(),
        "background idle watchdog must auto-disconnect session at 90s"
    );
    assert!(backend
        .calls()
        .iter()
        .any(|c| matches!(c, MockPortalCall::CloseSession { .. })));

    let _ = fs::remove_dir_all(&data_dir);
}
