use super::*;

#[tokio::test]
async fn group_memory_blocks_removed_members_and_group_team_edits_do_not_cancel_running_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("isolation.sqlite");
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
    let admin = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Admin".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let worker = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Worker".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let private_bot = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Vault".into(),
                private: Some(true),
                autonomous: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let mut room = rt
        .room(
            &c.owner,
            BotRoom {
                name: "Alpha".into(),
                host_id: admin.id.clone(),
                members: vec![admin.id.clone(), worker.id.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let priv_ack = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: private_bot.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Confidential salary band note".into()),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(private_bot.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(priv_ack.status, BotMemoryStatus::Saved);

    let group_ack = rt
        .control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some("Alpha sprint target is milestone 3".into()),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let team_ack = rt
        .control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some("Use pnpm for all JS packages".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let server = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // 1) Private Bot memory is completely inaccessible to Main Bot (recall, remember, forget)
    for op_payload in [
        json!({"op": "recall", "scope": "bot", "scope_id": private_bot.id}),
        json!({"op": "remember", "scope": "bot", "scope_id": private_bot.id, "text": "tamper"}),
        json!({"op": "forget", "scope": "bot", "scope_id": private_bot.id, "memory_id": priv_ack.id}),
    ] {
        ports.push_llm(mem_action(op_payload));
        let r = rt
            .send(&c, msg(&format!("bot:{}", chief.id), "probe private"))
            .await
            .unwrap();
        let t = wait_task_terminal(&rt, &c.owner, &r.task_id).await;
        assert_eq!(t.state, BotState::Failed);
        assert!(!t.result.contains("Confidential salary"));
    }

    // 2) Regular Bot CANNOT write Team memory or another Bot's memory, CAN read Team memory
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "team",
        "text": "Unauthorized team edit"
    })));
    let r_team_deny = rt
        .send(&c, msg(&format!("bot:{}", worker.id), "write team"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_team_deny.task_id)
            .await
            .state,
        BotState::Failed
    );

    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "bot",
        "scope_id": admin.id,
        "text": "Unauthorized peer write"
    })));
    let r_peer_deny = rt
        .send(&c, msg(&format!("bot:{}", worker.id), "write peer"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_peer_deny.task_id)
            .await
            .state,
        BotState::Failed
    );

    ports.push_llm(mem_action(json!({
        "op": "recall",
        "scope": "team",
        "query": "pnpm"
    })));
    ports.push_llm(answer_ok("Team uses pnpm."));
    let r_team_read = rt
        .send(&c, msg(&format!("bot:{}", worker.id), "read team"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_team_read.task_id)
            .await
            .state,
        BotState::Completed
    );

    // Group Admin CAN write Team memory; Main Bot CAN write another public Bot's memory
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "team",
        "text": "Admin added team guideline"
    })));
    ports.push_llm(answer_ok("Updated team memory."));
    let r_admin_team = rt
        .send(&c, msg(&format!("room:{}", room.id), "admin team note"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_admin_team.task_id)
            .await
            .state,
        BotState::Completed
    );

    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "bot",
        "scope_id": worker.id,
        "text": "Main Bot configured worker style"
    })));
    ports.push_llm(answer_ok("Updated worker memory."));
    let r_main_worker = rt
        .send(&c, msg(&format!("bot:{}", chief.id), "set worker memory"))
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_main_worker.task_id)
            .await
            .state,
        BotState::Completed
    );
    assert!(rt
        .memories_for_scope(&c.owner, BotMemoryScope::Bot, &worker.id)
        .await
        .unwrap()
        .iter()
        .any(|m| m.text == "Main Bot configured worker style"));

    // 3) Review Focus #2: Member recalls Group memory while joined, IMMEDIATELY blocked after removal
    ports.push_llm(mem_action(json!({
        "op": "recall",
        "scope": "group",
        "scope_id": room.id
    })));
    ports.push_llm(answer_ok("Recalled alpha milestone."));
    let r_member_ok = rt
        .send(
            &c,
            msg(&format!("bot:{}", worker.id), "recall while member"),
        )
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_member_ok.task_id)
            .await
            .state,
        BotState::Completed
    );

    room.members = vec![admin.id.clone()];
    room = rt.room(&c.owner, room).await.unwrap();

    for op_payload in [
        json!({"op": "recall", "scope": "group", "scope_id": room.id}),
        json!({"op": "remember", "scope": "group", "scope_id": room.id, "text": "Post-removal write"}),
        json!({"op": "forget", "scope": "group", "scope_id": room.id, "memory_id": group_ack.id}),
    ] {
        ports.push_llm(mem_action(op_payload));
        let r = rt
            .send(
                &c,
                msg(&format!("bot:{}", worker.id), "removed member probe"),
            )
            .await
            .unwrap();
        let t = wait_task_terminal(&rt, &c.owner, &r.task_id).await;
        assert_eq!(t.state, BotState::Failed, "removed member must fail closed");
    }

    // Main Bot who is NOT a member of Alpha is also blocked from Alpha's Group memory
    ports.push_llm(mem_action(json!({
        "op": "recall",
        "scope": "group",
        "scope_id": room.id
    })));
    let r_nonmember_main = rt
        .send(
            &c,
            msg(&format!("bot:{}", chief.id), "non-member main recall"),
        )
        .await
        .unwrap();
    assert_eq!(
        wait_task_terminal(&rt, &c.owner, &r_nonmember_main.task_id)
            .await
            .state,
        BotState::Failed
    );

    // 4) Editing/deleting/undoing Group or Team memory MUST NOT cancel active running tasks
    ports.hold_request("long-room-task");
    ports.push_llm(answer_ok("Room task finished cleanly."));
    let running_room = rt
        .send(&c, msg(&format!("room:{}", room.id), "long-room-task"))
        .await
        .unwrap();
    ports.wait_hold_entered().await;

    let group_edited = rt
        .control_memory(
            &c,
            BotMemoryControl {
                id: group_ack.id.clone(),
                version: group_ack.version,
                action: BotMemoryAction::Edit,
                text: Some("Alpha sprint target is milestone 3b".into()),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _team_edited = rt
        .control_memory(
            &c,
            BotMemoryControl {
                id: team_ack.id.clone(),
                version: team_ack.version,
                action: BotMemoryAction::Edit,
                text: Some("Use pnpm 9 for all JS packages".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let group_journal = rt
        .memory_journal(&c.owner, BotMemoryScope::Group, &room.id, 0)
        .await
        .unwrap();
    let edit_entry = group_journal
        .iter()
        .find(|e| e.op == BotMemoryJournalOp::Edit && e.memory_id == group_edited.id)
        .expect("group edit journal entry");
    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: edit_entry.id.clone(),
            scope: Some(BotMemoryScope::Group),
            scope_id: Some(room.id.clone()),
        },
    )
    .await
    .unwrap();

    ports.hold_release.notify_waiters();
    let finished_room = wait_task_terminal(&rt, &c.owner, &running_room.task_id).await;
    assert_eq!(
        finished_room.state,
        BotState::Completed,
        "Group/Team memory edits & undos must never cancel running tasks"
    );

    // 5) Personal Bot user delete via POST /memories/control retains revoke_memory() cancellation
    let personal_ack = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: admin.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Personal bot note to revoke".into()),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(admin.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    ports.hold_request("long-dm-task");
    ports.push_llm(answer_ok("Should be cancelled"));
    let running_dm = rt
        .send(&c, msg(&format!("bot:{}", admin.id), "long-dm-task"))
        .await
        .unwrap();
    ports.wait_hold_entered().await;

    rt.control_memory(
        &c,
        BotMemoryControl {
            bot_id: admin.id.clone(),
            id: personal_ack.id,
            version: personal_ack.version,
            action: BotMemoryAction::Delete,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    ports.hold_release.notify_waiters();

    let finished_dm = wait_task_terminal(&rt, &c.owner, &running_dm.task_id).await;
    assert_eq!(
        finished_dm.state,
        BotState::Cancelled,
        "Personal Bot user delete must retain revoke_memory() cancellation semantics"
    );

    server.abort();
}

#[tokio::test]
async fn personal_memory_undo_add_and_edit_revoke_inflight_dm_turns() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("undo_revoke.sqlite");
    let ports = Arc::new(MemoryTestPorts::default());
    let rt = Runtime::new(sqlite::open(&db).unwrap(), ports.clone());
    let c = caller();

    let bot_def = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Helper".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let dm_conv = format!("bot:{}", bot_def.id);
    let server = tokio::spawn({
        let rt = rt.clone();
        async move { rt.serve().await }
    });

    // Part A: Undoing a personal Bot Add revokes an in-flight DM turn that consumed that memory.
    let added = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_def.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Always output JSON only".into()),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(bot_def.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let add_entry = rt
        .memory_journal(&c.owner, BotMemoryScope::Bot, &bot_def.id, 0)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.op == BotMemoryJournalOp::Add && e.memory_id == added.id)
        .expect("personal add journal entry");

    ports.hold_request("dm-consumes-added-memory");
    ports.push_llm(answer_ok("Should be cancelled by undo Add"));
    let running_add = rt
        .send(&c, msg(&dm_conv, "dm-consumes-added-memory"))
        .await
        .unwrap();
    ports.wait_hold_entered().await;

    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: add_entry.id,
            scope: Some(BotMemoryScope::Bot),
            scope_id: Some(bot_def.id.clone()),
        },
    )
    .await
    .unwrap();
    ports.hold_release.notify_waiters();

    let finished_add = wait_task_terminal(&rt, &c.owner, &running_add.task_id).await;
    assert_eq!(
        finished_add.state,
        BotState::Cancelled,
        "Undoing personal Bot Add must cancel in-flight DM turns that consumed the added memory"
    );

    // Part B: Undoing a personal Bot Edit revokes an in-flight DM turn that consumed the edited version.
    let base = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_def.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Use Rust 2021".into()),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(bot_def.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let edited = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_def.id.clone(),
                id: base.id.clone(),
                version: base.version,
                action: BotMemoryAction::Edit,
                text: Some("Use Rust 2024".into()),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(bot_def.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let edit_entry = rt
        .memory_journal(&c.owner, BotMemoryScope::Bot, &bot_def.id, 0)
        .await
        .unwrap()
        .into_iter()
        .find(|e| e.op == BotMemoryJournalOp::Edit && e.memory_id == edited.id)
        .expect("personal edit journal entry");

    ports.hold_request("dm-consumes-edited-memory");
    ports.push_llm(answer_ok("Should be cancelled by undo Edit"));
    let running_edit = rt
        .send(&c, msg(&dm_conv, "dm-consumes-edited-memory"))
        .await
        .unwrap();
    ports.wait_hold_entered().await;

    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: edit_entry.id,
            scope: Some(BotMemoryScope::Bot),
            scope_id: Some(bot_def.id.clone()),
        },
    )
    .await
    .unwrap();
    ports.hold_release.notify_waiters();

    let finished_edit = wait_task_terminal(&rt, &c.owner, &running_edit.task_id).await;
    assert_eq!(
        finished_edit.state,
        BotState::Cancelled,
        "Undoing personal Bot Edit must cancel in-flight DM turns that consumed the edited memory"
    );

    let memories = rt.memories(&c.owner, &bot_def.id).await.unwrap();
    let restored = memories
        .iter()
        .find(|m| m.id == base.id)
        .expect("original personal memory should remain restored");
    assert_eq!(restored.text, "Use Rust 2021");

    server.abort();
}
