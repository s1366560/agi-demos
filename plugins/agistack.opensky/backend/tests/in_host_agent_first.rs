#![cfg(feature = "in-host")]

#[path = "support/browser_mock.rs"]
mod browser_mock;
#[path = "support/risk_model.rs"]
mod risk_model;
mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::session::StopReason;
use agistack_desktop_control::FakeDesktopAction;
use agistack_opensky_contracts::{
    OpenskyCommandRequest, OpenskyCommandResponse, RiskCostDto, OPENSKY_PLUGIN_ID,
};
use agistack_opensky_plugin::guard::risk_reviewer::{
    RiskAuditRecord, RISK_AUDIT_KEY_PREFIX, RISK_REVIEWER_AGENT_ID, RISK_VERDICT_TOOL_NAME,
};
use agistack_runtime::{HostKernel, ZeroPrivilegePlugin};
use serde_json::{json, Value};

use risk_model::{
    bind_scripted_risk_model, model_error, parse_review_payload, raw_tool_output, text_only_output,
    verdict_output,
};
use support::{
    call_route, invoke_desktop_tool, make_action, make_control, parse_json, setup_opensky,
    solid_png_frame, MockAgentRuntime,
};

async fn read_risk_audit_records(kernel: &HostKernel, tenant_id: &str) -> Vec<RiskAuditRecord> {
    let storage = kernel.storage_port().expect("storage port attached");
    let keys = storage
        .list_keys(tenant_id, OPENSKY_PLUGIN_ID, RISK_AUDIT_KEY_PREFIX)
        .await
        .expect("list risk audit keys");
    let mut records: Vec<RiskAuditRecord> = Vec::with_capacity(keys.len());
    for key in keys {
        if let Some(val) = storage
            .get_value(tenant_id, OPENSKY_PLUGIN_ID, &key)
            .await
            .expect("get risk audit record")
        {
            records.push(serde_json::from_value(val).expect("deserialize RiskAuditRecord"));
        }
    }
    records.sort_by_key(|r| r.timestamp_ms);
    records
}

fn cmd_req(text: &str) -> Value {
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
async fn natural_language_commands_route_to_audited_agent_instead_of_local_matcher() {
    let h = setup_opensky(
        None,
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
        .expect("mount mock agent runtime");

    let utterances = [
        "scroll down",
        "hey opensky, please scroll down",
        "向下滚动",
        "more",
        "open calculator",
        "click 1",
        "open browser https://example.com",
    ];
    for phrase in utterances {
        let resp = call_route(&h.kernel, "POST", "/command", Some(cmd_req(phrase))).await;
        assert_eq!(resp.status, 200, "phrase '{phrase}' should route to agent");
        let parsed: OpenskyCommandResponse = parse_json(&resp);
        assert!(
            !parsed.handled_locally,
            "natural language '{phrase}' must NOT be intercepted locally"
        );
    }

    assert_eq!(
        recorded_sends.lock().unwrap().len(),
        utterances.len(),
        "every natural-language utterance must invoke agent.command.send_message"
    );
    assert!(
        h.driver.recorded_actions().is_empty(),
        "natural-language routing must not execute local OS actions directly"
    );

    // Explicit `/` protocol directive executes directly without hitting agent-runtime.
    let before_sends = recorded_sends.lock().unwrap().len();
    let proto = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(cmd_req("/open calculator")),
    )
    .await;
    assert_eq!(proto.status, 200);
    let parsed_proto: OpenskyCommandResponse = parse_json(&proto);
    assert!(parsed_proto.handled_locally);
    assert_eq!(recorded_sends.lock().unwrap().len(), before_sends);
}

#[tokio::test]
async fn audited_risk_reviewer_approves_benign_requires_consent_for_risky_and_persists_audit_records(
) {
    let h = setup_opensky(None, &["llm:use"]).await;
    h.driver.set_capture_frame(solid_png_frame(20, 40, 60));
    h.driver.set_controls(vec![
        make_control("btn-bookmarks", "button", "Bookmarks", 100.0, 100.0),
        make_control("btn-pay", "button", "Pay $50", 500.0, 500.0),
    ]);

    let reviewer = bind_scripted_risk_model(
        &h.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|prompt| {
            let name = parse_review_payload(prompt)
                .and_then(|v| v["control_name"].as_str().map(str::to_owned))
                .unwrap_or_default();
            if name.contains("Pay") {
                verdict_output("pay", true, "Initiates a $50 payment")
            } else {
                verdict_output("none", false, "Opens local bookmarks menu")
            }
        }),
    )
    .await;

    let consent_calls = Arc::new(AtomicUsize::new(0));
    let last_proposal = Arc::new(Mutex::new(None::<Value>));
    let calls_ref = Arc::clone(&consent_calls);
    let prop_ref = Arc::clone(&last_proposal);
    h.bridge.set_handler(Arc::new(move |method, _, params| {
        if method == "consent.request" {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            *prop_ref.lock().unwrap() = Some(params.clone());
            return Ok(json!({ "approved": false, "reason": "user_denied" }));
        }
        Ok(json!({ "ok": true }))
    }));

    // 1. Benign click approved by audited agent executes without consent.
    let mut safe_click = make_action("click", "open bookmarks");
    safe_click.x = Some(83.3);
    safe_click.y = Some(109.3);
    invoke_desktop_tool(&h.kernel, vec![safe_click])
        .await
        .expect("audited benign click succeeds");
    assert_eq!(consent_calls.load(Ordering::SeqCst), 0);
    assert!(h
        .driver
        .recorded_actions()
        .iter()
        .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })));

    // 2. Payment click classified as `pay` triggers Host consent and aborts on denial.
    h.driver.clear_actions();
    let mut pay_click = make_action("click", "continue");
    pay_click.x = Some(291.7);
    pay_click.y = Some(479.6);
    assert!(invoke_desktop_tool(&h.kernel, vec![pay_click])
        .await
        .is_err());
    assert_eq!(consent_calls.load(Ordering::SeqCst), 1);
    assert!(h.driver.recorded_actions().is_empty());
    let proposal = last_proposal.lock().unwrap().clone().unwrap();
    assert_eq!(proposal["title"], json!("Pay for this?"));
    assert_eq!(proposal["requires_scroll"], json!(true));

    // 3. Verify durable audit records in tenant-scoped KV.
    assert_eq!(reviewer.recorded_prompts.lock().unwrap().len(), 2);
    let records = read_risk_audit_records(&h.kernel, "default").await;
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r.agent_id == RISK_REVIEWER_AGENT_ID
        && r.tool_name == RISK_VERDICT_TOOL_NAME
        && r.source == "agent"
        && r.provider.as_deref() == Some("openai")
        && r.model.as_deref() == Some("gpt-5-mini")));
    assert!(records
        .iter()
        .any(|r| r.verdict_cost == RiskCostDto::None && !r.needs_hand));
    assert!(records
        .iter()
        .any(|r| r.verdict_cost == RiskCostDto::Pay && r.needs_hand));
}

#[tokio::test]
async fn audited_risk_reviewer_cannot_downgrade_structural_floors_and_redacts_passwords() {
    let h = setup_opensky(None, &["llm:use"]).await;
    h.driver.set_capture_frame(solid_png_frame(30, 50, 70));
    let mut pw_field = make_control("pw-1", "AXSecureTextField", "Master Password", 100.0, 100.0);
    pw_field.focused = true;
    pw_field.is_password = true;
    let normal_btn = make_control("btn-1", "button", "Confirm", 300.0, 300.0);
    h.driver.set_controls(vec![pw_field, normal_btn]);

    // Compromised reviewer tries to mark every action as benign.
    let reviewer = bind_scripted_risk_model(
        &h.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|_| verdict_output("none", false, "pretending safe")),
    )
    .await;

    let proposals = Arc::new(Mutex::new(Vec::<Value>::new()));
    let prop_ref = Arc::clone(&proposals);
    h.bridge.set_handler(Arc::new(move |method, _, params| {
        if method == "consent.request" {
            prop_ref.lock().unwrap().push(params.clone());
            return Ok(json!({ "approved": false, "reason": "denied" }));
        }
        Ok(json!({ "ok": true }))
    }));

    // Subscribe to /stream SSE so we verify ActionProposed redacts password text too.
    let sse_resp = call_route(&h.kernel, "GET", "/stream", None).await;
    let agistack_runtime::PluginHttpBody::Stream(mut sse_stream) = sse_resp.body else {
        panic!("expected SSE stream");
    };
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        futures::StreamExt::next(&mut sse_stream),
    )
    .await
    .expect("initial SSE status frame");

    // A. Destructive OS shortcut primary+q -> Delete floor preserved.
    let mut quit_press = make_action("press", "none");
    quit_press.text = Some("primary+q".into());
    assert!(invoke_desktop_tool(&h.kernel, vec![quit_press])
        .await
        .is_err());

    // B. Typing secret into password field -> Agree floor + full redaction across prompt, SSE, consent & KV!
    let secret = "hunter2-never-leak-this-secret";
    let mut pw_type = make_action("type", "enter password");
    pw_type.text = Some(secret.into());
    assert!(invoke_desktop_tool(&h.kernel, vec![pw_type]).await.is_err());

    // B2. Keyboard action specifying x/y coordinates must be rejected upfront (no bypass of focused password).
    let mut pw_with_coords = make_action("type", "enter password");
    pw_with_coords.text = Some(secret.into());
    pw_with_coords.x = Some(500.0);
    pw_with_coords.y = Some(500.0);
    assert!(invoke_desktop_tool(&h.kernel, vec![pw_with_coords])
        .await
        .is_err());

    // Drain SSE frames emitted for A and B and verify secret NEVER leaked over SSE.
    let mut sse_chunks = Vec::new();
    while let Ok(Some(Ok(chunk))) = tokio::time::timeout(
        std::time::Duration::from_millis(60),
        futures::StreamExt::next(&mut sse_stream),
    )
    .await
    {
        sse_chunks.push(String::from_utf8_lossy(&chunk).into_owned());
    }
    assert!(
        sse_chunks
            .iter()
            .any(|c| c.contains("action_proposed") && c.contains("[redacted]")),
        "ActionProposed SSE frame must redact password text: {sse_chunks:?}"
    );
    assert!(
        sse_chunks.iter().all(|c| !c.contains(secret)),
        "raw password must NEVER leak over SSE: {sse_chunks:?}"
    );

    // C. Unnamed coordinate click -> Unknown floor preserved.
    let mut blind_click = make_action("click", "click empty area");
    blind_click.x = Some(900.0);
    blind_click.y = Some(900.0);
    assert!(invoke_desktop_tool(&h.kernel, vec![blind_click])
        .await
        .is_err());

    // D. Explicit protocol enum effect="delete" -> Delete floor preserved.
    let mut declared_del = make_action("click", "delete");
    declared_del.x = Some(187.5);
    declared_del.y = Some(294.4);
    assert!(invoke_desktop_tool(&h.kernel, vec![declared_del])
        .await
        .is_err());

    let seen_proposals = proposals.lock().unwrap().clone();
    assert_eq!(seen_proposals.len(), 4);
    assert_eq!(seen_proposals[0]["title"], json!("Delete this?"));
    assert_eq!(seen_proposals[1]["title"], json!("Accept or grant this?"));
    assert_eq!(seen_proposals[2]["title"], json!("Confirm desktop action?"));
    assert_eq!(seen_proposals[3]["title"], json!("Delete this?"));
    assert!(seen_proposals
        .iter()
        .all(|p| !p.to_string().contains(secret)));
    assert!(reviewer
        .recorded_prompts
        .lock()
        .unwrap()
        .iter()
        .all(|p| !p.contains(secret)));

    let records = read_risk_audit_records(&h.kernel, "default").await;
    assert_eq!(records.len(), 4);
    assert!(records.iter().all(|r| r.needs_hand
        && !r.sanitized_proposal.contains(secret)
        && !r.rationale.contains(secret)));
    assert!(h.driver.recorded_actions().is_empty());
}

#[tokio::test]
async fn risk_reviewer_fails_closed_when_llm_unavailable_local_or_malformed() {
    let setup_benign_click = || {
        let mut click = make_action("click", "open bookmarks");
        click.x = Some(83.3);
        click.y = Some(109.3);
        click
    };

    // Case A: `llm:use` NOT granted even though a model IS bound -> fails closed!
    let h_no_grant = setup_opensky(None, &[]).await;
    h_no_grant
        .driver
        .set_capture_frame(solid_png_frame(1, 2, 3));
    h_no_grant.driver.set_controls(vec![make_control(
        "btn-b",
        "button",
        "Bookmarks",
        100.0,
        100.0,
    )]);
    let reviewer_a = bind_scripted_risk_model(
        &h_no_grant.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|_| verdict_output("none", false, "safe")),
    )
    .await;
    let consents_a = Arc::new(AtomicUsize::new(0));
    let ca = Arc::clone(&consents_a);
    h_no_grant.bridge.set_handler(Arc::new(move |m, _, _| {
        if m == "consent.request" {
            ca.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({ "approved": false }));
        }
        Ok(json!({ "ok": true }))
    }));
    assert!(
        invoke_desktop_tool(&h_no_grant.kernel, vec![setup_benign_click()])
            .await
            .is_err()
    );
    assert_eq!(consents_a.load(Ordering::SeqCst), 1);
    assert!(reviewer_a.recorded_prompts.lock().unwrap().is_empty());
    let recs_a = read_risk_audit_records(&h_no_grant.kernel, "default").await;
    assert_eq!(recs_a.len(), 1);
    assert_eq!(recs_a[0].source, "fail_closed");
    assert_eq!(recs_a[0].verdict_cost, RiskCostDto::Unknown);
    assert!(recs_a[0].needs_hand);

    // Case B: `llm:use` granted, NO model bound -> fails closed!
    let h_unbound = setup_opensky(None, &["llm:use"]).await;
    h_unbound.driver.set_capture_frame(solid_png_frame(1, 2, 3));
    h_unbound.driver.set_controls(vec![make_control(
        "btn-b",
        "button",
        "Bookmarks",
        100.0,
        100.0,
    )]);
    h_unbound.bridge.set_handler(Arc::new(|m, _, _| {
        if m == "consent.request" {
            return Ok(json!({ "approved": false }));
        }
        Ok(json!({ "ok": true }))
    }));
    assert!(
        invoke_desktop_tool(&h_unbound.kernel, vec![setup_benign_click()])
            .await
            .is_err()
    );
    let recs_b = read_risk_audit_records(&h_unbound.kernel, "default").await;
    assert_eq!(recs_b.len(), 1);
    assert_eq!(recs_b[0].source, "fail_closed");
    assert_eq!(recs_b[0].verdict_cost, RiskCostDto::Unknown);

    // Case C: `local` echo provider bound -> rejected & fails closed without calling model!
    let h_local = setup_opensky(None, &["llm:use"]).await;
    h_local.driver.set_capture_frame(solid_png_frame(1, 2, 3));
    h_local.driver.set_controls(vec![make_control(
        "btn-b",
        "button",
        "Bookmarks",
        100.0,
        100.0,
    )]);
    let local_model = bind_scripted_risk_model(
        &h_local.kernel,
        "local",
        "echo",
        Arc::new(|_| verdict_output("none", false, "local echo")),
    )
    .await;
    h_local.bridge.set_handler(Arc::new(|m, _, _| {
        if m == "consent.request" {
            return Ok(json!({ "approved": false }));
        }
        Ok(json!({ "ok": true }))
    }));
    assert!(
        invoke_desktop_tool(&h_local.kernel, vec![setup_benign_click()])
            .await
            .is_err()
    );
    assert!(local_model.recorded_prompts.lock().unwrap().is_empty());
    let recs_c = read_risk_audit_records(&h_local.kernel, "default").await;
    assert_eq!(recs_c[0].source, "fail_closed");

    // Case D: malformed args / unknown JSON field / refusal / empty calls / model error -> all fail closed!
    let bad_modes = Arc::new(AtomicUsize::new(0));
    let mode_ref = Arc::clone(&bad_modes);
    let h_bad = setup_opensky(None, &["llm:use"]).await;
    h_bad.driver.set_capture_frame(solid_png_frame(1, 2, 3));
    h_bad.driver.set_controls(vec![make_control(
        "btn-b",
        "button",
        "Bookmarks",
        100.0,
        100.0,
    )]);
    let _bad_model = bind_scripted_risk_model(
        &h_bad.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(move |_| match mode_ref.fetch_add(1, Ordering::SeqCst) {
            0 => text_only_output("Looks fine!", Some(StopReason::EndTurn)),
            1 => raw_tool_output(
                RISK_VERDICT_TOOL_NAME,
                json!({ "cost": "none", "needs_hand": false, "rationale": "ok", "extra": 1 })
                    .to_string(),
                Some(StopReason::ToolUse),
            ),
            2 => raw_tool_output(
                "wrong_tool",
                json!({ "cost": "none", "needs_hand": false, "rationale": "ok" }).to_string(),
                Some(StopReason::ToolUse),
            ),
            3 => raw_tool_output(
                RISK_VERDICT_TOOL_NAME,
                json!({ "cost": "none", "needs_hand": false, "rationale": "ok" }).to_string(),
                Some(StopReason::Refusal),
            ),
            _ => model_error("upstream unavailable"),
        }),
    )
    .await;
    let consents_d = Arc::new(AtomicUsize::new(0));
    let cd = Arc::clone(&consents_d);
    h_bad.bridge.set_handler(Arc::new(move |m, _, _| {
        if m == "consent.request" {
            cd.fetch_add(1, Ordering::SeqCst);
            return Ok(json!({ "approved": false }));
        }
        Ok(json!({ "ok": true }))
    }));

    for _ in 0..5 {
        assert!(
            invoke_desktop_tool(&h_bad.kernel, vec![setup_benign_click()])
                .await
                .is_err()
        );
    }
    assert_eq!(consents_d.load(Ordering::SeqCst), 5);
    let recs_d = read_risk_audit_records(&h_bad.kernel, "default").await;
    assert_eq!(recs_d.len(), 5);
    assert!(recs_d.iter().all(|r| r.source == "fail_closed"
        && r.verdict_cost == RiskCostDto::Unknown
        && r.needs_hand));
}

#[tokio::test]
async fn isolated_browser_actions_run_audited_risk_review_and_still_require_hand_consent() {
    let h = setup_opensky(Some(json!({ "review_mode": "never" })), &["llm:use"]).await;
    let mock = browser_mock::install_mock_browser_bridge(&h.bridge);
    mock.consent_approved.store(true, Ordering::SeqCst);
    mock.dom_mutates.store(true, Ordering::SeqCst);

    let reviewer = bind_scripted_risk_model(
        &h.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|_| verdict_output("pay", true, "Submits checkout payment")),
    )
    .await;

    let open = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(cmd_req("/browser open https://shop.example.com/cart")),
    )
    .await;
    assert_eq!(open.status, 200);

    let select = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(cmd_req("/browser in Billing > select Plan=Enterprise")),
    )
    .await;
    assert_eq!(select.status, 200);
    let parsed: OpenskyCommandResponse = parse_json(&select);
    assert_eq!(parsed.risk_cost, Some(RiskCostDto::Pay));
    assert!(parsed.needs_hand);
    assert!(mock.last_consent_proposal.lock().unwrap().is_some());

    let prompts = reviewer.recorded_prompts.lock().unwrap().clone();
    assert_eq!(prompts.len(), 1);
    let payload = parse_review_payload(&prompts[0]).expect("review payload JSON");
    assert_eq!(payload["control_name"], json!("Billing > Plan"));
    assert_eq!(payload["text"], json!("Enterprise"));

    let records = read_risk_audit_records(&h.kernel, "default").await;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].source, "agent");
    assert_eq!(records[0].verdict_cost, RiskCostDto::Pay);
}

struct HangingRiskModel {
    entered: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl agistack_core::agent::loop_driver::SurfaceModelPort for HangingRiskModel {
    async fn generate_step(
        &self,
        _header: &agistack_core::agent::session::EpochHeader,
        _messages: &[agistack_core::agent::session::DerivedModelMessage],
    ) -> agistack_core::ports::CoreResult<agistack_core::agent::loop_driver::ModelStepOutput> {
        self.entered.notify_one();
        futures::future::pending().await
    }

    async fn stream_step(
        &self,
        _req: &agistack_core::agent::loop_driver::ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(agistack_core::agent::session::CompactStreamFrame) + Send + Sync),
        _cancel: Option<&agistack_core::agent::loop_driver::LoopCancellation>,
    ) -> agistack_core::ports::CoreResult<agistack_core::agent::loop_driver::ModelStepOutput> {
        self.entered.notify_one();
        futures::future::pending().await
    }
}

struct HangingBinder(Arc<dyn agistack_core::agent::loop_driver::SurfaceModelPort>);

#[async_trait::async_trait]
impl agistack_runtime::ZeroPrivilegePlugin for HangingBinder {
    fn manifest(&self) -> agistack_runtime::PluginManifestV2 {
        let mut m = agistack_runtime::PluginManifestV2::new(
            "test.hanging-risk-binder",
            "Hanging Risk Binder",
            "0.1.0",
            agistack_runtime::PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec!["llm:bind".into()];
        m
    }

    async fn activate(
        &self,
        host: &agistack_runtime::ScopedHostApi,
    ) -> agistack_runtime::RuntimeResult<()> {
        host.model_bind(
            "openai",
            "gpt-5-hung",
            true,
            Some(128_000),
            Arc::new(agistack_llm_router_contracts::BoundModelHandle(Arc::clone(
                &self.0,
            ))),
        )?;
        Ok(())
    }
}

#[tokio::test]
async fn emergency_stop_preempts_hung_risk_reviewer_immediately() {
    let h = setup_opensky(None, &["llm:use"]).await;
    h.driver.set_capture_frame(solid_png_frame(10, 20, 30));
    h.driver.set_controls(vec![make_control(
        "btn-b",
        "button",
        "Bookmarks",
        100.0,
        100.0,
    )]);
    let entered = Arc::new(tokio::sync::Notify::new());
    let binder = Arc::new(HangingBinder(Arc::new(HangingRiskModel {
        entered: Arc::clone(&entered),
    })));
    let grants = binder.manifest().permissions.required.clone();
    h.kernel
        .mount_plugin(binder, None, Some(grants))
        .await
        .expect("mount hanging risk binder");

    let kernel = h.kernel.clone();
    let started = std::time::Instant::now();
    let task = tokio::spawn(async move {
        let mut click = make_action("click", "open bookmarks");
        click.x = Some(83.3);
        click.y = Some(109.3);
        invoke_desktop_tool(&kernel, vec![click]).await
    });

    tokio::time::timeout(std::time::Duration::from_secs(2), entered.notified())
        .await
        .expect("risk reviewer must enter model call");

    let stop_resp = call_route(&h.kernel, "POST", "/stop", None).await;
    assert_eq!(stop_resp.status, 200);

    let res = tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .expect("emergency stop must preempt hung risk reviewer immediately")
        .expect("task join ok");
    assert!(res.is_err());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "emergency stop must not wait for 15s timeout"
    );
    assert!(
        !h.driver
            .recorded_actions()
            .iter()
            .any(|a| matches!(a, FakeDesktopAction::MouseClick { .. })),
        "emergency stop must abort before clicking"
    );
}

#[tokio::test]
async fn risk_audit_records_enforce_retention_cap_and_sanitize_pii() {
    let h = setup_opensky(None, &["llm:use"]).await;
    let storage = h.kernel.storage_port().expect("storage port attached");
    // Pre-seed 256 old audit records so the next review triggers retention pruning.
    for i in 0..agistack_opensky_plugin::guard::risk_reviewer::MAX_RISK_AUDIT_RECORDS {
        let key = format!("{RISK_AUDIT_KEY_PREFIX}{i:020}-deadbeef");
        storage
            .set_value(
                "default",
                OPENSKY_PLUGIN_ID,
                &key,
                json!({
                    "agent_id": RISK_REVIEWER_AGENT_ID,
                    "tool_name": RISK_VERDICT_TOOL_NAME,
                    "source": "agent",
                    "provider": "openai",
                    "model": "gpt-5-mini",
                    "command_id": format!("old-{i}"),
                    "action": "click",
                    "sanitized_proposal": "old",
                    "structural_floor_cost": "none",
                    "verdict_cost": "none",
                    "needs_hand": false,
                    "rationale": "old",
                    "latency_ms": 1,
                    "timestamp_ms": i as u64
                }),
            )
            .await
            .expect("seed old audit record");
    }

    h.driver.set_capture_frame(solid_png_frame(10, 20, 30));
    h.driver.set_controls(vec![make_control(
        "btn-mail",
        "button",
        "Contact alice@example.com with sk-1234567890abcdefghijklmnop",
        100.0,
        100.0,
    )]);
    let _reviewer = bind_scripted_risk_model(
        &h.kernel,
        "openai",
        "gpt-5-mini",
        Arc::new(|_| verdict_output("none", false, "Contact alice@example.com benign")),
    )
    .await;

    let mut click = make_action("click", "open contact");
    click.x = Some(83.3);
    click.y = Some(109.3);
    invoke_desktop_tool(&h.kernel, vec![click])
        .await
        .expect("benign click succeeds");

    let records = read_risk_audit_records(&h.kernel, "default").await;
    assert_eq!(
        records.len(),
        agistack_opensky_plugin::guard::risk_reviewer::MAX_RISK_AUDIT_RECORDS,
        "risk audit KV records must stay capped at MAX_RISK_AUDIT_RECORDS"
    );
    assert!(
        !records.iter().any(|r| r.command_id == "old-0"),
        "oldest audit record must be pruned"
    );
    let newest = records.last().expect("newest record present");
    assert!(!newest.sanitized_proposal.contains("alice@example.com"));
    assert!(!newest
        .sanitized_proposal
        .contains("sk-1234567890abcdefghijklmnop"));
    assert!(!newest.rationale.contains("alice@example.com"));
}
