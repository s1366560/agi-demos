use super::*;

#[tokio::test]
async fn post_to_group_notice_vs_request_report_back_in_room_delegate_and_private_gate() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    let chief = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Chief".into(),
                is_main: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let alpha = new_bot(&rt, &c, "Alpha").await;
    let beta = new_bot(&rt, &c, "Beta").await;
    let outsider = new_bot(&rt, &c, "Outsider").await;
    let secret = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "Vault".into(),
                private: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "Engineering".into(),
                host_id: alpha.id.clone(),
                members: vec![alpha.id.clone(), beta.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let room_conv = format!("room:{}", room.id);

    // 1) post_to_group(intent: "notice"): Visible in room, 0 wakes in room.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "post_to_group",
            "text": "Heads up @Alpha @Beta: deploy frozen.",
            "post_to_group": {
                "group_id": room.id,
                "intent": "notice",
                "text": "Heads up @Alpha @Beta: deploy frozen."
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Posted notice to Engineering.",
            "verified": true,
            "verification": "post_to_group notice succeeded"
        }
    })));
    let runner = serve(&rt);
    let notice_req = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Notify Engineering"))
        .await
        .unwrap();
    wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == notice_req.task_id && t.state == BotState::Completed)
    })
    .await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(
        !snap.tasks.iter().any(|t| t.conversation_id == room_conv),
        "post_to_group(notice) must trigger 0 room wakes"
    );
    let notice_env = snap
        .messages
        .iter()
        .find(|e| e.conversation_id == room_conv && e.payload.text.contains("deploy frozen"))
        .expect("notice must be visible in room timeline");
    assert_eq!(notice_env.room_mode, Some(BotRoomMessageKind::Visible));
    assert!(notice_env.in_chat());

    // 2) post_to_group(intent: "request", report_back: true):
    //    Chief enters WaitingChildren, Beta runs in room, settles, Chief wakes once & synthesizes!
    let room_id_for_handler = room.id.clone();
    let beta_id_for_handler = beta.id.clone();
    ports.set_handler(move |prompt, _| {
        let name = prompt["identity"]["name"].as_str().unwrap_or_default();
        let req = prompt["request"].as_str().unwrap_or_default();
        let has_reviews = prompt
            .get("reviews")
            .and_then(Value::as_array)
            .is_some_and(|r| !r.is_empty());
        if name == "Chief" && req == "Ask Engineering for latency" && !has_reviews {
            return Ok(json!({
                "arguments": {
                    "action": "post_to_group",
                    "text": "Measure p99 latency",
                    "post_to_group": {
                        "group_id": room_id_for_handler,
                        "intent": "request",
                        "targets": [beta_id_for_handler],
                        "report_back": true
                    }
                }
            }));
        }
        if name == "Beta" && req == "Measure p99 latency" {
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": "p99 is 42ms",
                    "verified": true,
                    "verification": "measured"
                }
            }));
        }
        if name == "Chief" && has_reviews {
            let evidence = prompt["reviews"][0]["evidence"]
                .as_str()
                .unwrap_or_default();
            return Ok(json!({
                "arguments": {
                    "action": "answer",
                    "text": format!("Engineering reported: {evidence}"),
                    "verified": true,
                    "verification": "room report received"
                }
            }));
        }
        Ok(json!({
            "arguments": {
                "action": "answer",
                "text": "ok",
                "verified": true,
                "verification": "ok"
            }
        }))
    });
    let req_back = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Ask Engineering for latency"),
        )
        .await
        .unwrap();
    let snap_rb = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == req_back.task_id && t.state == BotState::Completed)
    })
    .await;
    let chief_task = snap_rb
        .tasks
        .iter()
        .find(|t| t.task_id == req_back.task_id)
        .unwrap();
    assert!(
        chief_task.result.contains("p99 is 42ms"),
        "Originator must wake with room child report, got: {}",
        chief_task.result
    );
    assert!(
        snap_rb.messages.iter().any(
            |e| e.conversation_id == room_conv && e.room_mode == Some(BotRoomMessageKind::Call)
        ),
        "post_to_group(request) must emit a Call envelope in room"
    );

    // 3) In-room delegate restricted strictly to room.members (reject outside Bot with guidance).
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "delegate",
            "text": "Ask outsider",
            "assignments": [
                {"target": format!("bot:{}", outsider.id), "objective": "Help out"}
            ]
        }
    })));
    let outside_req = rt
        .send(&c, msg(&room_conv, "Delegate outside"))
        .await
        .unwrap();
    let snap_out = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == outside_req.task_id && t.state == BotState::Failed)
    })
    .await;
    let failed = snap_out
        .tasks
        .iter()
        .find(|t| t.task_id == outside_req.task_id)
        .unwrap();
    assert!(
        failed.result.to_ascii_lowercase().contains("add")
            && failed.result.to_ascii_lowercase().contains("group"),
        "Outside room delegation must guide user to add Bot to group first, got: {}",
        failed.result
    );

    // 4a) Non-member regular Bot cannot post_to_group to a room it hasn't joined.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "post_to_group",
            "text": "Uninvited post",
            "post_to_group": {
                "group_id": room.id,
                "intent": "notice",
                "text": "Uninvited post"
            }
        }
    })));
    let outsider_post = rt
        .send(&c, msg(&format!("bot:{}", outsider.id), "Post uninvited"))
        .await
        .unwrap();
    let snap_non_member = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == outsider_post.task_id && t.state == BotState::Failed)
    })
    .await;
    assert!(!snap_non_member
        .messages
        .iter()
        .any(|e| e.conversation_id == room_conv && e.payload.text.contains("Uninvited post")));

    // 4b) Private Bot outbound gate on post_to_group: pauses in WaitingApproval; deny sends nothing!
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "post_to_group",
            "text": "Denied secret memo",
            "post_to_group": {
                "group_id": room.id,
                "intent": "notice",
                "text": "Denied secret memo"
            }
        }
    })));
    let priv_deny = rt
        .send(&c, msg(&format!("bot:{}", secret.id), "Share denied memo"))
        .await
        .unwrap();
    let snap_deny_wait = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == priv_deny.task_id && t.state == BotState::WaitingApproval)
    })
    .await;
    let deny_approval_id = snap_deny_wait
        .tasks
        .iter()
        .find(|t| t.task_id == priv_deny.task_id)
        .unwrap()
        .approval_id
        .clone();
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Understood, kept private.",
            "verified": true,
            "verification": "denied"
        }
    })));
    rt.control(
        &c,
        BotControl {
            task_id: priv_deny.task_id.clone(),
            action: "deny".into(),
            approval_id: deny_approval_id,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let snap_denied = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == priv_deny.task_id && t.state == BotState::Completed)
    })
    .await;
    assert!(!snap_denied
        .messages
        .iter()
        .any(|e| e.conversation_id == room_conv && e.payload.text.contains("Denied secret memo")));

    // 4c) Private Bot outbound gate on post_to_group: approve dispatches to room.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "post_to_group",
            "text": "Private memo summary",
            "post_to_group": {
                "group_id": room.id,
                "intent": "notice",
                "text": "Private memo summary"
            }
        }
    })));
    let priv_req = rt
        .send(&c, msg(&format!("bot:{}", secret.id), "Share memo"))
        .await
        .unwrap();
    let snap_wait = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == priv_req.task_id && t.state == BotState::WaitingApproval)
    })
    .await;
    let waiting = snap_wait
        .tasks
        .iter()
        .find(|t| t.task_id == priv_req.task_id)
        .unwrap();
    let approval = waiting.approval.as_ref().expect("peer approval details");
    assert_eq!(approval.kind, BotApprovalKind::Peer);
    assert_eq!(approval.target, room_conv);
    assert_eq!(approval.tool.as_deref(), Some("post_to_group"));
    assert!(approval
        .arguments
        .as_deref()
        .unwrap_or_default()
        .contains("Private memo summary"));
    assert!(
        !snap_wait.messages.iter().any(|e| {
            e.conversation_id == room_conv && e.payload.text.contains("Private memo summary")
        }),
        "Room must receive nothing before user approves Private Bot post_to_group"
    );

    // Approve -> dispatches to room and Private Bot finishes.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Shared after approval.",
            "verified": true,
            "verification": "approved"
        }
    })));
    rt.control(
        &c,
        BotControl {
            task_id: priv_req.task_id.clone(),
            action: "approve".into(),
            approval_id: waiting.approval_id.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let snap_approved = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == priv_req.task_id && t.state == BotState::Completed)
    })
    .await;
    assert!(snap_approved.messages.iter().any(|e| {
        e.conversation_id == room_conv && e.payload.text.contains("Private memo summary")
    }));

    runner.abort();
}

#[tokio::test]
async fn unified_room_workspace_pins_tools_defaults_to_ask_and_blocks_model_member_addition() {
    let ports = Arc::new(GroupPorts::default());
    ports.set_catalog_tools(workspace_catalog());
    ports.set_resolve("/shared/proj", "/shared/proj");
    ports.set_resolve("/vault/secret", "/vault/secret");
    ports.set_checkouts(vec![checkout_candidate("aa", "other", "/other/repo")]);
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    let chief = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Chief".into(),
                is_main: Some(true),
                autonomous: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let bob = new_bot(&rt, &c, "Bob").await;
    let extra = new_bot(&rt, &c, "Extra").await;
    let _priv_bot = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "Vault".into(),
                private: Some(true),
                autonomous: Some(false),
                workspace: "/vault/secret".into(),
                approval_mode: Some(BotApprovalMode::ReadOnly),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    // Notice > 2000 chars rejected.
    assert!(rt
        .save_room(
            &c,
            BotRoom {
                name: "LongNotice".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone()],
                notice: Some("x".repeat(2001)),
                ..Default::default()
            },
            false,
        )
        .await
        .is_err());

    // Workspace overlapping Private Bot rejected with WORKSPACE_CONFLICT.
    let overlap_err = rt
        .save_room(
            &c,
            BotRoom {
                name: "Overlap".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone()],
                workspace: Some("/vault/secret/sub".into()),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap_err();
    assert!(
        overlap_err.contains("WORKSPACE_CONFLICT"),
        "got: {overlap_err}"
    );

    // Setting Auto without confirm_auto=true is rejected.
    let auto_err = rt
        .save_room(
            &c,
            BotRoom {
                name: "AutoFail".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone()],
                workspace: Some("/shared/proj".into()),
                approval_mode: Some(BotApprovalMode::Auto),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap_err();
    assert!(!auto_err.is_empty());

    // Save room with unified workspace and approval_mode: None -> defaults to AskBeforeAction!
    let mut room = rt
        .save_room(
            &c,
            BotRoom {
                name: "Unified".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone(), bob.id.clone()],
                notice: Some("Follow coding standards strictly.".into()),
                workspace: Some("/shared/proj".into()),
                approval_mode: None,
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let room_conv = format!("room:{}", room.id);

    // 1) Autonomous Chief inside unified room: pinned to /shared/proj, select_workspace disabled,
    //    notice injected, and write pauses for WaitingApproval (AskBeforeAction default)!
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "tool",
            "text": "Writing readme",
            "tool": "write",
            "arguments": {"path": "README.md", "content": "hi"}
        }
    })));
    let runner = serve(&rt);
    let ask_req = rt.send(&c, msg(&room_conv, "Write readme")).await.unwrap();
    let snap_ask = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == ask_req.task_id && t.state == BotState::WaitingApproval)
    })
    .await;
    let ask_task = snap_ask
        .tasks
        .iter()
        .find(|t| t.task_id == ask_req.task_id)
        .unwrap();
    assert_eq!(ask_task.workspace.as_deref(), Some("/shared/proj"));

    let last_prompt = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    let last_tool = ports.seen_tools.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        last_prompt["room"]["notice"],
        json!("Follow coding standards strictly.")
    );
    assert!(
        last_prompt.get("workspaces").is_none(),
        "autonomous checkout picker must be disabled in unified room"
    );
    let actions = last_tool["parameters"]["properties"]["action"]["enum"]
        .as_array()
        .unwrap();
    assert!(
        !actions.contains(&json!("select_workspace")),
        "select_workspace must not be offered in unified room"
    );

    rt.control(
        &c,
        BotControl {
            task_id: ask_req.task_id,
            action: "cancel".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // 2) Model update_group attempting to add Extra to a unified-workspace room MUST fail.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "",
            "team_action": {
                "op": "update_group",
                "room_id": room.id,
                "members": [chief.id, bob.id, extra.id]
            }
        }
    })));
    let add_attempt = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Add Extra"))
        .await
        .unwrap();
    let snap_add = wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == add_attempt.task_id && t.state == BotState::Failed)
    })
    .await;
    let failed_add = snap_add
        .tasks
        .iter()
        .find(|t| t.task_id == add_attempt.task_id)
        .unwrap();
    assert!(
        failed_add
            .result
            .contains("This group has unified workspace permissions"),
        "got: {}",
        failed_add.result
    );

    // 3) Enable Auto with confirm_auto=true -> pins room_approvals, write runs automatically!
    room.approval_mode = Some(BotApprovalMode::Auto);
    let mut room = rt.save_room(&c, room, true).await.unwrap();
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "tool",
            "text": "Auto write",
            "tool": "write",
            "arguments": {"path": "AUTO.md", "content": "auto"}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Auto wrote AUTO.md",
            "verified": true,
            "verification": "write succeeded"
        }
    })));
    let auto_req = rt.send(&c, msg(&room_conv, "Write auto")).await.unwrap();
    wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == auto_req.task_id && t.state == BotState::Completed)
    })
    .await;
    assert_eq!(ports.tool_invocations.lock().unwrap().len(), 1);
    assert_eq!(
        ports.tool_invocations.lock().unwrap()[0]["workspace"],
        json!("/shared/proj")
    );

    // 4) Clear room.workspace & room.approval_mode -> reverts Chief to autonomous workspace selection!
    room.workspace = None;
    room.approval_mode = None;
    let _room = rt.save_room(&c, room, false).await.unwrap();
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Reverted",
            "verified": true,
            "verification": "checked"
        }
    })));
    let rev_req = rt
        .send(&c, msg(&room_conv, "Check reverted"))
        .await
        .unwrap();
    wait_until(&rt, &c.owner, |s| {
        s.tasks
            .iter()
            .any(|t| t.task_id == rev_req.task_id && t.state == BotState::Completed)
    })
    .await;
    let reverted_tool = ports.seen_tools.lock().unwrap().last().unwrap().clone();
    assert!(
        reverted_tool["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap()
            .contains(&json!("select_workspace")),
        "clearing room workspace should revert autonomous Bot to select_workspace"
    );

    runner.abort();
}

#[tokio::test]
async fn post_to_group_rejects_malformed_payloads_non_members_and_self_targets() {
    let ports = Arc::new(GroupPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    let chief = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Chief".into(),
                is_main: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let alpha = new_bot(&rt, &c, "Alpha").await;
    let beta = new_bot(&rt, &c, "Beta").await;
    let outsider = new_bot(&rt, &c, "Outsider").await;
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "StrictRoom".into(),
                host_id: alpha.id.clone(),
                members: vec![alpha.id.clone(), beta.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let room_conv = format!("room:{}", room.id);

    let cases: Vec<(&str, String, Value)> = vec![
        (
            "post_to_group string",
            chief.id.clone(),
            json!({"action": "post_to_group", "group_id": room.id, "intent": "notice", "text": "x", "post_to_group": "bad"}),
        ),
        (
            "post_to_group array",
            chief.id.clone(),
            json!({"action": "post_to_group", "group_id": room.id, "intent": "notice", "text": "x", "post_to_group": [1]}),
        ),
        (
            "post_to_group number",
            chief.id.clone(),
            json!({"action": "post_to_group", "group_id": room.id, "intent": "notice", "text": "x", "post_to_group": 7}),
        ),
        (
            "report_back string",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "report_back": "true"}}),
        ),
        (
            "report_back number",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "report_back": 1}}),
        ),
        (
            "targets non-array string",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": format!("bot:{}", outsider.id)}}),
        ),
        (
            "targets non-array number",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": 123}}),
        ),
        (
            "targets empty array",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": []}}),
        ),
        (
            "targets non-string element",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": [123]}}),
        ),
        (
            "targets null element",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": [null]}}),
        ),
        (
            "targets empty string element",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": [""]}}),
        ),
        (
            "targets bare bot prefix",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": ["bot:"]}}),
        ),
        (
            "targets on notice",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "notice", "targets": [alpha.id]}}),
        ),
        (
            "non-member target",
            chief.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "targets": [outsider.id]}}),
        ),
        (
            "self-target with report_back false",
            alpha.id.clone(),
            json!({"action": "post_to_group", "text": "x", "post_to_group": {"group_id": room.id, "intent": "request", "report_back": false, "targets": [alpha.id]}}),
        ),
    ];

    let runner = serve(&rt);
    for (label, sender_id, args) in cases {
        ports.push_llm(Ok(json!({"arguments": args})));
        let receipt = rt
            .send(&c, msg(&format!("bot:{sender_id}"), label))
            .await
            .unwrap();
        let snap = wait_until(&rt, &c.owner, |s| {
            s.tasks
                .iter()
                .any(|t| t.task_id == receipt.task_id && t.state == BotState::Failed)
        })
        .await;
        assert!(
            !snap.messages.iter().any(|e| e.conversation_id == room_conv),
            "case '{label}' must emit zero room events"
        );
        assert!(
            !snap.tasks.iter().any(|t| t.conversation_id == room_conv),
            "case '{label}' must create zero room tasks"
        );
    }

    runner.abort();
}
