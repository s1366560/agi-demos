#![cfg(feature = "in-host")]

#[path = "support/browser_mock.rs"]
mod browser_mock;
#[path = "support/browser_tests.rs"]
mod browser_tests;
#[path = "support/rebound.rs"]
mod rebound;
#[path = "support/recording_mock.rs"]
mod recording_mock;
mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_agent_runtime_contracts::{AGENT_RUNTIME_PLUGIN_ID, TOPIC_TOOLS_CATALOG};
use agistack_desktop_control::{ControlBounds, DesktopControlNode, FakeDesktopAction};
use agistack_opensky_contracts::{
    OpenskyCommandRequest, OpenskyCommandResponse, OpenskyDiagnosticsDto, OpenskyLessonDto,
    OpenskyStatusDto, OpenskyWorkflowDto, OpenskyWorkflowRunRequest, OPENSKY_PLUGIN_ID,
    TOOL_DESKTOP,
};
use agistack_opensky_plugin::OpenskyPlugin;
use agistack_runtime::{EventEnvelope, PluginHttpBody, PrincipalContext, ZeroPrivilegePlugin};
use futures::StreamExt;
use serde_json::{json, Value};

use rebound::MockReboundPublisher;
use support::{
    call_route, invoke_desktop_tool, make_action, make_control, parse_json, setup_opensky,
    solid_png_frame, MockAgentRuntime,
};

#[tokio::test]
async fn local_commands_run_offline_without_llm_or_agent_runtime() {
    let h = setup_opensky(None, &[]).await;

    // 0. Every route declared in agistack-plugin.toml is registered 1:1.
    let registered_routes = h.kernel.routes().list_for_plugin(OPENSKY_PLUGIN_ID);
    assert_eq!(
        registered_routes.len(),
        agistack_opensky_plugin::manifest().routes.len(),
        "all 24 routes declared in agistack-plugin.toml must be registered 1:1"
    );

    // 1. Hotkeys and Tray were bound strictly on publication.
    let calls = h.bridge.recorded_calls();
    assert!(calls.iter().any(|c| c.method == "surface.bind_hotkeys"));
    assert!(calls.iter().any(|c| c.method == "surface.set_tray_status"));

    // Parallel candidate preparation MUST NOT invoke side-effectful OS surface calls before commit.
    let calls_before_candidate = h.bridge.recorded_calls().len();
    let deferred = h
        .kernel
        .defer_lifecycle([OPENSKY_PLUGIN_ID].into_iter())
        .unwrap();
    deferred
        .view()
        .run(async {
            h.kernel
                .unload_plugin(OPENSKY_PLUGIN_ID, false)
                .await
                .unwrap();
            let candidate = Arc::new(OpenskyPlugin::new());
            let grants = candidate.manifest().permissions.required.clone();
            h.kernel
                .mount_plugin(candidate, None, Some(grants))
                .await
                .unwrap();
        })
        .await;
    assert_eq!(
        h.bridge.recorded_calls().len(),
        calls_before_candidate,
        "parallel candidate preparation must not bind hotkeys or touch Tray before publication"
    );
    deferred.commit().await;
    assert!(h.bridge.recorded_calls().len() > calls_before_candidate);

    // 2. Populate controls and subscribe to SSE stream.
    h.driver.set_controls(vec![
        make_control("btn-1", "button", "Refresh", 120.0, 140.0),
        make_control("btn-2", "button", "Settings", 300.0, 140.0),
    ]);

    let sse_resp = call_route(&h.kernel, "GET", "/stream", None).await;
    assert_eq!(sse_resp.status, 200);
    let PluginHttpBody::Stream(mut sse_stream) = sse_resp.body else {
        panic!("GET /stream must return SSE body stream");
    };
    let initial_chunk = tokio::time::timeout(Duration::from_secs(2), sse_stream.next())
        .await
        .expect("initial SSE frame timeout")
        .expect("initial SSE frame present")
        .expect("initial SSE frame ok");
    assert!(String::from_utf8_lossy(&initial_chunk).contains("\"kind\":\"status\""));

    // 3. Offline local commands with ZERO LLM and ZERO agent-runtime installed.
    for (cmd_text, expected_status) in [
        ("scroll down", "completed"),
        ("more", "completed"),
        ("show numbers", "completed"),
        ("click 1", "completed"),
        ("hide numbers", "completed"),
        ("type hello offline", "completed"),
        ("press primary+c", "completed"),
        ("screenshot", "completed"),
        ("use this window", "completed"),
        ("check my computer", "completed"),
        ("open calculator", "completed"),
        ("stop", "stopped"),
    ] {
        let resp = call_route(
            &h.kernel,
            "POST",
            "/command",
            Some(json!(OpenskyCommandRequest {
                text: cmd_text.into(),
                locale: Some("en".into()),
                source: Some("bar".into()),
                session_id: None,
                display_id: None,
                window_only: None,
            })),
        )
        .await;
        assert_eq!(
            resp.status,
            200,
            "local command '{cmd_text}' failed: {}",
            String::from_utf8_lossy(resp.body_bytes())
        );
        let parsed: OpenskyCommandResponse = parse_json(&resp);
        assert!(parsed.handled_locally);
        assert_eq!(parsed.status, expected_status);
    }

    let actions = h.driver.recorded_actions();
    let scroll_count = actions
        .iter()
        .filter(|a| matches!(a, FakeDesktopAction::MouseScroll { .. }))
        .count();
    assert!(scroll_count >= 2);
    assert!(actions
        .iter()
        .any(|a| matches!(a, FakeDesktopAction::TypeText { text } if text == "hello offline")));
    assert!(actions.iter().any(
        |a| matches!(a, FakeDesktopAction::WindowLock { window_id: Some(w) } if w == "win-1")
    ));
    assert!(actions
        .iter()
        .any(|a| matches!(a, FakeDesktopAction::ReleaseAllModifiers)));

    // WindowOnly lock rejects desktop actions when foreground switches away from locked win-1.
    h.driver.clear_actions();
    h.driver
        .simulate_focus_drift("win-other", "other.app", "Other Window", 7777);
    let mut blocked_type = make_action("type", "none");
    blocked_type.text = Some("should-not-type".into());
    let lock_err = invoke_desktop_tool(&h.kernel, vec![blocked_type]).await;
    assert!(lock_err.is_err());
    assert!(h.driver.recorded_actions().is_empty());

    // 4. Verify diagnostics and status offline.
    let diag: OpenskyDiagnosticsDto =
        parse_json(&call_route(&h.kernel, "GET", "/diagnostics", None).await);
    assert_eq!(diag.platform, "fake");
    assert!(diag.all_ok);

    let status: OpenskyStatusDto = parse_json(&call_route(&h.kernel, "GET", "/status", None).await);
    assert!(status.mounted);
    assert!(status.window_locked);
    assert_eq!(status.locked_window_title.as_deref(), Some("Demo Window"));
}

#[tokio::test]
async fn guard_aborts_without_retry_on_post_approval_focus_or_pixel_drift() {
    let h = setup_opensky(None, &[]).await;
    h.driver.set_capture_frame(solid_png_frame(10, 20, 30));
    h.driver.set_controls(vec![DesktopControlNode {
        id: "btn-del".into(),
        role: "button".into(),
        name: "Delete \u{202E}file".into(),
        value: None,
        bounds: ControlBounds {
            x: 100.0,
            y: 100.0,
            width: 120.0,
            height: 40.0,
        },
        enabled: true,
        focused: true,
        is_password: false,
        actions: vec!["press".into()],
    }]);

    // Part A: Focus drift injected right before approval returns.
    let consent_calls = Arc::new(AtomicUsize::new(0));
    let captured_proposal = Arc::new(Mutex::new(None::<Value>));
    let drv_for_focus = Arc::clone(&h.driver);
    let calls_for_focus = Arc::clone(&consent_calls);
    let proposal_slot = Arc::clone(&captured_proposal);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, params| {
            if method == "consent.request" {
                calls_for_focus.fetch_add(1, Ordering::SeqCst);
                *proposal_slot.lock().unwrap() = Some(params.clone());
                drv_for_focus.simulate_focus_drift("win-spoof", "evil.app", "Spoofed Dialog", 9999);
                return Ok(json!({ "approved": true }));
            }
            Ok(json!({ "ok": true }))
        }));

    let mut click_del = make_action("click", "delete");
    click_del.x = Some(80.0);
    click_del.y = Some(110.0);
    let res = invoke_desktop_tool(&h.kernel, vec![click_del]).await;
    assert!(res.is_err());
    let err_msg = res.unwrap_err().to_string();
    assert!(err_msg.contains("drift") || err_msg.contains("focus"));
    assert_eq!(consent_calls.load(Ordering::SeqCst), 1);
    assert!(h.driver.recorded_actions().is_empty());

    let proposal = captured_proposal
        .lock()
        .unwrap()
        .clone()
        .expect("consent.request must have received proposal");
    assert!(proposal["summary"]
        .as_str()
        .unwrap_or("")
        .contains("[U+202E]"));
    assert!(proposal["preview_image_base64"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    // Part B: Pixel patch drift injected right before approval returns.
    h.driver
        .set_foreground_identity("win-1", "demo.app", "Demo Window", 4242);
    h.driver.clear_actions();
    consent_calls.store(0, Ordering::SeqCst);
    let drv_for_pixel = Arc::clone(&h.driver);
    let calls_for_pixel = Arc::clone(&consent_calls);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, _params| {
            if method == "consent.request" {
                calls_for_pixel.fetch_add(1, Ordering::SeqCst);
                drv_for_pixel.set_capture_frame(solid_png_frame(240, 250, 10));
                return Ok(json!({ "approved": true }));
            }
            Ok(json!({ "ok": true }))
        }));

    let mut click_pay = make_action("click", "pay");
    click_pay.x = Some(80.0);
    click_pay.y = Some(110.0);
    let pixel_res = invoke_desktop_tool(&h.kernel, vec![click_pay]).await;
    assert!(pixel_res.is_err());
    assert_eq!(consent_calls.load(Ordering::SeqCst), 1);
    assert!(h.driver.recorded_actions().is_empty());

    // Part C: Epoch bump during consent aborts cleanly with ZERO clicks.
    h.driver.clear_actions();
    let arbiter_for_hook = Arc::clone(&h.arbiter);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, _params| {
            if method == "consent.request" {
                arbiter_for_hook.bump_epoch();
                return Ok(json!({ "approved": true }));
            }
            Ok(json!({ "ok": true }))
        }));
    let mut click_epoch = make_action("click", "delete");
    click_epoch.x = Some(80.0);
    click_epoch.y = Some(110.0);
    assert!(invoke_desktop_tool(&h.kernel, vec![click_epoch])
        .await
        .is_err());
    assert!(h.driver.recorded_actions().is_empty());
}

#[tokio::test]
async fn model_or_realtime_rebind_resets_review_mode_and_share_controls() {
    let h = setup_opensky(
        Some(json!({
            "review_mode": "never",
            "share_controls": true,
            "require_hand_for_risky": true,
        })),
        &[],
    )
    .await;
    h.kernel
        .mount_plugin(Arc::new(MockReboundPublisher), None, None)
        .await
        .unwrap();

    h.driver.set_controls(vec![make_control(
        "btn-send", "button", "Send", 100.0, 100.0,
    )]);

    let consent_count = Arc::new(AtomicUsize::new(0));
    let count_ref = Arc::clone(&consent_count);
    h.bridge
        .set_handler(Arc::new(move |method, _scope, _params| {
            if method == "consent.request" {
                count_ref.fetch_add(1, Ordering::SeqCst);
                return Ok(json!({ "approved": true }));
            }
            Ok(json!({ "ok": true }))
        }));

    // 1. Before rebind: share_controls=true exposes controls, review_mode=never skips Send consent.
    let shot1 = invoke_desktop_tool(&h.kernel, vec![make_action("screenshot", "none")])
        .await
        .expect("screenshot succeeds");
    let shot1_out: Value = serde_json::from_str(shot1["output"].as_str().unwrap()).unwrap();
    let controls = shot1_out["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 1);
    let send_ref = controls[0]["control_ref"].as_str().unwrap().to_string();

    let mut click_send = make_action("click_control", "send");
    click_send.control_ref = Some(send_ref);
    invoke_desktop_tool(&h.kernel, vec![click_send])
        .await
        .expect("non-hand Send executes under review_mode=never");
    assert_eq!(consent_count.load(Ordering::SeqCst), 0);

    // 2. Publish llm.model.rebound -> resets review_mode never->matters and share_controls->false.
    let delivered_model = h
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "llm.model.rebound",
            "test.llm.publisher",
            &PrincipalContext::system(),
            json!({ "provider": "openai", "model": "gpt-5" }),
        ))
        .await;
    assert!(delivered_model >= 1);

    let settings_after_model = h
        .kernel
        .context()
        .settings()
        .get_redacted(&format!("plugin:{OPENSKY_PLUGIN_ID}"))
        .unwrap();
    assert_eq!(settings_after_model["review_mode"], json!("matters"));
    assert_eq!(settings_after_model["share_controls"], json!(false));

    let shot2 = invoke_desktop_tool(&h.kernel, vec![make_action("screenshot", "none")])
        .await
        .unwrap();
    let shot2_out: Value = serde_json::from_str(shot2["output"].as_str().unwrap()).unwrap();
    assert!(shot2_out.get("controls").is_none());

    let mut click_send_after = make_action("click", "send");
    click_send_after.x = Some(70.0);
    click_send_after.y = Some(105.0);
    invoke_desktop_tool(&h.kernel, vec![click_send_after])
        .await
        .unwrap();
    assert_eq!(consent_count.load(Ordering::SeqCst), 1);

    // 3. Re-enable never + share_controls, then publish llm.realtime.rebound -> resets both again.
    let mut updated = settings_after_model.clone();
    updated["review_mode"] = json!("never");
    updated["share_controls"] = json!(true);
    h.kernel
        .context()
        .settings()
        .update(&format!("plugin:{OPENSKY_PLUGIN_ID}"), updated)
        .unwrap();

    let delivered_rt = h
        .kernel
        .events()
        .publish(EventEnvelope::new(
            "llm.realtime.rebound",
            "test.llm.publisher",
            &PrincipalContext::system(),
            json!({ "provider": "openai", "model": "gpt-realtime" }),
        ))
        .await;
    assert!(delivered_rt >= 1);

    let settings_after_rt = h
        .kernel
        .context()
        .settings()
        .get_redacted(&format!("plugin:{OPENSKY_PLUGIN_ID}"))
        .unwrap();
    assert_eq!(settings_after_rt["review_mode"], json!("matters"));
    assert_eq!(settings_after_rt["share_controls"], json!(false));

    let status: OpenskyStatusDto = parse_json(&call_route(&h.kernel, "GET", "/status", None).await);
    assert!(status.model_bound);
    assert!(status.realtime_bound);
    assert_eq!(status.active_model.as_deref(), Some("openai/gpt-5"));
    assert_eq!(
        status.active_realtime_model.as_deref(),
        Some("openai/gpt-realtime")
    );
}

#[tokio::test]
async fn floating_bar_non_local_command_invokes_agent_runtime_with_narrowed_desktop_tool() {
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
        .unwrap();

    // 1. Verify tools.catalog advertises `desktop` with host_consent_surface=true and risk flags.
    let catalog_env = EventEnvelope::new(
        TOPIC_TOOLS_CATALOG,
        AGENT_RUNTIME_PLUGIN_ID,
        &PrincipalContext::local_desktop(),
        json!({ "session_id": "opensky-desktop-local-owner", "tools": [] }),
    );
    let catalog = h
        .kernel
        .events()
        .run_intercept(
            catalog_env,
            Arc::new(|e| Box::pin(async move { Ok(e.payload) })),
        )
        .await
        .unwrap();
    let desktop_tool = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == TOOL_DESKTOP)
        .expect("desktop tool must be advertised on tools.catalog");
    assert_eq!(desktop_tool["plugin_id"], OPENSKY_PLUGIN_ID);
    assert_eq!(desktop_tool["read_only"], false);
    assert_eq!(desktop_tool["mutating"], true);
    assert_eq!(desktop_tool["elevated"], true);
    assert_eq!(desktop_tool["host_consent_surface"], true);

    // 2. Submit a non-local command from the Floating Bar.
    let resp = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!(OpenskyCommandRequest {
            text: "Summarize the quarterly revenue chart on screen".into(),
            locale: Some("en".into()),
            source: Some("bar".into()),
            session_id: None,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(resp.status, 200);
    let cmd_resp: OpenskyCommandResponse = parse_json(&resp);
    assert!(!cmd_resp.handled_locally);
    assert_eq!(cmd_resp.status, "completed");

    let sends = recorded_sends.lock().unwrap().clone();
    assert_eq!(sends.len(), 1);
    let sent = &sends[0];
    assert!(sent["session_id"]
        .as_str()
        .unwrap_or("")
        .starts_with("opensky-desktop-"));
    assert_eq!(sent["bypass_execution_router"], json!(true));
    assert_eq!(sent["allowed_tools_override"], json!(["desktop"]));
    assert!(sent["system_prompt_override"]
        .as_str()
        .is_some_and(|s| s.contains("desktop") && s.contains("Opensky")));
    let inline = sent["inline_attachments"].as_array().unwrap();
    assert_eq!(inline.len(), 1);
    assert_eq!(inline[0]["media_type"], json!("image/png"));

    // 3. Verify `tools.invoke.desktop` screenshot returns valid ToolResult `media` array.
    let tool_resp = invoke_desktop_tool(&h.kernel, vec![make_action("screenshot", "none")])
        .await
        .unwrap();
    let media = tool_resp["media"].as_array().unwrap();
    assert_eq!(media.len(), 1);
    assert_eq!(media[0]["mime_type"], json!("image/png"));
    assert!(media[0]["artifact_path"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
}

#[tokio::test]
async fn workflow_save_run_with_wait_for_and_in_memory_learning_lesson_redacts_secrets() {
    let h = setup_opensky(None, &[]).await;
    h.bridge.set_handler(Arc::new(|method, _scope, _params| {
        if method == "consent.request" {
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));

    // Part A: Save a workflow with wait_for, click, {{greeting}} placeholder, and expect checked.
    let create_resp = call_route(
        &h.kernel,
        "POST",
        "/workflows",
        Some(json!({
            "name": "greet-and-confirm",
            "description": "Wait for Submit button, click it, type greeting, expect checked Confirm",
            "lines": [
                "wait for Submit",
                "click Submit",
                "type {{greeting}}",
                "expect checked Confirm"
            ]
        })),
    )
    .await;
    assert_eq!(create_resp.status, 200);
    let created: OpenskyWorkflowDto = parse_json(&create_resp);
    assert_eq!(created.steps.len(), 4);
    assert_eq!(created.variables, vec!["greeting".to_string()]);

    let missing_var_resp = call_route(
        &h.kernel,
        "POST",
        &format!("/workflows/{}/run", created.id),
        Some(json!(OpenskyWorkflowRunRequest::default())),
    )
    .await;
    assert_eq!(missing_var_resp.status, 400);

    let drv_bg = Arc::clone(&h.driver);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let mut confirm = make_control("chk-confirm", "checkbox", "Confirm", 260.0, 200.0);
        confirm.value = Some("checked".into());
        drv_bg.set_controls(vec![
            make_control("btn-submit", "button", "Submit", 100.0, 200.0),
            confirm,
        ]);
    });

    let mut vars = BTreeMap::new();
    vars.insert("greeting".into(), "Hello Opensky".into());
    let run_resp = call_route(
        &h.kernel,
        "POST",
        &format!("/workflows/{}/run", created.id),
        Some(json!(OpenskyWorkflowRunRequest {
            variables: vars,
            display_id: None,
            window_only: None,
        })),
    )
    .await;
    assert_eq!(run_resp.status, 200);
    assert!(h
        .driver
        .recorded_actions()
        .iter()
        .any(|a| matches!(a, FakeDesktopAction::TypeText { text } if text == "Hello Opensky")));

    // Part B: In-memory learning lesson records strictly sanitized steps with ZERO raw secrets.
    let start_resp = call_route(
        &h.kernel,
        "POST",
        "/learning/start",
        Some(json!({ "name": "daily-checkin" })),
    )
    .await;
    assert_eq!(start_resp.status, 200);
    assert!(parse_json::<OpenskyLessonDto>(&start_resp).active);

    h.driver.set_controls(vec![make_control(
        "btn-pii",
        "button",
        "Account alice@example.com card 4532-1234-5678-9012 key sk-live-secret9876543210",
        100.0,
        120.0,
    )]);
    let mut click_pii = make_action("click", "none");
    click_pii.x = Some(70.0);
    click_pii.y = Some(125.0);
    let mut type_secret = make_action("type", "none");
    type_secret.text = Some("SuperSecretPassword123!".into());
    invoke_desktop_tool(&h.kernel, vec![click_pii, type_secret])
        .await
        .expect("actions execute during learning");

    let review_resp = call_route(&h.kernel, "POST", "/learning/review", Some(json!({}))).await;
    assert_eq!(review_resp.status, 200);
    let reviewed: OpenskyLessonDto = parse_json(&review_resp);
    let joined = reviewed.steps.join("\n");
    assert!(!joined.contains("SuperSecretPassword123!"));
    assert!(!joined.contains("alice@example.com"));
    assert!(!joined.contains("4532-1234-5678-9012"));
    assert!(!joined.contains("sk-live-secret9876543210"));
    assert!(joined.contains("type {{input_"));

    let list_before: Vec<OpenskyWorkflowDto> =
        parse_json(&call_route(&h.kernel, "GET", "/workflows", None).await);
    assert!(!list_before.iter().any(|w| w.name == "daily-checkin"));

    let save_resp = call_route(&h.kernel, "POST", "/learning/save", Some(json!({}))).await;
    assert_eq!(save_resp.status, 200);
    assert_eq!(
        parse_json::<OpenskyWorkflowDto>(&save_resp).name,
        "daily-checkin"
    );
}

#[tokio::test]
async fn control_refs_are_single_use_and_clean_name_redacts_pii() {
    let h = setup_opensky(Some(json!({ "share_controls": true })), &[]).await;
    h.bridge.set_handler(Arc::new(|method, _scope, _params| {
        if method == "consent.request" {
            return Ok(json!({ "approved": true }));
        }
        Ok(json!({ "ok": true }))
    }));

    let mut pw_node = make_control("pw-1", "AXSecureTextField", "Master Password", 10.0, 200.0);
    pw_node.is_password = true;
    h.driver.set_controls(vec![
        make_control(
            "btn-pii",
            "button",
            "Notify bob@corp.io with sk-proj-abcdef1234567890 card 4111-1111-1111-1111 \u{202E}now",
            100.0,
            100.0,
        ),
        pw_node,
    ]);

    let shot1 = invoke_desktop_tool(&h.kernel, vec![make_action("screenshot", "none")])
        .await
        .expect("frame 1 screenshot");
    let shot1_out: Value = serde_json::from_str(shot1["output"].as_str().unwrap()).unwrap();
    let controls = shot1_out["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 1);

    let ctrl_ref = controls[0]["control_ref"].as_str().unwrap().to_string();
    let clean_label = controls[0]["name"].as_str().unwrap();

    let (prefix, idx) = ctrl_ref.split_once('-').unwrap();
    assert_eq!(prefix.len(), 13);
    assert!(prefix.starts_with('c'));
    assert!(prefix[1..].bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(idx.parse::<u32>().is_ok());

    assert!(!clean_label.contains("bob@corp.io"));
    assert!(!clean_label.contains("sk-proj-abcdef1234567890"));
    assert!(!clean_label.contains("4111-1111-1111-1111"));
    assert!(clean_label.contains("[email]"));
    assert!(clean_label.contains("[token]"));
    assert!(clean_label.contains("[card]"));
    assert!(clean_label.contains("[U+202E]"));

    let mut click1 = make_action("click_control", "none");
    click1.control_ref = Some(ctrl_ref.clone());
    invoke_desktop_tool(&h.kernel, vec![click1])
        .await
        .expect("first use of control_ref must succeed");
    let count_after_first = h.driver.recorded_actions().len();
    assert!(count_after_first >= 1);

    let mut click2 = make_action("click_control", "none");
    click2.control_ref = Some(ctrl_ref.clone());
    assert!(invoke_desktop_tool(&h.kernel, vec![click2]).await.is_err());
    assert_eq!(h.driver.recorded_actions().len(), count_after_first);

    let shot2 = invoke_desktop_tool(&h.kernel, vec![make_action("screenshot", "none")])
        .await
        .expect("frame 2 screenshot");
    let shot2_out: Value = serde_json::from_str(shot2["output"].as_str().unwrap()).unwrap();
    let ctrl_ref_2 = shot2_out["controls"][0]["control_ref"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(
        ctrl_ref.split_once('-').unwrap().0,
        ctrl_ref_2.split_once('-').unwrap().0
    );

    // Zoom close-up budget caps strictly at 3 crops per turn.
    let mut zoom = make_action("zoom", "none");
    zoom.x = Some(0.0);
    zoom.y = Some(0.0);
    zoom.w = Some(500.0);
    zoom.h = Some(500.0);
    let four_zooms = vec![zoom.clone(), zoom.clone(), zoom.clone(), zoom];
    assert!(invoke_desktop_tool(&h.kernel, four_zooms).await.is_err());
}

#[tokio::test]
async fn opensky_browser_commands_require_hand_consent_and_verify_post_commit_dom_change() {
    let h = setup_opensky(Some(json!({ "review_mode": "never" })), &[]).await;
    let mock = browser_mock::install_mock_browser_bridge(&h.bridge);
    let run_cmd = |text: &str| {
        call_route(
            &h.kernel,
            "POST",
            "/command",
            Some(json!(OpenskyCommandRequest {
                text: text.into(),
                locale: Some("en".into()),
                source: Some("bar".into()),
                session_id: None,
                display_id: None,
                window_only: None,
            })),
        )
    };

    // 1. Open isolated HTTPS browser session.
    let open_resp = run_cmd("open browser https://shop.example.com/checkout").await;
    assert_eq!(open_resp.status, 200);
    assert!(parse_json::<OpenskyCommandResponse>(&open_resp).handled_locally);

    // 2. Denied hand consent blocks commit even when review_mode == "never".
    let denied = run_cmd("browser in Checkout > click Submit").await;
    assert_eq!(denied.status, 403);
    assert_eq!(mock.commit_calls.load(Ordering::SeqCst), 0);
    let proposal = mock.last_consent_proposal.lock().unwrap().clone().unwrap();
    assert_eq!(proposal["requires_scroll"], json!(true));
    assert!(proposal["preview_image_base64"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));

    // 3. Approved consent with NO post-commit DOM/pixel mutation fails without automatic retries.
    mock.consent_approved.store(true, Ordering::SeqCst);
    let no_change = run_cmd("browser type Email=alice@example.com").await;
    assert_ne!(no_change.status, 200);
    assert_eq!(mock.commit_calls.load(Ordering::SeqCst), 1);

    // 4. Approved consent with verified post-commit DOM change succeeds.
    mock.dom_mutates.store(true, Ordering::SeqCst);
    let ok_select = run_cmd("browser select Shipping=Express").await;
    assert_eq!(ok_select.status, 200);
    let parsed: OpenskyCommandResponse = parse_json(&ok_select);
    assert!(parsed.handled_locally);
    assert!(parsed.needs_hand);
    assert_eq!(parsed.status, "completed");
    assert_eq!(mock.commit_calls.load(Ordering::SeqCst), 2);

    // 5. Close isolated browser session.
    let closed = run_cmd("browser close").await;
    assert_eq!(closed.status, 200);
}

#[tokio::test]
async fn opensky_record_command_lists_saved_recording_via_recordings_route() {
    let h = setup_opensky(None, &[]).await;
    let webm = recording_mock::install_mock_recording_bridge(&h.bridge, 5000);
    let rec = call_route(
        &h.kernel,
        "POST",
        "/command",
        Some(json!({ "text": "record 5s", "locale": "en" })),
    )
    .await;
    assert_eq!(rec.status, 200);
    let stop = call_route(
        &h.kernel,
        "POST",
        "/recordings",
        Some(json!({ "action": "stop" })),
    )
    .await;
    assert_eq!(stop.status, 200);
    let list: Vec<agistack_opensky_contracts::OpenskyRecordingDto> =
        parse_json(&call_route(&h.kernel, "GET", "/recordings", None).await);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].status, "completed");
    assert_eq!(list[0].duration_seconds, 5);
    let saved = list[0].output_path.as_deref().expect("saved output_path");
    assert!(saved.ends_with(".webm") && saved.contains("agistack.opensky"));
    assert_eq!(std::fs::read(saved).expect("read saved webm"), webm);
}
