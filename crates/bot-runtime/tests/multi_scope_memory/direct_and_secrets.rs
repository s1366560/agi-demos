use super::*;

#[tokio::test]
async fn direct_memory_remember_writes_synthesized_facts_and_rejects_secrets() {
    // 1) Direct unit checks on deterministic secret_filter::looks_like_secret
    let secret_samples = [
        "OpenAI key sk-live-1234567890abcdef",
        "GitHub token ghp_1234567890abcdef1234",
        "OAuth token gho_abcdef12345678901234",
        "Google key AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGqe",
        "Slack bot xoxb-1234567890-abcdef123456",
        "Slack user xoxp-1234567890-abcdef123456",
        "Slack app xoxa-1234567890-abcdef123456",
        "Slack refresh xoxr-1234567890-abcdef123456",
        "Slack legacy xoxs-1234567890-abcdef123456",
        "AWS key AKIAIOSFODNN7EXAMPLE",
        "-----BEGIN PRIVATE KEY-----",
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA",
        "-----BEGIN EC PRIVATE KEY-----",
        "Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.abc.def",
        "Bearer eyJhbGci...",
        "db password=hunter2",
        "client_secret=super_secret_value",
        "auth_token=tok_9876543210",
        "api_key=my_secret_key_42",
    ];
    for sample in secret_samples {
        assert!(
            secret_filter::looks_like_secret(sample),
            "expected secret_filter to reject: {sample}"
        );
    }
    for sample in [
        "User prefers concise Rust code with TDD tests",
        "Always run task-12345678 and disk-check before deploy",
        "Use ask-before-action mode for workspace edits",
        "Service uses Bearer authentication headers for API routes",
        "Never store passwords or API keys in plain text",
        "Team deploy window is Tuesday 10:00 SGT",
    ] {
        assert!(
            !secret_filter::looks_like_secret(sample),
            "expected secret_filter to allow benign fact: {sample}"
        );
    }

    // 2) End-to-end model-synthesized direct writes across Bot, Group, and Team scopes
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("multi_scope.sqlite");
    let ports = Arc::new(MemoryTestPorts::default());
    let rt = Runtime::new(sqlite::open(&db).unwrap(), ports.clone());
    let c = caller();

    let chief = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Chief".into(),
                is_main: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let room = rt
        .room(
            &c.owner,
            BotRoom {
                name: "Release".into(),
                host_id: chief.id.clone(),
                members: vec![chief.id.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let server = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // (a) Bot scope synthesized fact (NOT a verbatim substring of user objective)
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "text": "Prefers concise bullet summaries with exact command output",
        "topic": "style"
    })));
    ports.push_llm(answer_ok("Noted your summary preference."));
    let r1 = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Keep answers tight"))
        .await
        .unwrap();
    let t1 = wait_task_terminal(&rt, &c.owner, &r1.task_id).await;
    assert_eq!(
        t1.state,
        BotState::Completed,
        "bot remember failed: {}",
        t1.result
    );

    let bot_mems = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Bot, &chief.id)
        .await
        .unwrap();
    assert_eq!(bot_mems.len(), 1);
    assert_eq!(bot_mems[0].state, BotMemoryStatus::Saved);
    assert_eq!(bot_mems[0].scope, Some(BotMemoryScope::Bot));
    assert_eq!(bot_mems[0].scope_id.as_deref(), Some(chief.id.as_str()));
    assert_eq!(bot_mems[0].topic.as_deref(), Some("style"));
    assert_eq!(
        bot_mems[0].author.as_deref(),
        Some(format!("bot:{}", chief.id).as_str())
    );
    assert_eq!(
        bot_mems[0].text,
        "Prefers concise bullet summaries with exact command output"
    );
    // Backward-compatible Runtime::memories returns the same Bot entries
    assert_eq!(rt.memories(&c.owner, &chief.id).await.unwrap(), bot_mems);

    // Lightweight activity signal emitted for DynamicIsland "Memory updated" notice
    let snap_after_r1 = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(
        snap_after_r1.messages.iter().any(|ev| {
            ev.task_id == r1.task_id
                && ev.kind == BotKind::Progress
                && ev.payload.progress_code.as_deref() == Some("memory_updated")
                && ev.visible == Some(false)
                && ev.audience == Some(BotAudience::Activity)
        }),
        "expected non-visible memory_updated activity progress event"
    );

    // (b) Team scope synthesized fact by Main Bot
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "team",
        "text": "Production deploys require green CI and reviewer sign-off",
        "topic": "release"
    })));
    ports.push_llm(answer_ok("Saved team release policy."));
    let r2 = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "Record release rule"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r2.task_id).await.state,
        BotState::Completed
    );

    let team_mems = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    assert_eq!(team_mems.len(), 1);
    assert_eq!(team_mems[0].state, BotMemoryStatus::Saved);
    assert_eq!(team_mems[0].scope, Some(BotMemoryScope::Team));
    assert_eq!(team_mems[0].scope_id.as_deref(), Some("team"));

    // (c) Group scope synthesized fact (defaults to Group inside a room)
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "text": "Freeze merges every Friday after 16:00 SGT",
        "topic": "schedule"
    })));
    ports.push_llm(answer_ok("Saved group freeze rule."));
    let r3 = rt
        .send(
            &c,
            msg(&format!("room:{}", room.id), "Remember freeze time"),
        )
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r3.task_id).await.state,
        BotState::Completed
    );

    let group_mems = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Group, &room.id)
        .await
        .unwrap();
    assert_eq!(group_mems.len(), 1);
    assert_eq!(group_mems[0].state, BotMemoryStatus::Saved);
    assert_eq!(group_mems[0].scope, Some(BotMemoryScope::Group));
    assert_eq!(group_mems[0].scope_id.as_deref(), Some(room.id.as_str()));

    // (d) Context injection: room sees Group + Team (not personal Bot); DM sees Bot + Team (not Group)
    ports.push_llm(answer_ok("Checked context."));
    let r4 = rt
        .send(&c, msg(&format!("room:{}", room.id), "check-room-ctx"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r4.task_id).await.state,
        BotState::Completed
    );
    ports.push_llm(answer_ok("Checked DM context."));
    let r5 = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "check-dm-ctx"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r5.task_id).await.state,
        BotState::Completed
    );

    {
        let prompts = ports.seen_prompts.lock().unwrap();
        let room_prompt = prompts
            .iter()
            .find(|p| p["request"] == "check-room-ctx")
            .expect("room prompt");
        assert!(room_prompt["group_memory"]
            .to_string()
            .contains("Freeze merges every Friday"));
        assert!(room_prompt["team_memory"]
            .to_string()
            .contains("Production deploys require green CI"));
        assert!(!room_prompt
            .to_string()
            .contains("Prefers concise bullet summaries"));

        let dm_prompt = prompts
            .iter()
            .find(|p| p["request"] == "check-dm-ctx")
            .expect("dm prompt");
        assert!(dm_prompt["identity"]["memory"]
            .to_string()
            .contains("Prefers concise bullet summaries"));
        assert!(dm_prompt["team_memory"]
            .to_string()
            .contains("Production deploys require green CI"));
        assert!(!dm_prompt.to_string().contains("Freeze merges every Friday"));
    }

    // (e) Review Focus #3: secrets rejected with exact error & ZERO writes/journal
    let before_bot_count = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Bot, &chief.id)
        .await
        .unwrap()
        .len();
    let before_journal_count = rt
        .memory_journal(&c.owner, BotMemoryScope::Bot, &chief.id, 0)
        .await
        .unwrap()
        .len();

    for secret in [
        "sk-live-1234567890abcdef",
        "-----BEGIN PRIVATE KEY-----",
        "Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig",
        "ghp_1234567890abcdef1234",
        "AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGqe",
        "xoxb-1234567890-abcdef123456",
        "AKIAIOSFODNN7EXAMPLE",
        "password=hunter2",
    ] {
        ports.push_llm(mem_action(json!({
            "op": "remember",
            "scope": "bot",
            "text": secret
        })));
        let r = rt
            .send(
                &c,
                msg(&format!("bot:{}", chief.id), &format!("save {secret}")),
            )
            .await
            .unwrap();
        let t = wait_task_terminal(&rt, &c.owner, &r.task_id).await;
        assert_eq!(t.state, BotState::Failed, "secret should fail: {secret}");
        assert_eq!(
            t.result,
            "Memory rejected: looks like a secret or credential"
        );
    }

    assert_eq!(
        rt.memories_for_scope(&c.owner, BotMemoryScope::Bot, &chief.id)
            .await
            .unwrap()
            .len(),
        before_bot_count
    );
    assert_eq!(
        rt.memory_journal(&c.owner, BotMemoryScope::Bot, &chief.id, 0)
            .await
            .unwrap()
            .len(),
        before_journal_count
    );

    // (f) Oversized (> 300 chars) and malformed memory_action payloads fail closed
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "bot",
        "text": "a".repeat(301)
    })));
    let r_long = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "save too long"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_long.task_id)
            .await
            .state,
        BotState::Failed
    );

    for bad in [
        json!({"op": "purge", "text": "x"}),
        json!({"op": "remember", "scope": "global", "text": "x"}),
        json!({"op": "remember", "text": 12345}),
    ] {
        ports.push_llm(mem_action(bad));
        let r_bad = rt
            .send(&c, msg(&format!("bot:{}", chief.id), "malformed"))
            .await
            .unwrap();
        assert_eq!(
            wait_task_terminal(&rt, &c.owner, &r_bad.task_id)
                .await
                .state,
            BotState::Failed
        );
    }

    // (g) Model forget removes entry and records Delete journal row undoable cleanly
    let bot_mem_id = bot_mems[0].id.clone();
    ports.push_llm(mem_action(json!({
        "op": "forget",
        "scope": "bot",
        "memory_id": bot_mem_id
    })));
    ports.push_llm(answer_ok("Forgot summary preference."));
    let r_forget = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "forget summary rule"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_forget.task_id)
            .await
            .state,
        BotState::Completed
    );
    assert!(rt
        .memories_for_scope(&c.owner, BotMemoryScope::Bot, &chief.id)
        .await
        .unwrap()
        .is_empty());
    let bot_journal = rt
        .memory_journal(&c.owner, BotMemoryScope::Bot, &chief.id, 0)
        .await
        .unwrap();
    assert_eq!(bot_journal.len(), 2);
    assert_eq!(bot_journal[0].op, BotMemoryJournalOp::Delete);
    assert_eq!(bot_journal[0].memory_id, bot_mem_id);

    server.abort();
}

#[tokio::test]
async fn memory_undo_restores_topic_on_edit_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("topic_undo.sqlite");
    let ports = Arc::new(MemoryTestPorts::default());
    let rt = Runtime::new(sqlite::open(&db).unwrap(), ports);
    let c = caller();

    let bot_a = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Chief".into(),
                is_main: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 1) Add tagged memory -> topic-only edit -> undo restores original topic.
    let added = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Deploy via blue-green rollout".into()),
                topic: Some("release".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let edited_topic = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                id: added.id.clone(),
                version: added.version,
                action: BotMemoryAction::Edit,
                text: Some("Deploy via blue-green rollout".into()),
                topic: Some("ops".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
            },
        )
        .await
        .unwrap();
    let edit_entry = rt
        .memory_journal(&c.owner, BotMemoryScope::Team, "team", 0)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.op == BotMemoryJournalOp::Edit && e.memory_id == edited_topic.id)
        .expect("topic edit journal entry");
    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: edit_entry.id,
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
        },
    )
    .await
    .unwrap();
    let after_edit_undo = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    let restored_edit = after_edit_undo
        .iter()
        .find(|m| m.id == added.id)
        .expect("memory present after edit undo");
    assert_eq!(restored_edit.topic.as_deref(), Some("release"));

    // 2) Clear topic -> undo restores "release"; delete tagged memory -> undo restores text + topic.
    let cleared = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                id: restored_edit.id.clone(),
                version: restored_edit.version,
                action: BotMemoryAction::Edit,
                text: Some(restored_edit.text.clone()),
                topic: Some(String::new()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
            },
        )
        .await
        .unwrap();
    let clear_entry = rt
        .memory_journal(&c.owner, BotMemoryScope::Team, "team", 0)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.op == BotMemoryJournalOp::Edit && !e.undone && e.memory_id == cleared.id)
        .expect("topic clear journal entry");
    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: clear_entry.id,
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
        },
    )
    .await
    .unwrap();
    let after_clear_undo = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    let restored_clear = after_clear_undo
        .iter()
        .find(|m| m.id == added.id)
        .expect("memory present after clear undo");
    assert_eq!(restored_clear.topic.as_deref(), Some("release"));

    rt.control_memory(
        &c,
        BotMemoryControl {
            bot_id: bot_a.id.clone(),
            id: restored_clear.id.clone(),
            version: restored_clear.version,
            action: BotMemoryAction::Delete,
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let delete_entry = rt
        .memory_journal(&c.owner, BotMemoryScope::Team, "team", 0)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.op == BotMemoryJournalOp::Delete && e.memory_id == added.id)
        .expect("delete journal entry");
    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: delete_entry.id,
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
        },
    )
    .await
    .unwrap();
    let after_delete_undo = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    let restored_del = after_delete_undo
        .iter()
        .find(|m| m.id == added.id)
        .expect("deleted memory restored");
    assert_eq!(restored_del.text, "Deploy via blue-green rollout");
    assert_eq!(restored_del.topic.as_deref(), Some("release"));
    assert!(
        restored_del.version > restored_clear.version,
        "delete undo must restore a strictly greater monotonic version (got {} <= {})",
        restored_del.version,
        restored_clear.version
    );

    // 3) Stale clients holding v1 or pre-delete version must be rejected with version conflict.
    for stale_ver in [added.version, restored_clear.version] {
        let stale_err = rt
            .control_memory(
                &c,
                BotMemoryControl {
                    bot_id: bot_a.id.clone(),
                    id: added.id.clone(),
                    version: stale_ver,
                    action: BotMemoryAction::Edit,
                    text: Some("Stale client overwrite".into()),
                    topic: None,
                    scope: Some(BotMemoryScope::Team),
                    scope_id: Some("team".into()),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(stale_err, "memory version conflict");
    }
}

#[tokio::test]
async fn mid_turn_recalled_personal_memory_revokes_turn_on_delete() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("recall_revoke.sqlite");
    let ports = Arc::new(MemoryTestPorts::default());
    let rt = Runtime::new(sqlite::open(&db).unwrap(), ports.clone());
    let c = caller();

    let helper = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Helper".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let dm_conv = format!("bot:{}", helper.id);
    let server = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // 1) Start a DM turn BEFORE the personal memory exists, pausing on step 1.
    ports.hold_request("recall-late-memory");
    let dm_task = rt
        .send(&c, msg(&dm_conv, "recall-late-memory"))
        .await
        .unwrap();
    ports.wait_hold_entered().await;

    // 2) User adds a personal memory while the DM turn is already running.
    let late_mem = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: helper.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Secret launch date is Friday".into()),
                topic: Some("launch".into()),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(helper.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 3) Step 1 recalls the late-added personal memory, then Step 2 (Review) is held in flight.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "memory_action",
            "text": "",
            "memory_action": {
                "op": "recall",
                "scope": "bot",
                "scope_id": helper.id,
                "topic": "launch"
            }
        }
    })));
    ports.hold_request("recall-late-memory");
    ports.hold_release.notify_waiters();
    ports.wait_hold_entered().await;

    // 4) User deletes the recalled memory before Step 2 publishes -> DM turn must be cancelled.
    rt.control_memory(
        &c,
        BotMemoryControl {
            bot_id: helper.id.clone(),
            id: late_mem.id,
            version: late_mem.version,
            action: BotMemoryAction::Delete,
            scope: Some(BotMemoryScope::Bot),
            scope_id: Some(helper.id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ports.push_llm(answer_ok(
        "Should be cancelled after deleting recalled memory",
    ));
    ports.hold_release.notify_waiters();

    let finished = wait_task_terminal(&rt, &c.owner, &dm_task.task_id).await;
    assert_eq!(
        finished.state,
        BotState::Cancelled,
        "DM turn that recalled a late-added personal memory must be revoked when that memory is deleted"
    );

    server.abort();
}
