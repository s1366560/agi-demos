//! Unit tests for [`DesktopControlPort`]: cursor borrow + human takeover,
//! allowlisted zero-shell app launcher, audio-muted consent token minting,
//! mid-prompt epoch cancellation, consent.cancel timeout, empty request_hash
//! rejection, WindowOnly lock enforcement, modifier-release ordering before
//! cursor restore, password-field exclusion, and PNG crop.

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    DesktopAudioRequest, DesktopConsentProposal, DesktopInputRequest, DesktopInspectRequest,
    DesktopLeaseScope, DesktopMouseButton, PrincipalContext, ScopedDesktopPort,
};
use serde_json::json;
use tokio::sync::Notify;

use super::DesktopControlPort;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::{
    with_borrowed_cursor, AppLaunchAllowlist, ControlBounds, CursorPoint, DesktopControlNode,
    DesktopNativeDriver,
};
use crate::driver_fake::{FakeDesktopAction, FakeDesktopDriver};

fn test_scope() -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: "agistack.opensky".into(),
        generation: 1,
        lease_id: "agistack.opensky:1:0".into(),
    }
}

#[tokio::test]
async fn cursor_borrow_preserves_human_hand_delta_and_detects_takeover() {
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_cursor(100.0, 200.0);

    // Human moves cursor (+25, -10) during click while borrowed at (500, 400).
    driver.set_on_input_hook(Some(Arc::new(|action, drv| {
        if matches!(action, FakeDesktopAction::MouseClick { .. }) {
            drv.simulate_human_cursor_delta(25.0, -10.0);
        }
    })));

    let (_, borrow) =
        with_borrowed_cursor(driver.as_ref(), CursorPoint { x: 500.0, y: 400.0 }, || {
            let d = Arc::clone(&driver);
            async move {
                d.mouse_click_in_place(DesktopMouseButton::Left, 1, &[])
                    .await
            }
        })
        .await
        .unwrap();

    assert!(!borrow.human_takeover);
    assert_eq!(borrow.human_delta, CursorPoint { x: 25.0, y: -10.0 });
    assert_eq!(borrow.restored_to, CursorPoint { x: 125.0, y: 190.0 });
    assert_eq!(driver.current_cursor(), CursorPoint { x: 125.0, y: 190.0 });

    // Now simulate hardware mouse click counter advancing -> human takeover detected!
    driver.set_on_input_hook(Some(Arc::new(|action, drv| {
        if matches!(action, FakeDesktopAction::MouseClick { .. }) {
            drv.simulate_human_click();
        }
    })));

    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    );
    let before_epoch = arbiter.current_epoch();
    let resp = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::Click {
                x: 300.0,
                y: 300.0,
                button: DesktopMouseButton::Left,
                clicks: 1,
                modifiers: vec![],
                takeover_threshold_px: None,
            },
        )
        .await
        .unwrap();
    assert!(!resp.ok);
    assert_eq!(resp.error.as_deref(), Some("human_takeover"));
    assert!(arbiter.current_epoch() > before_epoch);
}

#[tokio::test]
async fn click_releases_modifiers_before_restoring_cursor_without_redundant_move() {
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_cursor(50.0, 60.0);
    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    );

    let resp = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::Click {
                x: 400.0,
                y: 300.0,
                button: DesktopMouseButton::Left,
                clicks: 1,
                modifiers: vec!["Shift".into()],
                takeover_threshold_px: None,
            },
        )
        .await
        .unwrap();
    assert!(resp.ok);

    let actions = driver.recorded_actions();
    // Exact order: Move(400,300) -> Click(400,300) -> ReleaseAllModifiers -> Move(50,60) -> ReleaseAllModifiers (finally).
    assert_eq!(
        actions[0],
        FakeDesktopAction::MouseMove { x: 400.0, y: 300.0 }
    );
    assert!(matches!(
        actions[1],
        FakeDesktopAction::MouseClick {
            x: 400.0,
            y: 300.0,
            ..
        }
    ));
    assert_eq!(
        actions[2],
        FakeDesktopAction::ReleaseAllModifiers,
        "modifiers must be released BEFORE restoring the borrowed cursor"
    );
    assert_eq!(
        actions[3],
        FakeDesktopAction::MouseMove { x: 50.0, y: 60.0 }
    );
    assert!(driver.held_modifiers().is_empty());
}

#[tokio::test]
async fn window_lock_enforced_across_input_clipboard_and_capture() {
    let driver = Arc::new(FakeDesktopDriver::new());
    driver.set_foreground_identity("win-1", "demo.app", "Demo", 100);
    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    );

    // Lock to win-1.
    let lock_resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::WindowLock {
                window_id: Some("win-1".into()),
                release: false,
            },
        )
        .await
        .unwrap();
    assert!(lock_resp.ok);

    // Capture without explicit window_id must target locked win-1.
    let cap_ok = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: None,
                window_id: None,
                max_width: None,
                format: None,
            },
        )
        .await
        .unwrap();
    assert!(cap_ok.ok);
    assert_eq!(cap_ok.data["window_id"], "win-1");

    // Capture targeting a different window fails closed.
    let cap_denied = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureFrame {
                display_id: None,
                window_id: Some("win-other".into()),
                max_width: None,
                format: None,
            },
        )
        .await
        .unwrap();
    assert!(!cap_denied.ok);
    assert!(cap_denied
        .error
        .as_deref()
        .unwrap_or("")
        .contains("window_lock_violation"));

    // Focus drifts to win-2 -> input_call and clipboard_paste must fail closed!
    driver.simulate_focus_drift("win-2", "other.app", "Other", 200);
    driver.clear_actions();

    let click_denied = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::Click {
                x: 200.0,
                y: 200.0,
                button: DesktopMouseButton::Left,
                clicks: 1,
                modifiers: vec![],
                takeover_threshold_px: None,
            },
        )
        .await
        .unwrap();
    assert!(!click_denied.ok);
    assert!(click_denied
        .error
        .as_deref()
        .unwrap_or("")
        .contains("window_lock_violation"));
    assert!(
        !driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "no click may execute when foreground violates WindowOnly lock"
    );

    let type_denied = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::TypeText {
                text: "blocked".into(),
            },
        )
        .await
        .unwrap();
    assert!(!type_denied.ok);
    assert!(type_denied
        .error
        .as_deref()
        .unwrap_or("")
        .contains("window_lock_violation"));

    let paste_denied = port.clipboard_paste(&test_scope(), "blocked").await;
    assert!(paste_denied.is_err());

    // Emergency ReleaseAll must STILL succeed regardless of foreground drift.
    let release_ok = port
        .input_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInputRequest::ReleaseAll,
        )
        .await
        .unwrap();
    assert!(release_ok.ok);
}

#[tokio::test]
async fn queued_input_call_and_clipboard_paste_abort_on_epoch_bump() {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let port = Arc::new(DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::new(FakeSurfaceBridge::new()),
    ));

    let held = arbiter.lock_physical_input().await;
    let p_click = Arc::clone(&port);
    let click_task = tokio::spawn(async move {
        p_click
            .input_call(
                &PrincipalContext::local_desktop(),
                test_scope(),
                DesktopInputRequest::Click {
                    x: 10.0,
                    y: 20.0,
                    button: DesktopMouseButton::Left,
                    clicks: 1,
                    modifiers: vec![],
                    takeover_threshold_px: None,
                },
            )
            .await
            .unwrap()
    });
    let p_paste = Arc::clone(&port);
    let paste_task =
        tokio::spawn(async move { p_paste.clipboard_paste(&test_scope(), "abc").await });

    tokio::time::sleep(Duration::from_millis(20)).await;
    arbiter.bump_epoch();

    let click_res = tokio::time::timeout(Duration::from_secs(2), click_task)
        .await
        .unwrap()
        .unwrap();
    let paste_res = tokio::time::timeout(Duration::from_secs(2), paste_task)
        .await
        .unwrap()
        .unwrap();
    drop(held);

    assert!(!click_res.ok);
    assert_eq!(click_res.error.as_deref(), Some("aborted_by_epoch_bump"));
    assert_eq!(paste_res, Err("aborted_by_epoch_bump".into()));
    assert!(driver.recorded_actions().is_empty());
}

#[tokio::test]
async fn app_launcher_rejects_shell_metacharacters_and_non_allowlisted_paths() {
    let allowlist = AppLaunchAllowlist::default()
        .with_entry("calculator", "/usr/bin/gnome-calculator")
        .with_entry("firefox", "/usr/bin/firefox");

    // Reject shell executables outright.
    assert!(allowlist
        .validate("/bin/sh", &["-c".into(), "id".into()])
        .is_err());
    assert!(allowlist
        .validate("sh", &["-c".into(), "id".into()])
        .is_err());
    assert!(allowlist
        .validate("cmd.exe", &["/c".into(), "dir".into()])
        .is_err());
    assert!(allowlist
        .validate("powershell.exe", &["-Command".into(), "whoami".into()])
        .is_err());

    // Reject non-allowlisted / unknown binaries and traversal.
    assert!(allowlist.validate("/usr/bin/curl", &[]).is_err());
    assert!(allowlist.validate("unknown-app", &[]).is_err());
    assert!(allowlist.validate("/usr/bin/../bin/sh", &[]).is_err());

    // Reject shell metacharacters in target and args.
    assert!(allowlist.validate("firefox; rm -rf /", &[]).is_err());
    assert!(allowlist
        .validate("firefox", &["https://example.com;id".into()])
        .is_err());
    assert!(allowlist
        .validate("firefox", &["$(whoami)".into()])
        .is_err());
    assert!(allowlist.validate("firefox", &["`id`".into()]).is_err());
    assert!(allowlist.validate("firefox", &["a|b".into()]).is_err());

    // Accept valid allowlisted app with clean argument.
    let ok = allowlist
        .validate("firefox", &["--new-window".into()])
        .expect("allowlisted app with clean args should validate");
    assert_eq!(ok.executable, std::path::PathBuf::from("/usr/bin/firefox"));
    assert_eq!(ok.args, vec!["--new-window".to_string()]);
}

#[tokio::test]
async fn consent_request_mutes_audio_mints_host_token_and_excludes_password_controls() {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());

    let consent_for_handler = Arc::clone(&consent);
    bridge.set_handler(Arc::new(move |method, _scope, _params| {
        if method == "consent.request" {
            assert!(
                consent_for_handler.audio_muted(),
                "audio must be muted while consent prompt is active"
            );
            return Ok(json!({ "approved": true, "reason": "approved" }));
        }
        Ok(json!({ "ok": true }))
    }));

    driver.set_controls(vec![
        DesktopControlNode {
            id: "btn-1".into(),
            role: "AXButton".into(),
            name: "Submit".into(),
            value: None,
            bounds: ControlBounds {
                x: 10.0,
                y: 10.0,
                width: 80.0,
                height: 30.0,
            },
            enabled: true,
            focused: false,
            is_password: false,
            actions: vec!["press".into()],
        },
        DesktopControlNode {
            id: "pwd-1".into(),
            role: "AXSecureTextField".into(),
            name: "Password".into(),
            value: Some("top-secret".into()),
            bounds: ControlBounds {
                x: 10.0,
                y: 50.0,
                width: 200.0,
                height: 30.0,
            },
            enabled: true,
            focused: true,
            is_password: true,
            actions: vec![],
        },
    ]);

    let port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        Arc::clone(&consent),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );

    // Empty request_hash must be rejected upfront before calling Electron bridge.
    let bad_verdict = port
        .consent_request(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopConsentProposal {
                title: "Bad".into(),
                summary: "Empty hash".into(),
                action_kind: "click".into(),
                preview_image_base64: None,
                request_hash: "   ".into(),
                timeout_ms: Some(5_000),
                requires_scroll: false,
            },
        )
        .await
        .unwrap();
    assert!(!bad_verdict.approved);
    assert_eq!(bad_verdict.reason.as_deref(), Some("invalid_request_hash"));
    assert!(
        bridge.recorded_calls().is_empty(),
        "empty request_hash must fail before invoking surface bridge"
    );

    let verdict = port
        .consent_request(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopConsentProposal {
                title: "Click Submit".into(),
                summary: "Click the Submit button".into(),
                action_kind: "click".into(),
                preview_image_base64: None,
                request_hash: "sha256:submit-1".into(),
                timeout_ms: Some(15_000),
                requires_scroll: false,
            },
        )
        .await
        .unwrap();
    assert!(
        !consent.audio_muted(),
        "audio mute must release after consent settles"
    );
    assert!(verdict.approved);
    let tok = verdict
        .token
        .expect("approved consent must mint host token");
    assert!(port
        .verify_consent_token("agistack.opensky", "sha256:submit-1", &tok)
        .is_ok());
    assert!(port
        .verify_consent_token("agistack.opensky", "sha256:submit-1", &tok)
        .is_err());

    // QueryMuteState reflects ConsentTokenRegistry::audio_muted().
    let mute_resp = port
        .audio_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopAudioRequest::QueryMuteState,
        )
        .await
        .unwrap();
    assert!(mute_resp.ok);
    assert_eq!(mute_resp.data["muted"], false);

    // Active controls must strictly exclude password fields.
    let controls_resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::ActiveControls {
                window_id: None,
                max_depth: None,
            },
        )
        .await
        .unwrap();
    assert!(controls_resp.ok);
    let controls = controls_resp.data["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 1);
    assert_eq!(controls[0]["id"], "btn-1");
    assert_eq!(controls_resp.data["focused_is_password"], true);

    // CaptureCrop zooms into a 16x16 region of the 64x64 synthetic PNG.
    let crop_resp = port
        .inspect_call(
            &PrincipalContext::local_desktop(),
            test_scope(),
            DesktopInspectRequest::CaptureCrop {
                x: 8.0,
                y: 8.0,
                width: 16.0,
                height: 16.0,
                display_id: None,
                window_id: None,
                format: Some("png".into()),
            },
        )
        .await
        .unwrap();
    assert!(crop_resp.ok);
    assert_eq!(crop_resp.data["width"], 16);
    assert_eq!(crop_resp.data["height"], 16);
    assert_eq!(crop_resp.data["mime_type"], "image/png");
}

#[tokio::test]
async fn consent_request_cancels_with_bounded_timeout_and_unmutes_on_epoch_bump() {
    struct HangingConsentBridge {
        entered: Arc<Notify>,
        cancelled: AtomicBool,
        hang_cancel: bool,
        notifications: tokio::sync::broadcast::Sender<crate::SurfaceBridgeNotification>,
    }

    #[async_trait::async_trait]
    impl SurfaceBridgeTransport for HangingConsentBridge {
        async fn request(
            &self,
            method: &str,
            _scope: Option<&DesktopLeaseScope>,
            _params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            if method == "consent.request" {
                self.entered.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                return Ok(json!({ "approved": true }));
            }
            if method == "consent.cancel" {
                self.cancelled.store(true, AtomicOrdering::SeqCst);
                if self.hang_cancel {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
            Ok(json!({ "ok": true }))
        }

        fn subscribe_notifications(
            &self,
        ) -> tokio::sync::broadcast::Receiver<crate::SurfaceBridgeNotification> {
            self.notifications.subscribe()
        }
    }

    for hang_cancel in [false, true] {
        let entered = Arc::new(Notify::new());
        let bridge = Arc::new(HangingConsentBridge {
            entered: Arc::clone(&entered),
            cancelled: AtomicBool::new(false),
            hang_cancel,
            notifications: tokio::sync::broadcast::channel(8).0,
        });
        let arbiter = Arc::new(DesktopHardwareArbiter::new());
        let consent = Arc::new(ConsentTokenRegistry::new());
        let port = Arc::new(DesktopControlPort::new(
            Arc::clone(&arbiter),
            Arc::clone(&consent),
            Arc::new(FakeDesktopDriver::new()),
            Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
        ));

        let port_task = Arc::clone(&port);
        let task = tokio::spawn(async move {
            port_task
                .consent_request(
                    &PrincipalContext::local_desktop(),
                    test_scope(),
                    DesktopConsentProposal {
                        title: "Delete file".into(),
                        summary: "Remove old report".into(),
                        action_kind: "click".into(),
                        preview_image_base64: None,
                        request_hash: "sha256:del-1".into(),
                        timeout_ms: Some(20_000),
                        requires_scroll: false,
                    },
                )
                .await
        });

        tokio::time::timeout(Duration::from_secs(2), entered.notified())
            .await
            .unwrap();
        assert!(
            consent.audio_muted(),
            "audio must stay muted while prompt is pending"
        );

        arbiter.bump_epoch();
        // Even when consent.cancel hangs for 30s, CONSENT_CANCEL_TIMEOUT (2s) bounds it.
        let verdict = tokio::time::timeout(Duration::from_secs(4), task)
            .await
            .expect("consent_request must return promptly even if consent.cancel hangs")
            .unwrap()
            .unwrap();
        assert!(!verdict.approved);
        assert!(verdict.token.is_none());
        assert_eq!(verdict.reason.as_deref(), Some("epoch_bumped"));
        assert!(bridge.cancelled.load(AtomicOrdering::SeqCst));
        assert!(
            !consent.audio_muted(),
            "audio mute must release after bounded cancel timeout"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn human_takeover_bumps_epoch_before_releasing_lock_to_queued_waiters() {
    for is_scroll in [false, true] {
        for _ in 0..3 {
            let arbiter = Arc::new(DesktopHardwareArbiter::new());
            let driver = Arc::new(FakeDesktopDriver::new());
            let entered = Arc::new(Notify::new());
            let entered_hook = Arc::clone(&entered);

            driver.set_on_input_hook(Some(Arc::new(move |action, drv| {
                let matched = if is_scroll {
                    matches!(action, FakeDesktopAction::MouseScroll { .. })
                } else {
                    matches!(action, FakeDesktopAction::MouseClick { .. })
                };
                if matched {
                    entered_hook.notify_one();
                    // Hold the physical input mutex long enough for the queued waiter on
                    // the second worker thread to subscribe and queue on the mutex.
                    std::thread::sleep(Duration::from_millis(20));
                    drv.simulate_human_click();
                }
            })));

            let port = Arc::new(DesktopControlPort::new(
                Arc::clone(&arbiter),
                Arc::new(ConsentTokenRegistry::new()),
                Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
                Arc::new(FakeSurfaceBridge::new()),
            ));

            let p1 = Arc::clone(&port);
            let first_task = tokio::spawn(async move {
                let req = if is_scroll {
                    DesktopInputRequest::Scroll {
                        x: 200.0,
                        y: 200.0,
                        delta_x: 0.0,
                        delta_y: 3.0,
                        takeover_threshold_px: None,
                    }
                } else {
                    DesktopInputRequest::Click {
                        x: 200.0,
                        y: 200.0,
                        button: DesktopMouseButton::Left,
                        clicks: 1,
                        modifiers: vec![],
                        takeover_threshold_px: None,
                    }
                };
                p1.input_call(&PrincipalContext::local_desktop(), test_scope(), req)
                    .await
                    .unwrap()
            });

            tokio::time::timeout(Duration::from_secs(2), entered.notified())
                .await
                .expect("first input task must acquire physical input mutex");

            let p2 = Arc::clone(&port);
            let queued_task = tokio::spawn(async move {
                p2.input_call(
                    &PrincipalContext::local_desktop(),
                    test_scope(),
                    DesktopInputRequest::TypeText {
                        text: "must-never-execute-after-takeover".into(),
                    },
                )
                .await
                .unwrap()
            });

            let first_res = tokio::time::timeout(Duration::from_secs(2), first_task)
                .await
                .unwrap()
                .unwrap();
            let queued_res = tokio::time::timeout(Duration::from_secs(2), queued_task)
                .await
                .unwrap()
                .unwrap();

            assert!(!first_res.ok);
            assert_eq!(first_res.error.as_deref(), Some("human_takeover"));
            assert!(
                !queued_res.ok,
                "queued waiter must not succeed after human takeover (is_scroll={is_scroll})"
            );
            assert_eq!(queued_res.error.as_deref(), Some("aborted_by_epoch_bump"));
            assert!(
                !driver
                    .recorded_actions()
                    .iter()
                    .any(|a| matches!(a, FakeDesktopAction::TypeText { .. })),
                "queued waiter must never inject driver actions after human takeover"
            );
        }
    }
}

#[tokio::test]
async fn release_plugin_generation_and_revoke_release_held_modifiers() {
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    let port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::clone(&driver) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );

    driver.hold_modifier("Shift");
    driver.hold_modifier("Control");
    port.release_plugin_generation("agistack.opensky", 1)
        .await
        .unwrap();
    assert!(driver.held_modifiers().is_empty());
    assert!(driver
        .recorded_actions()
        .contains(&FakeDesktopAction::ReleaseAllModifiers));
    assert!(bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "lease.release_generation"));

    driver.clear_actions();
    driver.hold_modifier("Alt");
    port.revoke_plugin("agistack.opensky").await.unwrap();
    assert!(driver.held_modifiers().is_empty());
    assert!(driver
        .recorded_actions()
        .contains(&FakeDesktopAction::ReleaseAllModifiers));
    assert!(bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "lease.revoke_plugin"));
}
