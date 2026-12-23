use super::*;

#[tokio::test]
async fn memory_journal_undo_reverses_add_edit_delete_atomically_and_blocks_double_undo() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("journal_undo.sqlite");
    let open = || {
        Runtime::new(
            sqlite::open(&db).unwrap(),
            Arc::new(MemoryTestPorts::default()),
        )
    };
    let rt = open();
    let c = caller();

    let bot = rt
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
                name: "Core".into(),
                host_id: bot.id.clone(),
                members: vec![bot.id.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 1) Add -> Edit -> Delete on Group scope
    let rev0 = rt.status(&c.owner).await.unwrap().revision;
    let added = rt
        .control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some("Initial group rule".into()),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                topic: Some("ops".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(rt.status(&c.owner).await.unwrap().revision > rev0);

    let edited = rt
        .control_memory(
            &c,
            BotMemoryControl {
                id: added.id.clone(),
                version: added.version,
                action: BotMemoryAction::Edit,
                text: Some("Updated group rule".into()),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let deleted = rt
        .control_memory(
            &c,
            BotMemoryControl {
                id: edited.id.clone(),
                version: edited.version,
                action: BotMemoryAction::Delete,
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(deleted.status, BotMemoryStatus::Deleted);
    assert!(rt
        .memories_for_scope(&c.owner, BotMemoryScope::Group, &room.id)
        .await
        .unwrap()
        .is_empty());

    // Fetch journal (newest-first: Delete, Edit, Add)
    let journal = rt
        .memory_journal(&c.owner, BotMemoryScope::Group, &room.id, 0)
        .await
        .unwrap();
    assert_eq!(journal.len(), 3);
    assert_eq!(journal[0].op, BotMemoryJournalOp::Delete);
    assert_eq!(journal[0].before.as_deref(), Some("Updated group rule"));
    assert_eq!(journal[0].after, None);
    assert!(!journal[0].undone);

    assert_eq!(journal[1].op, BotMemoryJournalOp::Edit);
    assert_eq!(journal[1].before.as_deref(), Some("Initial group rule"));
    assert_eq!(journal[1].after.as_deref(), Some("Updated group rule"));
    assert!(!journal[1].undone);

    assert_eq!(journal[2].op, BotMemoryJournalOp::Add);
    assert_eq!(journal[2].before, None);
    assert_eq!(journal[2].after.as_deref(), Some("Initial group rule"));
    assert!(!journal[2].undone);

    // Cursor pagination (`before = journal[0].seq` skips journal[0])
    let older = rt
        .memory_journal(&c.owner, BotMemoryScope::Group, &room.id, journal[0].seq)
        .await
        .unwrap();
    assert_eq!(older.len(), 2);
    assert_eq!(older[0].id, journal[1].id);
    assert_eq!(older[1].id, journal[2].id);

    // Mismatched scope/scope_id fails closed
    assert!(rt
        .undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: journal[0].id.clone(),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
            },
        )
        .await
        .is_err());

    // 2) Undo Delete -> re-inserts "Updated group rule" atomically
    let undone_del = rt
        .undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: journal[0].id.clone(),
                scope: None,
                scope_id: None,
            },
        )
        .await
        .unwrap();
    assert!(undone_del.undone);
    let after_del_undo = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Group, &room.id)
        .await
        .unwrap();
    assert_eq!(after_del_undo.len(), 1);
    assert_eq!(after_del_undo[0].id, added.id);
    assert_eq!(after_del_undo[0].text, "Updated group rule");

    // Double-undo fails closed
    assert_eq!(
        rt.undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: journal[0].id.clone(),
                scope: None,
                scope_id: None,
            },
        )
        .await
        .unwrap_err(),
        "memory journal entry already undone"
    );

    // 3) Undo Edit -> restores "Initial group rule" atomically
    let undone_edit = rt
        .undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: journal[1].id.clone(),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
            },
        )
        .await
        .unwrap();
    assert!(undone_edit.undone);
    let after_edit_undo = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Group, &room.id)
        .await
        .unwrap();
    assert_eq!(after_edit_undo.len(), 1);
    assert_eq!(after_edit_undo[0].text, "Initial group rule");

    // 4) Concurrent double-undo race on Add -> exactly 1 succeeds, 1 fails
    let sync = Arc::new(tokio::sync::Barrier::new(2));
    let race = |r: Runtime| {
        let cmd = BotMemoryUndoCommand {
            entry_id: journal[2].id.clone(),
            scope: Some(BotMemoryScope::Group),
            scope_id: Some(room.id.clone()),
        };
        let caller = c.clone();
        let sync = sync.clone();
        tokio::spawn(async move {
            sync.wait().await;
            r.undo_memory(&caller, cmd).await
        })
    };
    let (a, b) = tokio::join!(race(open()), race(open()));
    let results = [a.unwrap(), b.unwrap()];
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);

    assert!(rt
        .memories_for_scope(&c.owner, BotMemoryScope::Group, &room.id)
        .await
        .unwrap()
        .is_empty());
    let final_journal = rt
        .memory_journal(&c.owner, BotMemoryScope::Group, &room.id, 0)
        .await
        .unwrap();
    assert!(final_journal.iter().all(|e| e.undone));

    // 5) Scope char budgets: Team = 4,000; Bot soft = 8,000 (model) / hard = 16,000 (user); max 128 entries
    let chunk = "t".repeat(2_000);
    for _ in 0..2 {
        rt.control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some(chunk.clone()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(
        rt.control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some("x".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err(),
        "memory full"
    );

    // User can write 8,001..=16,000 chars into Bot scope (hard limit),
    // while model remember enforces the 8,000 soft limit!
    let ports = Arc::new(MemoryTestPorts::default());
    let rt_model = Runtime::new(sqlite::open(&db).unwrap(), ports.clone());
    rt_model
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("b".repeat(8_000)),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(bot.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // User can still add another 100 chars (up to 16,000 hard limit)
    rt_model
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("u".repeat(100)),
                scope: Some(BotMemoryScope::Bot),
                scope_id: Some(bot.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Model remember beyond 8,000 soft limit fails with "memory full"
    let server = tokio::spawn({
        let r = rt_model.clone();
        async move { r.serve().await }
    });
    ports.push_llm(mem_action(json!({
        "op": "remember",
        "scope": "bot",
        "text": "Model entry beyond 8k soft cap"
    })));
    let r_soft = rt_model
        .send(&c, msg(&format!("bot:{}", bot.id), "save beyond soft cap"))
        .await
        .unwrap();
    let t_soft = wait_task_terminal(&rt_model, &c.owner, &r_soft.task_id).await;
    assert_eq!(t_soft.state, BotState::Failed);
    assert_eq!(t_soft.result, "memory full");
    server.abort();

    // 6) Max 128 entries per scope enforced cleanly on Group scope
    for i in 0..128 {
        rt.control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some(format!("entry-{i}")),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
    assert_eq!(
        rt.control_memory(
            &c,
            BotMemoryControl {
                action: BotMemoryAction::Add,
                text: Some("entry-128".into()),
                scope: Some(BotMemoryScope::Group),
                scope_id: Some(room.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err(),
        "memory full"
    );

    // 7) Legacy Pending memory proposal still surfaces in Inbox Suggest and remains confirmable
    let ports2 = Arc::new(MemoryTestPorts::default());
    let rt2 = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports2.clone(),
    );
    let legacy_bot = rt2
        .define(
            &c.owner,
            BotDefinition {
                name: "Legacy".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    ports2.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Got it",
            "verified": true,
            "verification": "legacy proposal",
            "memory": "short bullets"
        },
        "usage": 5
    })));
    let server2 = tokio::spawn({
        let r = rt2.clone();
        async move { r.serve().await }
    });
    let req_leg = rt2
        .send(
            &c,
            msg(
                &format!("bot:{}", legacy_bot.id),
                "Please use short bullets always",
            ),
        )
        .await
        .unwrap();
    let t_leg = wait_task_terminal(&rt2, &c.owner, &req_leg.task_id).await;
    server2.abort();
    let ack_leg = t_leg.memory_receipt.expect("legacy pending receipt");
    assert_eq!(ack_leg.status, BotMemoryStatus::Pending);
    let snap_leg = rt2.snapshot(&c.owner, 0).await.unwrap();
    let inbox = snap_leg.inbox.expect("inbox");
    assert_eq!(inbox.suggest_count, 1);
    assert!(inbox
        .items
        .iter()
        .any(|i| i.kind == BotInboxKind::MemoryProposal && i.ref_id == ack_leg.id));
    let confirmed = rt2
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: legacy_bot.id.clone(),
                id: ack_leg.id,
                version: ack_leg.version,
                action: BotMemoryAction::Confirm,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(confirmed.status, BotMemoryStatus::Saved);
}

#[tokio::test]
async fn stale_memory_undo_rejects_superseded_edits_and_allows_reverse_order() {
    let ports = Arc::new(MemoryTestPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports,
    );
    let c = caller();
    let bot_a = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "UndoGuard".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // 1) A -> B -> C edit chain on the same memory entry.
    let mem_a = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Value A".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let mem_b = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                id: mem_a.id.clone(),
                version: mem_a.version,
                action: BotMemoryAction::Edit,
                text: Some("Value B".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _mem_c = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                id: mem_b.id.clone(),
                version: mem_b.version,
                action: BotMemoryAction::Edit,
                text: Some("Value C".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let journal = rt
        .memory_journal(&c.owner, BotMemoryScope::Team, "team", 0)
        .await
        .unwrap();
    let j_bc = journal
        .iter()
        .find(|e| e.op == BotMemoryJournalOp::Edit && e.after.as_deref() == Some("Value C"))
        .unwrap();
    let j_ab = journal
        .iter()
        .find(|e| e.op == BotMemoryJournalOp::Edit && e.after.as_deref() == Some("Value B"))
        .unwrap();
    let j_add = journal
        .iter()
        .find(|e| e.op == BotMemoryJournalOp::Add && e.memory_id == mem_a.id)
        .unwrap();

    // Undoing A->B while live state is C MUST be rejected as stale, leaving C intact.
    let err_ab = rt
        .undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: j_ab.id.clone(),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
            },
        )
        .await
        .unwrap_err();
    assert!(
        err_ab.starts_with("stale"),
        "expected stale error, got: {err_ab}"
    );

    // Undoing Add(A) while live state is C MUST also be rejected as stale.
    let err_add = rt
        .undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: j_add.id.clone(),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
            },
        )
        .await
        .unwrap_err();
    assert!(
        err_add.starts_with("stale"),
        "expected stale error, got: {err_add}"
    );
    let live = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    assert_eq!(live[0].text, "Value C");

    // Undoing in reverse order (B->C, then A->B, then Add A) MUST succeed step by step.
    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: j_bc.id.clone(),
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
        },
    )
    .await
    .unwrap();
    let live = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    assert_eq!(live[0].text, "Value B");

    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: j_ab.id.clone(),
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
        },
    )
    .await
    .unwrap();
    let live = rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap();
    assert_eq!(live[0].text, "Value A");

    rt.undo_memory(
        &c,
        BotMemoryUndoCommand {
            entry_id: j_add.id.clone(),
            scope: Some(BotMemoryScope::Team),
            scope_id: Some("team".into()),
        },
    )
    .await
    .unwrap();
    assert!(rt
        .memories_for_scope(&c.owner, BotMemoryScope::Team, "team")
        .await
        .unwrap()
        .is_empty());

    // 2) Text cycle X -> Y -> X: undoing Add(X) MUST still be rejected because newer
    //    non-undone edits exist even though live text happens to equal X again.
    let cyc_x = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                action: BotMemoryAction::Add,
                text: Some("Cycle X".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let cyc_y = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                id: cyc_x.id.clone(),
                version: cyc_x.version,
                action: BotMemoryAction::Edit,
                text: Some("Cycle Y".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let _cyc_x2 = rt
        .control_memory(
            &c,
            BotMemoryControl {
                bot_id: bot_a.id.clone(),
                id: cyc_y.id.clone(),
                version: cyc_y.version,
                action: BotMemoryAction::Edit,
                text: Some("Cycle X".into()),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let cyc_journal = rt
        .memory_journal(&c.owner, BotMemoryScope::Team, "team", 0)
        .await
        .unwrap();
    let cyc_add = cyc_journal
        .iter()
        .find(|e| e.op == BotMemoryJournalOp::Add && e.memory_id == cyc_x.id)
        .unwrap();
    let err_cyc = rt
        .undo_memory(
            &c,
            BotMemoryUndoCommand {
                entry_id: cyc_add.id.clone(),
                scope: Some(BotMemoryScope::Team),
                scope_id: Some("team".into()),
            },
        )
        .await
        .unwrap_err();
    assert!(
        err_cyc.starts_with("stale"),
        "expected stale error on cycle undo, got: {err_cyc}"
    );
}
