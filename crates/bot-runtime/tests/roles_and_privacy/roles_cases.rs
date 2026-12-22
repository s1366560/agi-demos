use super::*;

#[tokio::test]
async fn bootstrap_creates_chief_once_and_prevents_archiving_main_bot_without_demotion() {
    let ports = Arc::new(ScriptedPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports,
    );
    let c = caller();

    let chief = rt.bootstrap_chief(&c).await.unwrap();
    assert_eq!(chief.name, "Chief");
    assert_eq!(chief.role, "Chief of Staff");
    assert_eq!(chief.is_main, Some(true));
    assert_eq!(chief.color.as_deref(), Some("blue"));
    assert_eq!(chief.introduce, Some(true));
    assert_eq!(chief.autonomous, Some(true));

    // Idempotent second bootstrap returns the same Chief without creating duplicates.
    let again = rt.bootstrap_chief(&c).await.unwrap();
    assert_eq!(again.id, chief.id);
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(snap.bots.len(), 1);
    assert!(snap
        .tasks
        .iter()
        .any(|t| t.task_id == format!("intro-{}", chief.id)));

    // Archiving a Main Bot without demotion must be rejected (whether is_main is true or omitted).
    let mut archive_main = chief.clone();
    archive_main.archived = true;
    assert!(rt.define(&c.owner, archive_main).await.is_err());

    let mut archive_omitted = chief.clone();
    archive_omitted.is_main = None;
    archive_omitted.archived = true;
    assert!(rt.define(&c.owner, archive_omitted).await.is_err());

    // Demote first, then archive succeeds.
    let mut demote = chief.clone();
    demote.is_main = Some(false);
    let demoted = rt.define(&c.owner, demote).await.unwrap();
    assert_eq!(demoted.is_main, Some(false));

    let mut archive_now = demoted;
    archive_now.archived = true;
    let archived = rt.define(&c.owner, archive_now).await.unwrap();
    assert!(archived.archived);

    // Reserved Bot names are rejected.
    for reserved in ["all", "ALL", "everyone", "Everyone", "所有人", "全体"] {
        let err = rt
            .define(
                &c.owner,
                BotDefinition {
                    name: reserved.into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert!(
            err.to_ascii_lowercase().contains("reserved"),
            "expected reserved error for {reserved}, got: {err}"
        );
    }

    // Bootstrap refuses when account already has non-main Bots and no active Main Bot.
    let rt2 = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(ScriptedPorts::default()),
    );
    rt2.define(
        &c.owner,
        BotDefinition {
            name: "Existing".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(rt2.bootstrap_chief(&c).await.is_err());
}

#[tokio::test]
async fn main_bot_creates_public_bot_and_group_while_rejecting_sandbox_escalation() {
    let ports = Arc::new(ScriptedPorts::default());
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
                role: "Chief of Staff".into(),
                is_main: Some(true),
                autonomous: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Main Bot team_action create_bot succeeds with safe defaults.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "Creating Coder",
            "team_action": {
                "op": "create_bot",
                "name": "Coder",
                "role": "Rust engineer",
                "color": "green"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Created Coder.",
            "verified": true,
            "verification": "team_action create_bot succeeded"
        }
    })));

    let runner = serve(&rt);
    let receipt = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Create a Coder bot"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &receipt.task_id, BotState::Completed).await;

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let coder = snap
        .bots
        .iter()
        .find(|b| b.name == "Coder")
        .unwrap()
        .clone();
    assert_eq!(coder.autonomous, Some(false));
    assert!(coder.workspace.is_empty());
    assert_eq!(coder.approval_mode, Some(BotApprovalMode::AskBeforeAction));
    assert_ne!(coder.is_main, Some(true));
    assert_ne!(coder.private, Some(true));
    assert_eq!(coder.color.as_deref(), Some("green"));

    // Regular Bot attempting create_bot returns an actionable error naming Main Bot.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "",
            "team_action": {
                "op": "create_bot",
                "name": "Rogue"
            }
        }
    })));
    let regular_attempt = rt
        .send(&c, msg(&format!("bot:{}", coder.id), "Create Rogue"))
        .await
        .unwrap();
    let failed = wait_task(&rt, &c.owner, &regular_attempt.task_id, BotState::Failed).await;
    assert!(
        failed.result.contains("Main Bot"),
        "expected error naming Main Bot, got: {}",
        failed.result
    );

    // Model update_bot attempting sandbox/privilege escalation is rejected.
    for escalation in [
        json!({"op":"update_bot","bot_id":coder.id,"workspace":"/etc"}),
        json!({"op":"update_bot","bot_id":coder.id,"approval_mode":"auto"}),
        json!({"op":"update_bot","bot_id":coder.id,"is_main":true}),
        json!({"op":"update_bot","bot_id":coder.id,"private":true}),
        json!({"op":"update_bot","bot_id":coder.id,"autonomous":true}),
    ] {
        ports.push_llm(Ok(json!({
            "arguments": {
                "action": "team_action",
                "text": "",
                "team_action": escalation
            }
        })));
        let attempt = rt
            .send(&c, msg(&format!("bot:{}", chief.id), "Escalate"))
            .await
            .unwrap();
        let failed = wait_task(&rt, &c.owner, &attempt.task_id, BotState::Failed).await;
        assert_eq!(failed.state, BotState::Failed);
    }

    // Main Bot creates a group (defaults self as host_id, no unified workspace).
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "",
            "team_action": {
                "op": "create_group",
                "name": "Core Team",
                "members": [chief.id, coder.id]
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Group ready.",
            "verified": true,
            "verification": "created group"
        }
    })));
    let grp_req = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Create Core Team"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &grp_req.task_id, BotState::Completed).await;

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let mut room = snap
        .rooms
        .iter()
        .find(|r| r.name == "Core Team")
        .unwrap()
        .clone();
    assert_eq!(room.host_id, chief.id);
    assert!(room.workspace.is_none());
    assert!(room.approval_mode.is_none());

    // Create a third public bot and a private bot; verify list_bots inbound blindness.
    let reviewer = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Reviewer".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let secret = rt
        .save_definition(
            &c,
            BotDefinition {
                name: "Vault".into(),
                role: "Confidential".into(),
                instructions: "TOP_SECRET_INSTRUCTIONS".into(),
                private: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "",
            "team_action": {"op": "list_bots"}
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Listed",
            "verified": true,
            "verification": "listed"
        }
    })));
    let list_req = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "List team"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &list_req.task_id, BotState::Completed).await;
    {
        let prompts = ports.seen_prompts.lock().unwrap();
        let updates = prompts.last().unwrap()["updates"].as_array().unwrap();
        let list_text = updates
            .iter()
            .filter_map(|u| u["text"].as_str())
            .find(|t| t.contains("team_action(list_bots) succeeded: "))
            .expect("list_bots tool output in updates");
        let payload: Value = serde_json::from_str(
            list_text
                .split_once("team_action(list_bots) succeeded: ")
                .unwrap()
                .1,
        )
        .unwrap();
        let secret_entry = payload["bots"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == secret.id)
            .expect("private bot minimal entry in list_bots");
        assert_eq!(
            *secret_entry,
            json!({
                "id": secret.id,
                "name": "Vault",
                "role": "Confidential",
                "private": true
            })
        );
        assert!(!list_text.contains("TOP_SECRET_INSTRUCTIONS"));
    }

    // Main Bot cannot update_bot or stop_bot a Private Bot.
    for blocked_op in [
        json!({"op":"update_bot","bot_id":secret.id,"name":"Tampered"}),
        json!({"op":"stop_bot","bot_id":secret.id}),
    ] {
        ports.push_llm(Ok(json!({
            "arguments": {"action": "team_action", "text": "", "team_action": blocked_op}
        })));
        let attempt = rt
            .send(&c, msg(&format!("bot:{}", chief.id), "Touch private"))
            .await
            .unwrap();
        let failed = wait_task(&rt, &c.owner, &attempt.task_id, BotState::Failed).await;
        assert!(failed.result.contains("Private Bot"));
    }

    // Group Admin (Coder as host_id) can update own group notice/mode but cannot archive or leave without transfer.
    room.host_id = coder.id.clone();
    room.workspace = Some("/repo/team".into());
    room.approval_mode = Some(BotApprovalMode::AskBeforeAction);
    let room = rt.room(&c.owner, room).await.unwrap();

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "",
            "team_action": {
                "op": "update_group",
                "room_id": room.id,
                "notice": "Follow release checklist",
                "mode": "everyone"
            }
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Updated notice", "verified": true, "verification": "done"}
    })));
    let admin_edit = rt
        .send(&c, msg(&format!("bot:{}", coder.id), "Set group notice"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &admin_edit.task_id, BotState::Completed).await;
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let updated_room = snap.rooms.iter().find(|r| r.id == room.id).unwrap();
    assert_eq!(
        updated_room.notice.as_deref(),
        Some("Follow release checklist")
    );
    assert_eq!(updated_room.mode, Some(BotRoomMode::Everyone));

    // Group Admin cannot archive group.
    ports.push_llm(Ok(json!({
        "arguments": {"action": "team_action", "text": "", "team_action": {"op": "delete_group", "room_id": room.id}}
    })));
    let admin_del = rt
        .send(&c, msg(&format!("bot:{}", coder.id), "Archive group"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &admin_del.task_id, BotState::Failed).await;

    // Model update_group attempting to add a new member to a room with unified workspace/approval_mode is blocked.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "team_action",
            "text": "",
            "team_action": {
                "op": "update_group",
                "room_id": room.id,
                "members": [chief.id, coder.id, reviewer.id]
            }
        }
    })));
    let blocked_add = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Add reviewer to Core Team"),
        )
        .await
        .unwrap();
    let failed_add = wait_task(&rt, &c.owner, &blocked_add.task_id, BotState::Failed).await;
    assert!(
        failed_add.result.contains("unified workspace permissions"),
        "expected unified workspace block, got: {}",
        failed_add.result
    );

    // Fluent public collaboration: public Bot with instructions/history can delegate with synthesized objective (no excerpts required).
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "delegate",
            "text": "",
            "assignments": [{
                "target": format!("bot:{}", reviewer.id),
                "objective": "Synthesized peer request not verbatim from user"
            }]
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Reviewed cleanly",
            "verified": true,
            "verification": "checked"
        }
    })));
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "All done",
            "verified": true,
            "verification": "peer reviewed"
        }
    })));
    let fluent = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "Please coordinate review"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &fluent.task_id, BotState::Completed).await;

    runner.abort();
}
