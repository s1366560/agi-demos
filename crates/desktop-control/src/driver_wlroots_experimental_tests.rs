//! Unit tests for [`WlrootsExperimentalDriver`] (niri / Sway).

use std::io::Cursor;

use agistack_runtime::{
    DesktopInputRequest, DesktopInspectRequest, DesktopLeaseScope, PrincipalContext,
    ScopedDesktopPort,
};
use image::{ImageFormat, Rgba, RgbaImage};

use super::*;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::FakeSurfaceBridge;
use crate::consent::ConsentTokenRegistry;
use crate::driver::ValidatedAppLaunch;
use crate::port::DesktopControlPort;

const ALLOWED_WLROOTS_BINS: &[&str] = &["niri", "swaymsg", "grim", "wlrctl", "wl-copy", "wl-paste"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedCommand {
    program: String,
    args: Vec<String>,
    env: Vec<(String, String)>,
}

struct MockWlrootsRunner {
    commands: StdMutex<Vec<RecordedCommand>>,
    clipboard: StdMutex<Option<String>>,
    launched: StdMutex<Vec<String>>,
    png_bytes: Vec<u8>,
}

impl MockWlrootsRunner {
    fn new() -> Self {
        let mut img = RgbaImage::new(8, 8);
        for p in img.pixels_mut() {
            *p = Rgba([10, 20, 30, 255]);
        }
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, ImageFormat::Png).unwrap();
        Self {
            commands: StdMutex::new(Vec::new()),
            clipboard: StdMutex::new(None),
            launched: StdMutex::new(Vec::new()),
            png_bytes: buf.into_inner(),
        }
    }
}

#[async_trait]
impl LinuxCommandRunner for MockWlrootsRunner {
    async fn run(
        &self,
        program: &str,
        args: &[String],
        env: &[(String, String)],
        _timeout: Duration,
    ) -> Result<Vec<u8>, String> {
        self.commands.lock().unwrap().push(RecordedCommand {
            program: program.to_string(),
            args: args.to_vec(),
            env: env.to_vec(),
        });
        match program {
            "grim" => Ok(self.png_bytes.clone()),
            "wl-paste" => Ok(self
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
        self.commands.lock().unwrap().push(RecordedCommand {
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

    fn spawn_allowlisted(&self, validated: &ValidatedAppLaunch) -> Result<u32, String> {
        self.launched.lock().unwrap().push(validated.app_id.clone());
        Ok(4242)
    }
}

fn test_scope() -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: "agistack.opensky".into(),
        generation: 1,
        lease_id: "agistack.opensky:1:0".into(),
    }
}

#[tokio::test]
async fn experimental_niri_sway_permits_local_scroll_open_label_and_rejects_full_control() {
    let env = EnvSnapshot {
        niri_socket: Some("/run/user/1000/niri.wayland-1.sock".into()),
        swaysock: Some("/run/user/1000/sway-ipc.sock".into()),
        wayland_display: Some("wayland-1".into()),
        xdg_runtime_dir: Some("/run/user/1000".into()),
        ..EnvSnapshot::default()
    };

    // Fail-closed by default when experimental_wlroots = false (even with connected bridge).
    let disabled = Arc::new(WlrootsExperimentalDriver::with_runner(
        WlrootsCompositor::Niri,
        env.clone(),
        false,
        Arc::new(MockWlrootsRunner::new()),
    ));
    let disabled_port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&disabled) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    );
    let scroll_disabled = disabled_port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::Scroll {
                x: 10.0,
                y: 10.0,
                delta_x: 0.0,
                delta_y: 3.0,
                takeover_threshold_px: None,
            },
        )
        .await
        .unwrap();
    assert!(!scroll_disabled.ok);
    assert!(scroll_disabled
        .error
        .as_deref()
        .unwrap_or("")
        .contains("experimental_backend_restricted"));

    let capture_disabled = disabled_port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: None,
                window_id: None,
                max_width: None,
                format: Some("png".into()),
            },
        )
        .await
        .unwrap();
    assert!(!capture_disabled.ok);
    assert!(capture_disabled
        .error
        .as_deref()
        .unwrap_or("")
        .contains("experimental_backend_restricted"));

    // Enabled experimental niri & Sway permit local scroll, copy_region, open, and label.
    for compositor in [WlrootsCompositor::Niri, WlrootsCompositor::Sway] {
        let runner = Arc::new(MockWlrootsRunner::new());
        let driver = Arc::new(WlrootsExperimentalDriver::with_runner(
            compositor,
            env.clone(),
            true,
            Arc::clone(&runner) as Arc<dyn LinuxCommandRunner>,
        ));
        let port = DesktopControlPort::new(
            Arc::new(DesktopHardwareArbiter::new()),
            Arc::new(ConsentTokenRegistry::new()),
            Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
            Arc::new(FakeSurfaceBridge::new()),
        );

        let caps = driver.capabilities().await.unwrap();
        assert!(!caps.input_available);
        assert!(caps.capture_available);
        assert!(caps.app_launcher_supported);

        let scroll_resp = port
            .input_call(
                &PrincipalContext::local_desktop(),
                test_scope(),
                DesktopInputRequest::Scroll {
                    x: 100.0,
                    y: 100.0,
                    delta_x: 0.0,
                    delta_y: -4.0,
                    takeover_threshold_px: None,
                },
            )
            .await
            .unwrap();
        assert!(scroll_resp.ok, "scroll failed: {:?}", scroll_resp.error);

        let crop_resp = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                test_scope(),
                DesktopInspectRequest::CaptureCrop {
                    x: 0.0,
                    y: 0.0,
                    width: 4.0,
                    height: 4.0,
                    display_id: None,
                    window_id: None,
                    format: Some("png".into()),
                },
            )
            .await
            .unwrap();
        assert!(crop_resp.ok, "copy_region failed: {:?}", crop_resp.error);
        assert_eq!(crop_resp.data.get("width"), Some(&json!(4)));

        driver
            .clipboard_write_with_marker("region-text", Some("uuid-wlr"))
            .await
            .unwrap();
        let clip_snap = driver.clipboard_read_snapshot().await.unwrap();
        assert_eq!(clip_snap.text.as_deref(), Some("region-text"));
        assert_eq!(clip_snap.ownership_marker.as_deref(), Some("uuid-wlr"));

        let open_resp = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                test_scope(),
                DesktopInspectRequest::DirectInvoke {
                    control_id: "app:firefox".into(),
                    action: "open".into(),
                    window_id: None,
                    value: Some(json!({ "target": "firefox" })),
                },
            )
            .await
            .unwrap();
        assert!(open_resp.ok, "open failed: {:?}", open_resp.error);
        assert_eq!(open_resp.data.get("launched"), Some(&json!(true)));
        assert!(driver.launch_app("bash", &[]).await.is_err());

        let label_resp = port
            .inspect_call(
                &PrincipalContext::local_desktop(),
                test_scope(),
                DesktopInspectRequest::DirectInvoke {
                    control_id: "label:btn-1".into(),
                    action: "label".into(),
                    window_id: None,
                    value: Some(json!({ "text": "Save" })),
                },
            )
            .await
            .unwrap();
        assert!(label_resp.ok, "label failed: {:?}", label_resp.error);
        assert_eq!(label_resp.data.get("labeled"), Some(&json!(true)));

        for err in [
            driver.mouse_move(50.0, 50.0).await.unwrap_err(),
            driver
                .mouse_click(50.0, 50.0, DesktopMouseButton::Left, 1, &[])
                .await
                .unwrap_err(),
            driver
                .mouse_drag(10.0, 10.0, 90.0, 90.0, DesktopMouseButton::Left, None)
                .await
                .unwrap_err(),
            driver.type_text("secret").await.unwrap_err(),
            driver.key_press("Return", &[]).await.unwrap_err(),
            driver
                .key_combo(&["Control".into(), "c".into()])
                .await
                .unwrap_err(),
            driver
                .direct_invoke("btn-1", "press", None, None)
                .await
                .unwrap_err(),
        ] {
            assert!(
                err.contains("experimental_backend_restricted"),
                "expected experimental_backend_restricted error, got: {err}"
            );
        }

        // Verify exact allowlisted binaries, exact CLI args (no stray `--` after `scroll`),
        // explicit clipboard UTF-8 MIME type, and WLROOTS_ENV_ALLOWLIST hygiene.
        let cmds = runner.commands.lock().unwrap();
        assert!(!cmds.is_empty());
        assert!(cmds
            .iter()
            .any(|c| c.program == "wlrctl" && c.args == ["pointer", "scroll", "-4", "0"]));
        assert!(cmds
            .iter()
            .any(|c| c.program == "grim" && c.args == ["-t", "png", "-"]));
        assert!(cmds
            .iter()
            .any(|c| c.program == "wl-copy" && c.args == ["--type", WAYLAND_CLIPBOARD_TEXT_MIME]));
        assert!(cmds.iter().any(|c| {
            c.program == "wl-paste"
                && c.args == ["--no-newline", "--type", WAYLAND_CLIPBOARD_TEXT_MIME]
        }));
        for cmd in cmds.iter() {
            assert!(
                ALLOWED_WLROOTS_BINS.contains(&cmd.program.as_str()),
                "unexpected wlroots binary invoked: {}",
                cmd.program
            );
            for (k, _) in &cmd.env {
                assert!(
                    WLROOTS_ENV_ALLOWLIST.contains(&k.as_str()),
                    "unexpected env key passed to wlroots helper: {k}"
                );
            }
        }
    }
}
