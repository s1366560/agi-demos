#![cfg(feature = "in-host")]

mod support;

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use agistack_desktop_control::{
    CapturedFrame, ControlBounds, DesktopControlNode, DisplayInfo, FakeDesktopAction, WindowInfo,
};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine as _;
use image::{ImageFormat, Rgba, RgbaImage};
use serde_json::json;

use support::{call_route, invoke_desktop_tool, make_action, setup_opensky};

fn make_window_frame(target_rgba: [u8; 4], bg_rgba: [u8; 4]) -> CapturedFrame {
    let mut img = RgbaImage::new(400, 300);
    for (x, y, px) in img.enumerate_pixels_mut() {
        if x < 90 && y < 90 {
            *px = Rgba(target_rgba);
        } else {
            *px = Rgba(bg_rgba);
        }
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    CapturedFrame {
        mime_type: "image/png".into(),
        width: 400,
        height: 300,
        data_base64: BASE64_STANDARD.encode(buf.into_inner()),
        display_id: Some("display-1".into()),
        window_id: Some("win-offset".into()),
    }
}

#[tokio::test]
async fn window_locked_capture_crops_preview_and_detects_drift_at_window_local_coordinates() {
    let h = setup_opensky(Some(json!({ "review_mode": "every" })), &[]).await;
    h.driver.set_displays(vec![DisplayInfo {
        id: "display-1".into(),
        name: "Primary".into(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        primary: true,
    }]);
    h.driver.set_windows(vec![WindowInfo {
        id: "win-offset".into(),
        title: "Offset Checkout".into(),
        app_id: "checkout.app".into(),
        pid: 9001,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 400.0,
            height: 300.0,
        },
        minimized: false,
        display_id: Some("display-1".into()),
    }]);
    h.driver
        .set_foreground_identity("win-offset", "checkout.app", "Offset Checkout", 9001);
    // Button sits at screen (1000..1080, 600..660) -> center (1040, 630).
    // Window-local center is (40, 30) inside the red (0..90, 0..90) region.
    // Display-normalized center is (541.7, 583.3) which on a 400x300 frame would wrongly hit (217, 175) = blue!
    h.driver.set_controls(vec![DesktopControlNode {
        id: "btn-confirm".into(),
        role: "button".into(),
        name: "Confirm Transfer".into(),
        value: None,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 80.0,
            height: 60.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }]);
    h.driver
        .set_capture_frame(make_window_frame([220, 20, 20, 255], [20, 40, 200, 255]));

    // Lock Opensky to `win-offset`.
    let lock_resp = call_route(
        &h.kernel,
        "POST",
        "/window-lock",
        Some(json!({ "lock": true, "window_id": "win-offset" })),
    )
    .await;
    assert_eq!(lock_resp.status, 200);

    let preview_center_rgb = Arc::new(Mutex::new(None::<[u8; 3]>));
    let rgb_slot = Arc::clone(&preview_center_rgb);
    let drv_for_bridge = Arc::clone(&h.driver);
    h.bridge.set_handler(Arc::new(move |method, _, params| {
        if method == "consent.request" {
            let b64 = params["preview_image_base64"]
                .as_str()
                .expect("preview image must be present");
            let raw = BASE64_STANDARD.decode(b64).expect("decode preview base64");
            let img = image::load_from_memory(&raw)
                .expect("decode preview png")
                .to_rgba8();
            let px = img.get_pixel(img.width() / 2, img.height() / 2);
            *rgb_slot.lock().unwrap() = Some([px[0], px[1], px[2]]);

            // Mutate ONLY the actual window-local click target (0..90, 0..90) from red -> green;
            // leave display-normalized (217, 175) untouched blue!
            drv_for_bridge
                .set_capture_frame(make_window_frame([20, 220, 20, 255], [20, 40, 200, 255]));
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));

    // Click at display-normalized coords corresponding to screen (1040, 630).
    let mut click = make_action("click", "pay");
    click.x = Some(1040.0 / 1920.0 * 1000.0);
    click.y = Some(630.0 / 1080.0 * 1000.0);

    let err = invoke_desktop_tool(&h.kernel, vec![click])
        .await
        .expect_err(
            "pixel change at actual window-local target must trigger post_approval_pixel_drift",
        );
    assert!(
        err.to_string().contains("post_approval_pixel_drift"),
        "expected post_approval_pixel_drift, got: {err}"
    );

    let rgb = preview_center_rgb
        .lock()
        .unwrap()
        .expect("consent preview was inspected");
    assert!(
        rgb[0] > 180 && rgb[2] < 60,
        "approval preview must crop window-local red target, got RGB {rgb:?}"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "must not dispatch click after window-local pixel drift"
    );
}

#[tokio::test]
async fn window_locked_capture_aborts_if_locked_window_moves_after_approval() {
    let h = setup_opensky(Some(json!({ "review_mode": "every" })), &[]).await;
    h.driver.set_displays(vec![DisplayInfo {
        id: "display-1".into(),
        name: "Primary".into(),
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scale_factor: 1.0,
        primary: true,
    }]);
    h.driver.set_windows(vec![WindowInfo {
        id: "win-offset".into(),
        title: "Offset Checkout".into(),
        app_id: "checkout.app".into(),
        pid: 9001,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 400.0,
            height: 300.0,
        },
        minimized: false,
        display_id: Some("display-1".into()),
    }]);
    h.driver
        .set_foreground_identity("win-offset", "checkout.app", "Offset Checkout", 9001);
    h.driver.set_controls(vec![DesktopControlNode {
        id: "btn-confirm".into(),
        role: "button".into(),
        name: "Confirm Transfer".into(),
        value: None,
        bounds: ControlBounds {
            x: 1000.0,
            y: 600.0,
            width: 80.0,
            height: 60.0,
        },
        enabled: true,
        focused: false,
        is_password: false,
        actions: vec!["press".into()],
    }]);
    h.driver
        .set_capture_frame(make_window_frame([220, 20, 20, 255], [20, 40, 200, 255]));

    let lock_resp = call_route(
        &h.kernel,
        "POST",
        "/window-lock",
        Some(json!({ "lock": true, "window_id": "win-offset" })),
    )
    .await;
    assert_eq!(lock_resp.status, 200);

    let drv_for_bridge = Arc::clone(&h.driver);
    h.bridge.set_handler(Arc::new(move |method, _, _| {
        if method == "consent.request" {
            // Keep the window capture pixels identical, but move the locked window on screen.
            drv_for_bridge.set_windows(vec![WindowInfo {
                id: "win-offset".into(),
                title: "Offset Checkout".into(),
                app_id: "checkout.app".into(),
                pid: 9001,
                bounds: ControlBounds {
                    x: 800.0,
                    y: 400.0,
                    width: 400.0,
                    height: 300.0,
                },
                minimized: false,
                display_id: Some("display-1".into()),
            }]);
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));

    let mut click = make_action("click", "pay");
    click.x = Some(1040.0 / 1920.0 * 1000.0);
    click.y = Some(630.0 / 1080.0 * 1000.0);

    let err = invoke_desktop_tool(&h.kernel, vec![click])
        .await
        .expect_err("locked window movement after approval must trigger post_approval_pixel_drift");
    assert!(
        err.to_string().contains("post_approval_pixel_drift"),
        "expected post_approval_pixel_drift, got: {err}"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "must not dispatch click after locked window moved"
    );
}

#[tokio::test]
async fn opensky_guard_rejects_unsupported_key_down_and_key_up_before_dispatching_any_step() {
    let h = setup_opensky(None, &[]).await;
    let mut kd = make_action("key_down", "none");
    kd.text = Some("shift".into());
    let mut click = make_action("click", "none");
    click.x = Some(500.0);
    click.y = Some(500.0);
    let mut ku = make_action("key_up", "none");
    ku.text = Some("shift".into());

    let err = invoke_desktop_tool(&h.kernel, vec![kd, click, ku])
        .await
        .expect_err("key_down/key_up must be rejected fail-closed until held-key semantics exist");
    assert!(
        err.to_string().contains("key_down") || err.to_string().contains("held-key"),
        "expected unsupported held-key error, got: {err}"
    );
    assert!(
        h.driver.recorded_actions().is_empty(),
        "rejected key_down/key_up batch must not execute any desktop input actions: {:?}",
        h.driver.recorded_actions()
    );
}
