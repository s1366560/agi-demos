//! Unit tests for Host-enforced `ConsentTokenRegistry` verification,
//! preview-to-commit binding, consent-denial debugger release, and in-flight
//! epoch cancellation on `DesktopControlPort::browser_call`.

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;

use agistack_runtime::{
    DesktopBrowserRequest, DesktopConsentProposal, DesktopLeaseScope, PrincipalContext,
    ScopedDesktopPort,
};
use serde_json::json;
use tokio::sync::Notify;

use super::DesktopControlPort;
use crate::arbiter::DesktopHardwareArbiter;
use crate::bridge_client::{FakeSurfaceBridge, SurfaceBridgeTransport};
use crate::consent::ConsentTokenRegistry;
use crate::driver::DesktopNativeDriver;
use crate::driver_fake::FakeDesktopDriver;

fn scope_for(plugin_id: &str) -> DesktopLeaseScope {
    DesktopLeaseScope {
        plugin_id: plugin_id.into(),
        generation: 1,
        lease_id: format!("{plugin_id}:1:0"),
    }
}

fn build_port() -> (
    DesktopControlPort,
    Arc<DesktopHardwareArbiter>,
    Arc<FakeSurfaceBridge>,
) {
    let arbiter = Arc::new(DesktopHardwareArbiter::new());
    let consent = Arc::new(ConsentTokenRegistry::new());
    let driver = Arc::new(FakeDesktopDriver::new());
    let bridge = Arc::new(FakeSurfaceBridge::new());
    bridge.set_handler(Arc::new(|method, _scope, params| match method {
        "consent.request" => Ok(json!({ "approved": true })),
        "browser.open" => Ok(json!({
            "session_id": "br-1",
            "origin": "https://example.com",
            "url": params["url"],
        })),
        "browser.preview" => Ok(json!({
            "session_id": params["session_id"],
            "control_id": params["control_id"],
            "action": params["action"],
            "preview_image_base64": format!("preview-img-{}", params["control_id"].as_str().unwrap_or("x")),
            "pixel_hash": "sha256:px-before",
            "dom_state_hash": "sha256:dom-before",
        })),
        "browser.commit" => Ok(json!({
            "session_id": params["session_id"],
            "control_id": params["control_id"],
            "committed": true,
            "dom_changed": true,
        })),
        "browser.release" => Ok(json!({ "released": true })),
        _ => Ok(json!({ "ok": true })),
    }));
    let port = DesktopControlPort::new(
        Arc::clone(&arbiter),
        consent,
        driver as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&bridge) as Arc<dyn SurfaceBridgeTransport>,
    );
    (port, arbiter, bridge)
}

async fn preview_control(
    port: &DesktopControlPort,
    principal: &PrincipalContext,
    scope: &DesktopLeaseScope,
    session_id: &str,
    control_id: &str,
    action: &str,
) -> String {
    let resp = port
        .browser_call(
            principal,
            scope.clone(),
            DesktopBrowserRequest::Preview {
                session_id: session_id.into(),
                control_id: Some(control_id.into()),
                action: Some(action.into()),
                value: None,
            },
        )
        .await
        .unwrap();
    assert!(resp.ok, "preview failed: {:?}", resp.error);
    resp.data["preview_image_base64"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn desktop_control_browser_commit_rejects_missing_replayed_or_stale_epoch_consent_token() {
    let (port, arbiter, bridge) = build_port();
    let principal = PrincipalContext::local_desktop();
    let scope = scope_for("agistack.opensky");

    // 1. Missing (empty) consent token -> rejected BEFORE calling Electron.
    let missing = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-1".into(),
                action: "click".into(),
                request_hash: "sha256:browser-click-1".into(),
                consent_token: String::new(),
            },
        )
        .await
        .expect("browser_call returns structured DesktopBrowserResponse");
    assert!(!missing.ok);
    assert!(
        !bridge
            .recorded_calls()
            .iter()
            .any(|c| c.method == "browser.commit"),
        "missing consent token must never reach Electron browser.commit"
    );

    // 2. Forged / rogue consent token (never minted by Host) -> rejected BEFORE calling Electron.
    let forged = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-1".into(),
                action: "click".into(),
                request_hash: "sha256:browser-click-1".into(),
                consent_token: "forged-rogue-token-0000".into(),
            },
        )
        .await
        .expect("browser_call returns structured response");
    assert!(!forged.ok);
    assert!(!bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "browser.commit"));

    // 3. Preview ctrl-1 and mint a genuine Host token via consent_request.
    let preview_img_1 = preview_control(&port, &principal, &scope, "br-1", "ctrl-1", "click").await;
    let verdict = port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Confirm browser click".into(),
                summary: "Click Submit on https://example.com".into(),
                action_kind: "browser_click".into(),
                preview_image_base64: Some(preview_img_1),
                request_hash: "sha256:browser-click-1".into(),
                timeout_ms: Some(20_000),
                requires_scroll: true,
            },
        )
        .await
        .unwrap();
    assert!(verdict.approved);
    let token = verdict.token.expect("Host must mint consent token");

    // 3a. Wrong request_hash -> rejected BEFORE calling Electron.
    let wrong_hash = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-1".into(),
                action: "click".into(),
                request_hash: "sha256:different-action-hash".into(),
                consent_token: token.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!wrong_hash.ok);
    assert!(!bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "browser.commit"));

    // 3b. Wrong plugin_id -> rejected BEFORE calling Electron.
    let wrong_plugin = port
        .browser_call(
            &principal,
            scope_for("ext.rogue"),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-1".into(),
                action: "click".into(),
                request_hash: "sha256:browser-click-1".into(),
                consent_token: token.clone(),
            },
        )
        .await
        .unwrap();
    assert!(!wrong_plugin.ok);
    assert!(!bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "browser.commit"));

    // 3c. Stale epoch (epoch bumped after approval) -> rejected BEFORE calling Electron.
    arbiter.bump_epoch();
    let stale_epoch = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-1".into(),
                action: "click".into(),
                request_hash: "sha256:browser-click-1".into(),
                consent_token: token,
            },
        )
        .await
        .unwrap();
    assert!(!stale_epoch.ok);
    assert!(!bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "browser.commit"));

    // 4. Replayed token: preview, mint fresh token, consume once, then replay fails BEFORE Electron.
    let preview_img_2 = preview_control(&port, &principal, &scope, "br-1", "ctrl-2", "click").await;
    let verdict2 = port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Confirm browser click".into(),
                summary: "Click Pay on https://example.com".into(),
                action_kind: "browser_click".into(),
                preview_image_base64: Some(preview_img_2),
                request_hash: "sha256:browser-click-2".into(),
                timeout_ms: Some(20_000),
                requires_scroll: true,
            },
        )
        .await
        .unwrap();
    let fresh_token = verdict2.token.unwrap();
    let first = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-2".into(),
                action: "click".into(),
                request_hash: "sha256:browser-click-2".into(),
                consent_token: fresh_token.clone(),
            },
        )
        .await
        .unwrap();
    assert!(first.ok);

    let commit_count_after_first = bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "browser.commit")
        .count();
    assert_eq!(commit_count_after_first, 1);

    let replayed = port
        .browser_call(
            &principal,
            scope,
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-2".into(),
                action: "click".into(),
                request_hash: "sha256:browser-click-2".into(),
                consent_token: fresh_token,
            },
        )
        .await
        .unwrap();
    assert!(!replayed.ok);
    let commit_count_after_replay = bridge
        .recorded_calls()
        .iter()
        .filter(|c| c.method == "browser.commit")
        .count();
    assert_eq!(
        commit_count_after_replay, 1,
        "replayed consent token must never reach Electron browser.commit"
    );
}

#[tokio::test]
async fn desktop_control_browser_commit_succeeds_once_with_valid_host_minted_token() {
    let (port, _arbiter, bridge) = build_port();
    let principal = PrincipalContext::local_desktop();
    let scope = scope_for("agistack.opensky");

    // Non-commit browser calls (Open / Preview) forward cleanly to Electron.
    let open_resp = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Open {
                url: "https://example.com/form".into(),
                session_id: None,
                title: None,
            },
        )
        .await
        .unwrap();
    assert!(open_resp.ok);
    assert_eq!(open_resp.data["session_id"], json!("br-1"));

    let preview_img =
        preview_control(&port, &principal, &scope, "br-1", "ctrl-submit", "click").await;

    // Duplicate preview on the same control_id is rejected by Host fail-closed.
    let dup_preview = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Preview {
                session_id: "br-1".into(),
                control_id: Some("ctrl-submit".into()),
                action: Some("click".into()),
                value: None,
            },
        )
        .await
        .unwrap();
    assert!(!dup_preview.ok);

    // Re-preview after fresh Locate binds the new control cleanly.
    let _ = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Locate {
                session_id: "br-1".into(),
                query: Some("Submit".into()),
                selector: None,
            },
        )
        .await
        .unwrap();
    let preview_img_fresh =
        preview_control(&port, &principal, &scope, "br-1", "ctrl-submit", "click").await;
    assert_eq!(preview_img, preview_img_fresh);

    // Mint Host consent token bound to the previewed control.
    let verdict = port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Confirm browser submit".into(),
                summary: "Click Submit on https://example.com".into(),
                action_kind: "browser_click".into(),
                preview_image_base64: Some(preview_img_fresh),
                request_hash: "sha256:browser-submit-once".into(),
                timeout_ms: Some(20_000),
                requires_scroll: true,
            },
        )
        .await
        .unwrap();
    assert!(verdict.approved);
    let token = verdict.token.expect("Host consent token must be minted");

    // First commit succeeds and forwards to Electron with consent_verified=true (without leaking raw token).
    let commit_resp = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-submit".into(),
                action: "click".into(),
                request_hash: "sha256:browser-submit-once".into(),
                consent_token: token.clone(),
            },
        )
        .await
        .unwrap();
    assert!(commit_resp.ok);
    assert_eq!(commit_resp.data["committed"], json!(true));
    assert_eq!(commit_resp.data["dom_changed"], json!(true));

    let commit_calls: Vec<_> = bridge
        .recorded_calls()
        .into_iter()
        .filter(|c| c.method == "browser.commit")
        .collect();
    assert_eq!(commit_calls.len(), 1);
    assert_eq!(commit_calls[0].params["consent_verified"], json!(true));
    assert!(
        commit_calls[0].params.get("consent_token").is_none(),
        "raw Host consent token should not be forwarded over IPC to Electron"
    );

    // Second commit using the exact same token fails closed and never reaches Electron.
    let replay_resp = port
        .browser_call(
            &principal,
            scope,
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-submit".into(),
                action: "click".into(),
                request_hash: "sha256:browser-submit-once".into(),
                consent_token: token,
            },
        )
        .await
        .unwrap();
    assert!(!replay_resp.ok);
    assert_eq!(
        bridge
            .recorded_calls()
            .into_iter()
            .filter(|c| c.method == "browser.commit")
            .count(),
        1
    );
}

#[tokio::test]
async fn desktop_control_browser_commit_enforces_preview_binding_consent_release_and_inflight_epoch(
) {
    let (port, _arbiter, bridge) = build_port();
    let principal = PrincipalContext::local_desktop();
    let scope = scope_for("agistack.opensky");

    // 1. Token minted for benign control ctrl-cancel CANNOT commit unpreviewed ctrl-pay or swapped action.
    let cancel_img =
        preview_control(&port, &principal, &scope, "br-1", "ctrl-cancel", "click").await;
    let pay_img = preview_control(&port, &principal, &scope, "br-1", "ctrl-pay", "click").await;
    assert_ne!(cancel_img, pay_img);

    let benign_verdict = port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Cancel?".into(),
                summary: "Click Cancel".into(),
                action_kind: "browser_click".into(),
                preview_image_base64: Some(cancel_img),
                request_hash: "sha256:benign-cancel".into(),
                timeout_ms: Some(20_000),
                requires_scroll: true,
            },
        )
        .await
        .unwrap();
    let benign_token = benign_verdict.token.unwrap();

    let hijack = port
        .browser_call(
            &principal,
            scope.clone(),
            DesktopBrowserRequest::Commit {
                session_id: "br-1".into(),
                control_id: "ctrl-pay".into(),
                action: "click".into(),
                request_hash: "sha256:benign-cancel".into(),
                consent_token: benign_token,
            },
        )
        .await
        .unwrap();
    assert!(!hijack.ok);
    assert!(hijack
        .error
        .as_deref()
        .unwrap_or("")
        .contains("not_consented"));
    assert!(!bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "browser.commit"));

    // 2. Denied browser consent releases previewed browser controls via browser.release.
    let deny_bridge = Arc::new(FakeSurfaceBridge::new());
    deny_bridge.set_handler(Arc::new(|method, _scope, params| match method {
        "browser.preview" => Ok(json!({
            "session_id": params["session_id"],
            "control_id": params["control_id"],
            "action": params["action"],
            "preview_image_base64": "img-deny-1",
        })),
        "consent.request" => Ok(json!({ "approved": false, "reason": "user_denied" })),
        "browser.release" => Ok(json!({ "released": true })),
        _ => Ok(json!({ "ok": true })),
    }));
    let deny_port = DesktopControlPort::new(
        Arc::new(DesktopHardwareArbiter::new()),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(FakeDesktopDriver::new()) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&deny_bridge) as Arc<dyn SurfaceBridgeTransport>,
    );
    let _ = preview_control(&deny_port, &principal, &scope, "br-1", "ctrl-x", "click").await;
    let denied = deny_port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Confirm".into(),
                summary: "Click X".into(),
                action_kind: "browser_click".into(),
                preview_image_base64: Some("img-deny-1".into()),
                request_hash: "sha256:deny-1".into(),
                timeout_ms: Some(20_000),
                requires_scroll: true,
            },
        )
        .await
        .unwrap();
    assert!(!denied.approved);
    assert!(deny_bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "browser.release"));

    // 3. In-flight epoch bump during browser.commit aborts immediately and sends browser.release.
    struct HangingCommitBridge {
        entered: Arc<Notify>,
        released: AtomicBool,
        notifications: tokio::sync::broadcast::Sender<crate::SurfaceBridgeNotification>,
    }

    #[async_trait::async_trait]
    impl SurfaceBridgeTransport for HangingCommitBridge {
        async fn request(
            &self,
            method: &str,
            _scope: Option<&DesktopLeaseScope>,
            params: serde_json::Value,
        ) -> Result<serde_json::Value, String> {
            match method {
                "browser.preview" => Ok(json!({
                    "session_id": params["session_id"],
                    "control_id": params["control_id"],
                    "action": params["action"],
                    "preview_image_base64": "img-hang-1",
                })),
                "consent.request" => Ok(json!({ "approved": true })),
                "browser.commit" => {
                    self.entered.notify_one();
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    Ok(json!({ "committed": true }))
                }
                "browser.release" => {
                    self.released.store(true, AtomicOrdering::SeqCst);
                    Ok(json!({ "released": true }))
                }
                _ => Ok(json!({ "ok": true })),
            }
        }

        fn subscribe_notifications(
            &self,
        ) -> tokio::sync::broadcast::Receiver<crate::SurfaceBridgeNotification> {
            self.notifications.subscribe()
        }
    }

    let entered = Arc::new(Notify::new());
    let hang_bridge = Arc::new(HangingCommitBridge {
        entered: Arc::clone(&entered),
        released: AtomicBool::new(false),
        notifications: tokio::sync::broadcast::channel(8).0,
    });
    let hang_arbiter = Arc::new(DesktopHardwareArbiter::new());
    let hang_port = Arc::new(DesktopControlPort::new(
        Arc::clone(&hang_arbiter),
        Arc::new(ConsentTokenRegistry::new()),
        Arc::new(FakeDesktopDriver::new()) as Arc<dyn DesktopNativeDriver>,
        Arc::clone(&hang_bridge) as Arc<dyn SurfaceBridgeTransport>,
    ));

    let img = preview_control(&hang_port, &principal, &scope, "br-1", "ctrl-hang", "click").await;
    let tok = hang_port
        .consent_request(
            &principal,
            scope.clone(),
            DesktopConsentProposal {
                title: "Hang".into(),
                summary: "Click Hang".into(),
                action_kind: "browser_click".into(),
                preview_image_base64: Some(img),
                request_hash: "sha256:hang-1".into(),
                timeout_ms: Some(20_000),
                requires_scroll: true,
            },
        )
        .await
        .unwrap()
        .token
        .unwrap();

    let port_clone = Arc::clone(&hang_port);
    let task = tokio::spawn(async move {
        port_clone
            .browser_call(
                &PrincipalContext::local_desktop(),
                scope,
                DesktopBrowserRequest::Commit {
                    session_id: "br-1".into(),
                    control_id: "ctrl-hang".into(),
                    action: "click".into(),
                    request_hash: "sha256:hang-1".into(),
                    consent_token: tok,
                },
            )
            .await
            .unwrap()
    });

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    hang_arbiter.bump_epoch();
    let res = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("in-flight browser.commit must abort promptly on epoch bump")
        .unwrap();
    assert!(!res.ok);
    assert_eq!(res.error.as_deref(), Some("aborted_by_epoch_bump"));
    assert!(hang_bridge.released.load(AtomicOrdering::SeqCst));
}
