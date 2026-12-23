#![cfg(feature = "in-host")]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_opensky_contracts::{OpenskyCommandRequest, OpenskyCommandResponse};
use agistack_runtime::PrincipalContext;
use serde_json::{json, Value};
use tokio::sync::Barrier;

use crate::support::{call_route, call_route_as, parse_json, setup_opensky, solid_png_frame};

fn cmd_body(text: &str) -> Value {
    json!(OpenskyCommandRequest {
        text: text.into(),
        locale: Some("en".into()),
        source: Some("bar".into()),
        session_id: None,
        display_id: None,
        window_only: None,
    })
}

#[tokio::test]
async fn opensky_browser_isolates_tenant_close_confirms_spa_pixel_clicks_and_rejects_bad_origin_or_ssrf(
) {
    let h = setup_opensky(None, &[]).await;
    let preview_b64 = solid_png_frame(40, 120, 200).data_base64;
    let open_seq = Arc::new(AtomicUsize::new(0));
    let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));
    let return_missing_origin = Arc::new(AtomicBool::new(false));

    let open_seq_ref = Arc::clone(&open_seq);
    let closed_ref = Arc::clone(&closed_ids);
    let missing_origin_ref = Arc::clone(&return_missing_origin);

    h.bridge
        .set_handler(Arc::new(move |method, _scope, params| match method {
            "browser.open" => {
                let n = open_seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                let sid = format!("br-sess-{n}");
                if missing_origin_ref.load(Ordering::SeqCst) {
                    return Ok(json!({ "session_id": sid, "url": params["url"] }));
                }
                Ok(json!({
                    "session_id": sid,
                    "origin": "https://spa.example.com",
                    "url": params["url"],
                }))
            }
            "browser.locate" => Ok(json!({
                "session_id": params["session_id"],
                "control_id": "ctrl-menu-1",
                "role": "button",
                "name": params["query"],
                "origin": "https://spa.example.com",
                "url": "https://spa.example.com/dashboard",
                "dom_state_hash": "sha256:dom-unchanged",
                "stable_frames": 2,
            })),
            "browser.preview" => Ok(json!({
                "session_id": params["session_id"],
                "control_id": params["control_id"],
                "action": params["action"],
                "origin": "https://spa.example.com",
                "preview_image_base64": preview_b64,
                "pixel_hash": "sha256:px-before",
                "dom_state_hash": "sha256:dom-unchanged",
            })),
            "consent.request" => Ok(json!({ "approved": true })),
            "browser.commit" => Ok(json!({
                "session_id": params["session_id"],
                "control_id": params["control_id"],
                "action": params["action"],
                "committed": true,
                "confirmed": true,
                "dom_changed": false,
                "pixel_changed": true,
                "before_dom_hash": "sha256:dom-unchanged",
                "after_dom_hash": "sha256:dom-unchanged",
                "before_pixel_hash": "sha256:px-before",
                "after_pixel_hash": "sha256:px-after",
            })),
            "browser.close" => {
                if let Some(sid) = params["session_id"].as_str() {
                    closed_ref.lock().unwrap().push(sid.to_string());
                }
                Ok(json!({ "closed": true }))
            }
            _ => Ok(json!({ "ok": true })),
        }));

    let tenant_a = PrincipalContext::local_desktop();
    let mut tenant_b = PrincipalContext::local_desktop();
    tenant_b.tenant_id = "tenant-b".into();
    tenant_b.user_id = "user-b".into();

    // 1. IPv6 SSRF aliases and octal IPv4 are blocked before touching Electron.
    for blocked_url in [
        "/browser open https://[::127.0.0.1]/admin",
        "/browser open https://[fec0::1]/site",
        "/browser open https://[2002:7f00:1::]/6to4",
        "/browser open https://0177.0.0.1/octal",
    ] {
        let resp = call_route_as(
            &h.kernel,
            &tenant_a,
            "POST",
            "/command",
            Some(cmd_body(blocked_url)),
        )
        .await;
        assert_eq!(resp.status, 403, "expected 403 for {blocked_url}");
    }
    assert_eq!(open_seq.load(Ordering::SeqCst), 0);

    // 2. Missing origin in browser.open response fails closed (502) and closes leaked session.
    return_missing_origin.store(true, Ordering::SeqCst);
    let bad_open = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/command",
        Some(cmd_body("/browser open https://spa.example.com/dashboard")),
    )
    .await;
    assert_eq!(bad_open.status, 502);
    assert_eq!(closed_ids.lock().unwrap().as_slice(), &["br-sess-1"]);
    closed_ids.lock().unwrap().clear();
    return_missing_origin.store(false, Ordering::SeqCst);

    // 3. Tenant A opens a browser; Tenant B running `/browser close` makes ZERO IPC calls and cannot close Tenant A's session.
    let open_a = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/command",
        Some(cmd_body("/browser open https://spa.example.com/dashboard")),
    )
    .await;
    assert_eq!(open_a.status, 200);

    let close_b = call_route_as(
        &h.kernel,
        &tenant_b,
        "POST",
        "/command",
        Some(cmd_body("/browser close")),
    )
    .await;
    assert_eq!(close_b.status, 200);
    assert!(
        closed_ids.lock().unwrap().is_empty(),
        "tenant B without an active browser session must never emit browser.close"
    );

    // 4. Tenant A's SPA click succeeds with dom_changed=false, pixel_changed=true, confirmed=true.
    let click_a = call_route_as(
        &h.kernel,
        &tenant_a,
        "POST",
        "/command",
        Some(cmd_body("/browser click Open Menu")),
    )
    .await;
    assert_eq!(click_a.status, 200);
    let parsed: OpenskyCommandResponse = parse_json(&click_a);
    assert!(parsed.needs_hand);
    assert_eq!(parsed.status, "completed");

    // 5. Tenant A closing its own browser closes strictly its own session_id (never "default").
    let close_a = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(cmd_body("/browser close")),
    )
    .await;
    assert_eq!(close_a.status, 200);
    assert_eq!(closed_ids.lock().unwrap().as_slice(), &["br-sess-2"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opensky_concurrent_browser_opens_close_displaced_electron_session() {
    let h = setup_opensky(None, &[]).await;
    let open_seq = Arc::new(AtomicUsize::new(0));
    let closed_ids = Arc::new(Mutex::new(Vec::<String>::new()));

    let open_seq_ref = Arc::clone(&open_seq);
    let closed_ref = Arc::clone(&closed_ids);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, params| match method {
            "browser.open" => {
                let n = open_seq_ref.fetch_add(1, Ordering::SeqCst) + 1;
                // Small sleep so both concurrent opens overlap past initial take_active_browser_session.
                std::thread::sleep(Duration::from_millis(30));
                Ok(json!({
                    "session_id": format!("br-conc-{n}"),
                    "origin": "https://conc.example.com",
                    "url": params["url"],
                }))
            }
            "browser.close" => {
                if let Some(sid) = params["session_id"].as_str() {
                    closed_ref.lock().unwrap().push(sid.to_string());
                }
                Ok(json!({ "closed": true }))
            }
            _ => Ok(json!({ "ok": true })),
        }));

    let barrier = Arc::new(Barrier::new(2));
    let kernel = Arc::new(h.kernel);
    let k1 = Arc::clone(&kernel);
    let k2 = Arc::clone(&kernel);
    let b1 = Arc::clone(&barrier);
    let b2 = Arc::clone(&barrier);

    let t1 = tokio::spawn(async move {
        b1.wait().await;
        call_route(
            &k1,
            "POST",
            "/command",
            Some(cmd_body("/browser open https://conc.example.com/1")),
        )
        .await
    });
    let t2 = tokio::spawn(async move {
        b2.wait().await;
        call_route(
            &k2,
            "POST",
            "/command",
            Some(cmd_body("/browser open https://conc.example.com/2")),
        )
        .await
    });

    let (r1, r2) = tokio::join!(t1, t2);
    assert_eq!(r1.unwrap().status, 200);
    assert_eq!(r2.unwrap().status, 200);

    // One of the two concurrently opened sessions must have been cleanly closed when displaced.
    let closed = closed_ids.lock().unwrap().clone();
    assert_eq!(
        closed.len(),
        1,
        "displaced concurrent browser session must be closed cleanly; got {closed:?}"
    );
}

#[tokio::test]
async fn opensky_browser_commands_require_hand_consent_and_verify_post_commit_dom_change() {
    let h = setup_opensky(Some(json!({ "review_mode": "never" })), &[]).await;
    let mock = crate::browser_mock::install_mock_browser_bridge(&h.bridge);
    let run_cmd = |text: &str| call_route(&h.kernel, "POST", "/command", Some(cmd_body(text)));

    let open_resp = run_cmd("/browser open https://shop.example.com/checkout").await;
    assert_eq!(open_resp.status, 200);
    assert!(parse_json::<OpenskyCommandResponse>(&open_resp).handled_locally);

    let denied = run_cmd("/browser in Checkout > click Submit").await;
    assert_eq!(denied.status, 403);
    assert_eq!(mock.commit_calls.load(Ordering::SeqCst), 0);
    let proposal = mock.last_consent_proposal.lock().unwrap().clone().unwrap();
    assert_eq!(proposal["requires_scroll"], json!(true));
    assert!(proposal["preview_image_base64"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    mock.consent_approved.store(true, Ordering::SeqCst);
    let no_change = run_cmd("/browser type Email=alice@example.com").await;
    assert_ne!(no_change.status, 200);
    assert_eq!(mock.commit_calls.load(Ordering::SeqCst), 1);

    mock.dom_mutates.store(true, Ordering::SeqCst);
    let ok_select = run_cmd("/browser select Shipping=Express").await;
    assert_eq!(ok_select.status, 200);
    let parsed: OpenskyCommandResponse = parse_json(&ok_select);
    assert!(parsed.handled_locally);
    assert!(parsed.needs_hand);
    assert_eq!(parsed.status, "completed");
    assert_eq!(mock.commit_calls.load(Ordering::SeqCst), 2);

    let closed = run_cmd("/browser close").await;
    assert_eq!(closed.status, 200);
}
