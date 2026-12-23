#![cfg(feature = "in-host")]

#[path = "support/rebound.rs"]
mod rebound;
#[path = "support/recording_mock.rs"]
mod recording_mock;
#[path = "support/risk_model.rs"]
mod risk_model;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_opensky_contracts::{OpenskyCommandRequest, OpenskyStatusDto, OpenskyWorkflowDto};
use agistack_runtime::{EventEnvelope, PluginHttpBody, PrincipalContext};
use futures::StreamExt;
use serde_json::{json, Value};

use rebound::MockReboundPublisher;
use risk_model::{bind_scripted_risk_model, parse_review_payload, verdict_output};
use support::{
    call_route, call_route_as, invoke_desktop_tool, invoke_desktop_tool_with_args, make_action,
    make_control, parse_json, setup_opensky, solid_png_frame, MockAgentRuntime,
};

fn tenant_principal(
    tenant_id: &str,
    user_id: &str,
    role: &str,
    perms: &[&str],
) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant_id.into(),
        user_id: user_id.into(),
        email: format!("{user_id}@{tenant_id}.local"),
        role: role.into(),
        permissions: perms.iter().map(|p| (*p).to_string()).collect(),
        auth_method: "session".into(),
    }
}

/// Finding 1: Coordinate-less pointer clicks MUST NOT inherit focused control metadata
/// to bypass `unnamed_click` review; they must inspect actual click coordinates `(500, 500)`.
#[tokio::test]
async fn coordinate_less_click_uses_actual_target_not_focused_control() {
    let h = setup_opensky(None, &["llm:use"]).await;
    assert!(h.arbiter.current_epoch() >= 1);
    let _reviewer = bind_scripted_risk_model(
        &h.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|prompt| {
            let is_delete = parse_review_payload(prompt)
                .and_then(|v| v["control_name"].as_str().map(str::to_owned))
                .is_some_and(|n| n.contains("Delete"));
            if is_delete {
                verdict_output("delete", true, "Deletes user account")
            } else {
                verdict_output("none", false, "Benign UI control")
            }
        }),
    )
    .await;
    h.driver.set_capture_frame(solid_png_frame(15, 25, 35));
    let mut focused_harmless = make_control("btn-refresh", "button", "Refresh", 50.0, 50.0);
    focused_harmless.focused = true;
    h.driver.set_controls(vec![focused_harmless.clone()]);

    let consent_calls = Arc::new(AtomicUsize::new(0));
    let last_proposal = Arc::new(Mutex::new(None::<Value>));
    let calls_ref = Arc::clone(&consent_calls);
    let prop_ref = Arc::clone(&last_proposal);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, params| {
            if method == "consent.request" {
                calls_ref.fetch_add(1, Ordering::SeqCst);
                *prop_ref.lock().unwrap() = Some(params.clone());
                return Ok(json!({ "approved": false, "reason": "user_denied" }));
            }
            Ok(json!({ "ok": true }))
        }));

    // Display center (960, 540) has NO control -> unnamed_click forces hand consent even though
    // a harmless "Refresh" button is focused at (50, 50) and reviewer returns "none".
    let tool_err = invoke_desktop_tool(&h.kernel, vec![make_action("click", "none")]).await;
    assert!(tool_err.is_err());
    assert_eq!(consent_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        last_proposal.lock().unwrap().as_ref().unwrap()["requires_scroll"],
        json!(true)
    );
    assert!(h.driver.recorded_actions().is_empty());

    // Explicit protocol directive `/click` must behave identically.
    let cmd_resp = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "/click".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(cmd_resp.status, 400);
    assert_eq!(consent_calls.load(Ordering::SeqCst), 2);
    assert!(h.driver.recorded_actions().is_empty());

    // Now place a "Delete" button at display center (960, 540) while "Refresh" remains focused.
    let center_delete = make_control("btn-del-center", "button", "Delete Account", 900.0, 520.0);
    h.driver.set_controls(vec![focused_harmless, center_delete]);
    let _ = invoke_desktop_tool(&h.kernel, vec![make_action("click", "none")]).await;
    let proposal = last_proposal.lock().unwrap().clone().unwrap();
    assert_eq!(proposal["title"], json!("Delete this?"));
    assert!(proposal["summary"]
        .as_str()
        .unwrap_or("")
        .contains("Delete Account"));
}

/// Finding 2: `window_only` setting and per-request `window_only: true` MUST fail closed
/// when no window is locked (both in Guard and in `agent_turn.rs` before full-screen capture).
#[tokio::test]
async fn window_only_fails_closed_without_locked_window() {
    let h = setup_opensky(
        Some(json!({ "window_only": true })),
        &[
            "event:request:agent.command.send_message",
            "event:request:agent.command.cancel",
        ],
    )
    .await;
    let recorded_sends = Arc::new(Mutex::new(Vec::<Value>::new()));
    h.kernel
        .mount_plugin(
            Arc::new(MockAgentRuntime {
                recorded_sends: Arc::clone(&recorded_sends),
            }),
            None,
            None,
        )
        .await
        .unwrap();

    // Settings `window_only: true` without locked window rejects desktop tool AND agent_turn.
    let err = invoke_desktop_tool(&h.kernel, vec![make_action("screenshot", "none")]).await;
    assert!(err
        .unwrap_err()
        .to_string()
        .contains("window_lock_violation"));

    let cmd = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "Explain the active chart".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(cmd.status, 400);
    assert!(String::from_utf8_lossy(cmd.body_bytes()).contains("window_lock_violation"));
    assert!(recorded_sends.lock().unwrap().is_empty());

    // Per-request `window_only: true` with `window_only: false` in settings also fails closed.
    let h2 = setup_opensky(
        Some(json!({ "window_only": false })),
        &["event:request:agent.command.send_message"],
    )
    .await;
    let recorded2 = Arc::new(Mutex::new(Vec::<Value>::new()));
    h2.kernel
        .mount_plugin(
            Arc::new(MockAgentRuntime {
                recorded_sends: Arc::clone(&recorded2),
            }),
            None,
            None,
        )
        .await
        .unwrap();
    let req_err = invoke_desktop_tool_with_args(
        &h2.kernel,
        &PrincipalContext::local_desktop(),
        "sess-wo",
        json!({ "actions": [make_action("screenshot", "none")], "window_only": true }),
    )
    .await;
    assert!(req_err
        .unwrap_err()
        .to_string()
        .contains("window_lock_violation"));

    let cmd2 = call_route(
        &h2.kernel,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "Summarize screen".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: Some(true),
        })),
    )
    .await;
    assert_eq!(cmd2.status, 400);
    assert!(recorded2.lock().unwrap().is_empty());
}

/// Findings 3 & 10: `zoom` max-3 crops spans multiple tool calls in a single turn and
/// resets on new Floating Bar turn, `POST /stop`, and non-default-tenant `agent.session.deleted`.
#[tokio::test]
async fn zoom_budget_persists_across_tool_calls_and_resets_across_tenants() {
    let h = setup_opensky(
        None,
        &[
            "event:request:agent.command.send_message",
            "event:request:agent.command.cancel",
        ],
    )
    .await;
    let sends = Arc::new(Mutex::new(Vec::<Value>::new()));
    h.kernel
        .mount_plugin(
            Arc::new(MockAgentRuntime {
                recorded_sends: Arc::clone(&sends),
            }),
            None,
            None,
        )
        .await
        .unwrap();
    h.kernel
        .mount_plugin(Arc::new(MockReboundPublisher), None, None)
        .await
        .unwrap();

    let mut zoom = make_action("zoom", "none");
    zoom.x = Some(0.0);
    zoom.y = Some(0.0);
    zoom.w = Some(400.0);
    zoom.h = Some(400.0);

    let tenant_beta = tenant_principal(
        "tenant-beta",
        "bob",
        "admin",
        &["agistack.opensky:use", "agistack.opensky:manage"],
    );

    // 3 separate desktop tool invocations on the same session exhaust the 3-crop budget.
    for _ in 0..3 {
        invoke_desktop_tool_with_args(
            &h.kernel,
            &tenant_beta,
            "sess-z1",
            json!({ "actions": [zoom.clone()] }),
        )
        .await
        .expect("zoom within 3-crop turn budget must succeed");
    }
    let fourth = invoke_desktop_tool_with_args(
        &h.kernel,
        &tenant_beta,
        "sess-z1",
        json!({ "actions": [zoom.clone()] }),
    )
    .await;
    assert!(fourth
        .unwrap_err()
        .to_string()
        .contains("zoom_budget_exceeded"));

    // Starting a new Floating Bar turn for `sess-z1` resets the zoom budget.
    let turn_resp = call_route_as(
        &h.kernel,
        &tenant_beta,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "Inspect next region".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: Some("sess-z1".into()),
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(turn_resp.status, 200);
    for _ in 0..3 {
        invoke_desktop_tool_with_args(
            &h.kernel,
            &tenant_beta,
            "sess-z1",
            json!({ "actions": [zoom.clone()] }),
        )
        .await
        .expect("zoom succeeds after new turn reset");
    }
    assert!(invoke_desktop_tool_with_args(
        &h.kernel,
        &tenant_beta,
        "sess-z1",
        json!({ "actions": [zoom.clone()] }),
    )
    .await
    .is_err());

    // `POST /stop` resets the tenant's zoom budget.
    let stop_resp = call_route_as(&h.kernel, &tenant_beta, "POST", "/stop", None).await;
    assert_eq!(stop_resp.status, 200);
    for _ in 0..3 {
        invoke_desktop_tool_with_args(
            &h.kernel,
            &tenant_beta,
            "sess-z1",
            json!({ "actions": [zoom.clone()] }),
        )
        .await
        .expect("zoom succeeds after emergency stop reset");
    }
    assert!(invoke_desktop_tool_with_args(
        &h.kernel,
        &tenant_beta,
        "sess-z1",
        json!({ "actions": [zoom.clone()] }),
    )
    .await
    .is_err());

    // Finding 10: `agent.session.deleted` on non-default `tenant-beta` clears `sess-z1` budget.
    let del_env = EventEnvelope::new(
        "agent.session.deleted",
        "test.llm.publisher",
        &tenant_beta,
        json!({ "tenant_id": "tenant-beta", "session_id": "sess-z1" }),
    );
    let delivered = h.kernel.events().publish(del_env).await;
    assert!(delivered >= 1);

    invoke_desktop_tool_with_args(
        &h.kernel,
        &tenant_beta,
        "sess-z1",
        json!({ "actions": [zoom] }),
    )
    .await
    .expect("zoom succeeds after non-default tenant session deletion");
}

/// Finding 4: Workflow CRUD strictly validates structured steps even when `raw_line` is empty.
#[tokio::test]
async fn workflow_crud_rejects_invalid_structured_steps_without_raw_line() {
    let h = setup_opensky(None, &[]).await;

    let bad_payloads = [
        json!({ "name": "bad-act", "steps": [{ "action": "exec_shell", "text": "rm -rf /", "raw_line": "" }] }),
        json!({ "name": "bad-len", "steps": [{ "action": "type", "text": "a".repeat(5001), "raw_line": "" }] }),
        json!({ "name": "bad-cond", "steps": [{ "action": "wait_for", "text": "Save", "condition": "bogus", "raw_line": "" }] }),
        json!({ "name": "bad-dur", "steps": [{ "action": "wait", "duration_ms": 99_999, "raw_line": "" }] }),
        json!({ "name": "bad-ph", "steps": [{ "action": "type", "placeholder": "1bad!", "raw_line": "" }] }),
        json!({ "name": "bad-open", "steps": [{ "action": "open", "text": "sh;id", "raw_line": "" }] }),
        json!({ "name": "bad-scroll", "steps": [{ "action": "scroll", "dy": 9_999, "raw_line": "" }] }),
    ];
    for body in bad_payloads {
        let resp = call_route(&h.kernel, "POST", "/workflows", Some(body)).await;
        assert_eq!(resp.status, 400);
    }

    // Valid structured steps without `raw_line` compile canonically and extract variables.
    let ok_resp = call_route(
        &h.kernel,
        "POST",
        "/workflows",
        Some(json!({
            "name": "structured-ok",
            "steps": [
                { "action": "wait", "duration_ms": 500, "raw_line": "" },
                { "action": "wait_for", "text": "Submit", "condition": "checked", "duration_ms": 2000, "raw_line": "" },
                { "action": "type", "placeholder": "note", "raw_line": "" }
            ]
        })),
    )
    .await;
    assert_eq!(ok_resp.status, 200);
    let created: OpenskyWorkflowDto = parse_json(&ok_resp);
    assert_eq!(created.steps.len(), 3);
    assert_eq!(created.steps[0].raw_line, "wait 500");
    assert_eq!(created.variables, vec!["note".to_string()]);

    // PUT update also rejects invalid structured steps without `raw_line`.
    let bad_put = call_route(
        &h.kernel,
        "PUT",
        &format!("/workflows/{}", created.id),
        Some(json!({
            "steps": [{ "action": "click", "text": "Save", "condition": "checked", "raw_line": "" }]
        })),
    )
    .await;
    assert_eq!(bad_put.status, 400);
}

/// Findings 5 & 6: `POST /command` learning start enforces `agistack.opensky:manage`
/// and `/learning/*`, `/status`, and `/stream` SSE are strictly isolated per tenant.
#[tokio::test]
async fn rbac_enforced_on_command_learn_and_multi_tenant_isolation_holds() {
    let h = setup_opensky(None, &[]).await;

    let member_a = tenant_principal("tenant-a", "member1", "member", &["agistack.opensky:use"]);
    let admin_a = tenant_principal(
        "tenant-a",
        "admin1",
        "admin",
        &["agistack.opensky:use", "agistack.opensky:manage"],
    );
    let admin_b = tenant_principal(
        "tenant-b",
        "admin2",
        "admin",
        &["agistack.opensky:use", "agistack.opensky:manage"],
    );

    // Finding 5: `member` lacking `agistack.opensky:manage` cannot start learning via `/command`.
    let denied = call_route_as(
        &h.kernel,
        &member_a,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "/learn start secret-flow".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(denied.status, 403);

    // Subscribe both tenants to `/stream` and drain initial status frames.
    let sse_a = call_route_as(&h.kernel, &admin_a, "GET", "/stream", None).await;
    let sse_b = call_route_as(&h.kernel, &admin_b, "GET", "/stream", None).await;
    let PluginHttpBody::Stream(mut stream_a) = sse_a.body else {
        panic!("expected SSE stream for tenant-a");
    };
    let PluginHttpBody::Stream(mut stream_b) = sse_b.body else {
        panic!("expected SSE stream for tenant-b");
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), stream_a.next())
        .await
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), stream_b.next())
        .await
        .unwrap();

    // Admin A starts learning via `/command`.
    let started = call_route_as(
        &h.kernel,
        &admin_a,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "/learn start alpha-flow".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(started.status, 200);

    // SSE stream A receives Tenant A's status frame; Stream B receives NOTHING from Tenant A.
    let chunk_a = tokio::time::timeout(Duration::from_secs(1), stream_a.next())
        .await
        .expect("tenant-a must receive its own status frame")
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&chunk_a).contains("alpha-flow"));

    let leaked_to_b = tokio::time::timeout(Duration::from_millis(120), stream_b.next()).await;
    assert!(
        leaked_to_b.is_err(),
        "tenant-b SSE stream must not receive tenant-a events"
    );

    // Status & learning routes are strictly partitioned per tenant.
    let status_a: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &admin_a, "GET", "/status", None).await);
    let status_b: OpenskyStatusDto =
        parse_json(&call_route_as(&h.kernel, &admin_b, "GET", "/status", None).await);
    assert_eq!(
        status_a.learning_workflow_name.as_deref(),
        Some("alpha-flow")
    );
    assert_eq!(status_a.mode, "learning");
    assert_eq!(status_b.learning_workflow_name, None);
    assert_ne!(status_b.mode, "learning");

    let review_b = call_route_as(&h.kernel, &admin_b, "POST", "/learning/review", None).await;
    assert_eq!(review_b.status, 404);
    let _ = call_route_as(&h.kernel, &admin_b, "POST", "/learning/cancel", None).await;
    let cancel_frame_b = tokio::time::timeout(Duration::from_secs(1), stream_b.next())
        .await
        .expect("tenant-b receives its own cancel status")
        .unwrap()
        .unwrap();
    assert!(!String::from_utf8_lossy(&cancel_frame_b).contains("alpha-flow"));
    let review_a = call_route_as(&h.kernel, &admin_a, "POST", "/learning/review", None).await;
    assert_eq!(review_a.status, 200);

    // Tenant B receives its own events when Tenant B acts, and Tenant A receives NOTHING from B.
    let _ = call_route_as(
        &h.kernel,
        &admin_b,
        "POST",
        "/learning/start",
        Some(json!({ "name": "beta-flow" })),
    )
    .await;
    let chunk_b = tokio::time::timeout(Duration::from_secs(1), stream_b.next())
        .await
        .expect("tenant-b must receive its own learning event")
        .unwrap()
        .unwrap();
    let text_b = String::from_utf8_lossy(&chunk_b);
    assert!(text_b.contains("beta-flow"));
    assert!(!text_b.contains("alpha-flow"));

    let leaked_to_a = tokio::time::timeout(Duration::from_millis(120), stream_a.next()).await;
    assert!(
        leaked_to_a.is_err(),
        "tenant-a SSE stream must not receive tenant-b events"
    );
}

#[tokio::test]
async fn emergency_stop_halts_active_recording_and_persists_managed_artifact() {
    let h = setup_opensky(None, &[]).await;
    let webm = recording_mock::install_mock_recording_bridge(&h.bridge, 3000);

    let started = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!({ "text": "/record 3", "locale": "en" })),
    )
    .await;
    assert_eq!(started.status, 200);
    let status_recording: OpenskyStatusDto =
        parse_json(&call_route(&h.kernel, "GET", "/status", None).await);
    assert!(status_recording.recording_active);

    // Emergency stop (`POST /command` "/stop") MUST issue capture.record_stop, clear recording_active,
    // and finalize the managed artifact path in `GET /recordings`.
    let stopped = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!({ "text": "/stop", "locale": "en" })),
    )
    .await;
    assert_eq!(stopped.status, 200);
    let status_after: OpenskyStatusDto =
        parse_json(&call_route(&h.kernel, "GET", "/status", None).await);
    assert!(!status_after.recording_active);
    assert!(h
        .bridge
        .recorded_calls()
        .iter()
        .any(|c| c.method == "capture.record_stop"));

    let list: Vec<agistack_opensky_contracts::OpenskyRecordingDto> =
        parse_json(&call_route(&h.kernel, "GET", "/recordings", None).await);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].status, "completed");
    let saved = list[0].output_path.as_deref().expect("saved output_path");
    assert_eq!(std::fs::read(saved).expect("read saved webm"), webm);
}
