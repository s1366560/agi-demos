//! Unit tests for [`HyprlandDriver`].

use std::io::Cursor;

use image::{ImageFormat, Rgba, RgbaImage};

use super::*;
use crate::driver::ValidatedAppLaunch;

const ALLOWED_HYPRLAND_BINS: &[&str] =
    &["hyprctl", "grim", "wlrctl", "wtype", "wl-copy", "wl-paste"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedCommand {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

struct MockHyprRunner {
    calls: StdMutex<Vec<RecordedCommand>>,
    clipboard: StdMutex<Option<String>>,
    png_bytes: Vec<u8>,
}

impl MockHyprRunner {
    fn new() -> Self {
        let mut img = RgbaImage::new(16, 12);
        for p in img.pixels_mut() {
            *p = Rgba([40, 80, 120, 255]);
        }
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, ImageFormat::Png).unwrap();
        Self {
            calls: StdMutex::new(Vec::new()),
            clipboard: StdMutex::new(None),
            png_bytes: buf.into_inner(),
        }
    }
}

#[async_trait]
impl LinuxCommandRunner for MockHyprRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        _timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        self.calls.lock().unwrap().push(RecordedCommand {
            program: program.to_string(),
            args: args.to_vec(),
            env: env.to_vec(),
        });
        match (
            program,
            args.first().map(String::as_str),
            args.get(1).map(String::as_str),
        ) {
            ("hyprctl", Some("-j"), Some("cursorpos")) => Ok(br#"{"x":320,"y":180}"#.to_vec()),
            ("hyprctl", Some("-j"), Some("monitors")) => Ok(
                br#"[{"id":0,"name":"DP-1","x":0,"y":0,"width":2560,"height":1440,"scale":1.5,"focused":true}]"#
                    .to_vec(),
            ),
            ("hyprctl", Some("-j"), Some("activewindow")) => Ok(
                br#"{"address":"0xabc","class":"firefox","title":"Docs","pid":4242}"#.to_vec(),
            ),
            ("hyprctl", Some("-j"), Some("clients")) => Ok(
                br#"[{"address":"0xabc","class":"firefox","title":"Docs","pid":4242,"at":[10,20],"size":[800,600],"mapped":true,"hidden":false,"monitor":0}]"#
                    .to_vec(),
            ),
            ("grim", _, _) => Ok(self.png_bytes.clone()),
            ("wl-paste", _, _) => Ok(self
                .clipboard
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_default()
                .into_bytes()),
            _ => Ok(Vec::new()),
        }
    }

    async fn run_with_stdin(
        &self,
        program: &str,
        args: &[String],
        stdin: &[u8],
        env: &[(String, String)],
        _timeout: Duration,
    ) -> Result<(), String> {
        self.calls.lock().unwrap().push(RecordedCommand {
            program: program.to_string(),
            args: args.to_vec(),
            env: env.to_vec(),
        });
        if program == "wl-copy" {
            let mut cb = self.clipboard.lock().unwrap();
            if args.iter().any(|a| a == "--clear") {
                *cb = None;
            } else {
                *cb = Some(String::from_utf8_lossy(stdin).to_string());
            }
        }
        Ok(())
    }

    fn binary_available(&self, _program: &str) -> bool {
        true
    }

    fn spawn_allowlisted(&self, _validated: &ValidatedAppLaunch) -> Result<u32, String> {
        Ok(5150)
    }
}

#[tokio::test]
async fn hyprland_driver_uses_allowlisted_env_exact_args_and_fails_closed_on_modified_clicks() {
    let env = EnvSnapshot {
        wayland_display: Some("wayland-1".into()),
        hyprland_instance_signature: Some("hypr-sig-9".into()),
        xdg_runtime_dir: Some("/run/user/1000".into()),
        path: Some("/usr/bin".into()),
        dbus_session_bus_address: Some("unix:path=/run/user/1000/bus".into()),
        ..EnvSnapshot::default()
    };
    let runner = Arc::new(MockHyprRunner::new());
    let driver =
        HyprlandDriver::with_runner(env, Arc::clone(&runner) as Arc<dyn LinuxCommandRunner>);

    let caps = driver.capabilities().await.unwrap();
    assert_eq!(caps.driver_kind, "hyprland");
    assert!(caps.input_available);
    assert!(caps.capture_available);
    assert!(!caps.accessibility_available);

    // Modified pointer clicks MUST fail closed without spawning any wtype/wlrctl/hyprctl command.
    let mod_err = driver
        .mouse_click(100.0, 200.0, DesktopMouseButton::Left, 1, &["Shift".into()])
        .await
        .unwrap_err();
    assert!(mod_err.contains("modified pointer clicks are not supported"));
    let mod_in_place_err = driver
        .mouse_click_in_place(DesktopMouseButton::Left, 1, &["Control".into()])
        .await
        .unwrap_err();
    assert!(mod_in_place_err.contains("modified pointer clicks are not supported"));
    assert!(
        runner.calls.lock().unwrap().is_empty(),
        "rejected modified clicks must not spawn any process"
    );

    // Negative multi-monitor move, unmodified click, negative scroll, typing, capture, and clipboard.
    driver
        .mouse_click(-120.0, -40.0, DesktopMouseButton::Left, 1, &[])
        .await
        .unwrap();
    driver.mouse_scroll_in_place(-2.0, -3.0).await.unwrap();
    driver.type_text("hi").await.unwrap();

    let frame = driver
        .capture_frame(Some("DP-1"), None, None, Some("png"))
        .await
        .unwrap();
    assert_eq!((frame.width, frame.height), (16, 12));

    let fg = driver.foreground_identity().await.unwrap();
    assert_eq!(fg.window_id, "0xabc");
    assert_eq!(fg.app_id, "firefox");

    driver
        .clipboard_write_with_marker("copied", Some("uuid-1"))
        .await
        .unwrap();
    let snap = driver.clipboard_read_snapshot().await.unwrap();
    assert_eq!(snap.text.as_deref(), Some("copied"));
    assert_eq!(snap.ownership_marker.as_deref(), Some("uuid-1"));

    *runner.clipboard.lock().unwrap() = Some("other".into());
    let snap2 = driver.clipboard_read_snapshot().await.unwrap();
    assert_eq!(snap2.ownership_marker, None);

    let calls = runner.calls.lock().unwrap();
    assert!(!calls.is_empty());
    assert!(calls.iter().any(|c| {
        c.program == "hyprctl" && c.args == ["--", "dispatch", "movecursor", "-120", "-40"]
    }));
    assert!(calls
        .iter()
        .any(|c| c.program == "wlrctl" && c.args == ["pointer", "click", "left"]));
    assert!(calls
        .iter()
        .any(|c| c.program == "wlrctl" && c.args == ["pointer", "scroll", "-3", "-2"]));
    assert!(calls
        .iter()
        .any(|c| c.program == "wtype" && c.args == ["--", "hi"]));
    assert!(calls
        .iter()
        .any(|c| c.program == "grim" && c.args == ["-o", "DP-1", "-t", "png", "-"]));
    assert!(calls
        .iter()
        .any(|c| c.program == "wl-copy" && c.args == ["--type", WAYLAND_CLIPBOARD_TEXT_MIME]));
    assert!(calls.iter().any(|c| {
        c.program == "wl-paste" && c.args == ["--no-newline", "--type", WAYLAND_CLIPBOARD_TEXT_MIME]
    }));

    for call in calls.iter() {
        assert!(
            ALLOWED_HYPRLAND_BINS.contains(&call.program.as_str()),
            "unexpected Hyprland binary invoked: {}",
            call.program
        );
        for (k, _) in &call.env {
            assert!(
                HYPRLAND_ENV_ALLOWLIST.contains(&k.as_str()),
                "unexpected env key passed to Hyprland helper: {k}"
            );
        }
    }
}
