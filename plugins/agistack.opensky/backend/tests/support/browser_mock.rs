#![cfg(feature = "in-host")]
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_desktop_control::FakeSurfaceBridge;
use serde_json::{json, Value};

use crate::support::solid_png_frame;

pub struct MockBrowserBridgeState {
    pub consent_approved: Arc<AtomicBool>,
    pub dom_mutates: Arc<AtomicBool>,
    pub commit_calls: Arc<AtomicUsize>,
    pub last_consent_proposal: Arc<Mutex<Option<Value>>>,
}

pub fn install_mock_browser_bridge(bridge: &FakeSurfaceBridge) -> MockBrowserBridgeState {
    let consent_approved = Arc::new(AtomicBool::new(false));
    let dom_mutates = Arc::new(AtomicBool::new(false));
    let commit_calls = Arc::new(AtomicUsize::new(0));
    let last_consent_proposal = Arc::new(Mutex::new(None::<Value>));

    let approve_flag = Arc::clone(&consent_approved);
    let mutate_flag = Arc::clone(&dom_mutates);
    let commits_ref = Arc::clone(&commit_calls);
    let proposal_ref = Arc::clone(&last_consent_proposal);
    let preview_b64 = solid_png_frame(30, 80, 160).data_base64;

    bridge.set_handler(Arc::new(move |method, _scope, params| match method {
        "browser.open" => Ok(json!({
            "session_id": "br-sess-1",
            "origin": "https://shop.example.com",
            "url": params["url"],
        })),
        "browser.locate" => Ok(json!({
            "session_id": params["session_id"],
            "control_id": "ctrl-submit-1",
            "role": "button",
            "name": params["query"],
            "origin": "https://shop.example.com",
            "url": "https://shop.example.com/checkout",
            "dom_state_hash": "sha256:dom-before",
            "stable_frames": 2,
        })),
        "browser.preview" => Ok(json!({
            "session_id": params["session_id"],
            "control_id": params["control_id"],
            "action": params["action"],
            "origin": "https://shop.example.com",
            "preview_image_base64": preview_b64,
            "pixel_hash": "sha256:px-before",
            "dom_state_hash": "sha256:dom-before",
        })),
        "consent.request" => {
            *proposal_ref.lock().unwrap() = Some(params.clone());
            Ok(json!({ "approved": approve_flag.load(Ordering::SeqCst) }))
        }
        "browser.commit" => {
            commits_ref.fetch_add(1, Ordering::SeqCst);
            let changed = mutate_flag.load(Ordering::SeqCst);
            Ok(json!({
                "session_id": params["session_id"],
                "control_id": params["control_id"],
                "action": params["action"],
                "committed": true,
                "confirmed": changed,
                "dom_changed": changed,
                "pixel_changed": changed,
                "before_dom_hash": "sha256:dom-before",
                "after_dom_hash": if changed { "sha256:dom-after" } else { "sha256:dom-before" },
                "before_pixel_hash": "sha256:px-before",
                "after_pixel_hash": if changed { "sha256:px-after" } else { "sha256:px-before" },
            }))
        }
        "browser.close" => Ok(json!({ "closed": true })),
        _ => Ok(json!({ "ok": true })),
    }));

    MockBrowserBridgeState {
        consent_approved,
        dom_mutates,
        commit_calls,
        last_consent_proposal,
    }
}
