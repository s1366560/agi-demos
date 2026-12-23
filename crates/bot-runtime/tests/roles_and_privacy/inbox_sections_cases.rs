use super::*;

#[tokio::test]
async fn sections_crud_orphan_cleanup_and_primary_main_bot_exclusion() {
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        Arc::new(ScriptedPorts::default()),
    );
    let c = caller();

    let chief = rt.bootstrap_chief(&c).await.unwrap();
    let sec_a = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Create,
                name: Some("Engineering".into()),
                color: Some("blue".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(sec_a.len(), 1);
    let sec_a_id = sec_a[0].id.clone();

    let both = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Create,
                name: Some("Operations".into()),
                color: Some("green".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(both.len(), 2);
    let sec_b_id = both[1].id.clone();

    // Rename, recolor, collapse, reorder.
    let renamed = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Rename,
                id: Some(sec_a_id.clone()),
                name: Some("Platform".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed[0].name, "Platform");

    let recolored = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Recolor,
                id: Some(sec_a_id.clone()),
                color: Some("violet".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(recolored[0].color.as_deref(), Some("violet"));

    let collapsed = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Collapse,
                id: Some(sec_a_id.clone()),
                collapsed: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(collapsed[0].collapsed);

    let reordered = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Reorder,
                section_ids: Some(vec![sec_b_id.clone(), sec_a_id.clone()]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(reordered[0].id, sec_b_id);
    assert_eq!(reordered[1].id, sec_a_id);

    // Primary Main Bot's section_id is always cleared automatically.
    let mut chief_update = chief.clone();
    chief_update.section_id = Some(sec_a_id.clone());
    let saved_chief = rt.define(&c.owner, chief_update).await.unwrap();
    assert_eq!(saved_chief.section_id, None);

    // Regular Bot and Room can belong to a section; dissolving clears section_id without deleting them.
    let worker = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "Worker".into(),
                section_id: Some(sec_a_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(worker.section_id.as_deref(), Some(sec_a_id.as_str()));

    let room = rt
        .room(
            &c.owner,
            BotRoom {
                name: "DevRoom".into(),
                host_id: saved_chief.id.clone(),
                members: vec![saved_chief.id.clone(), worker.id.clone()],
                section_id: Some(sec_a_id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(room.section_id.as_deref(), Some(sec_a_id.as_str()));

    let after_dissolve = rt
        .mutate_section(
            &c.owner,
            BotSectionCommand {
                action: BotSectionAction::Dissolve,
                id: Some(sec_a_id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(after_dissolve.len(), 1);
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(
        snap.bots
            .iter()
            .find(|b| b.id == worker.id)
            .unwrap()
            .section_id,
        None
    );
    assert_eq!(
        snap.rooms
            .iter()
            .find(|r| r.id == room.id)
            .unwrap()
            .section_id,
        None
    );
}

#[tokio::test]
async fn inbox_derives_decide_fix_suggest_and_model_blocked_without_flagging_system_default() {
    let ports = Arc::new(ScriptedPorts::default());
    let rt = Runtime::new(
        sqlite::open(std::path::Path::new(":memory:")).unwrap(),
        ports.clone(),
    );
    let c = caller();

    // Bot with empty provider/model ("System default") emits 0 MissingModel items.
    let bot_a = rt
        .define(
            &c.owner,
            BotDefinition {
                name: "DefaultBot".into(),
                provider: String::new(),
                model: String::new(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let inbox = snap.inbox.expect("projected inbox");
    assert_eq!(inbox.count, 0);
    assert!(inbox
        .items
        .iter()
        .all(|item| item.kind != BotInboxKind::MissingModel));

    // Recording AUTH_ERROR sets bot.model_blocked and surfaces MissingModel in Inbox Fix.
    ports.push_llm(Err("AUTH_ERROR".into()));
    let runner = serve(&rt);
    let failed_req = rt
        .send(&c, msg(&format!("bot:{}", bot_a.id), "Hello"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &failed_req.task_id, BotState::Failed).await;

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let blocked_bot = snap.bots.iter().find(|b| b.id == bot_a.id).unwrap().clone();
    assert_eq!(blocked_bot.model_blocked.as_deref(), Some("AUTH_ERROR"));
    let inbox = snap.inbox.expect("projected inbox");
    assert!(inbox.items.iter().any(|i| {
        i.group == BotInboxGroup::Fix
            && i.kind == BotInboxKind::MissingModel
            && i.ref_id == bot_a.id
    }));
    assert!(inbox.items.iter().any(|i| {
        i.group == BotInboxGroup::Fix
            && i.kind == BotInboxKind::Failed
            && i.ref_id == failed_req.task_id
    }));

    // Saving updated model clears model_blocked and removes MissingModel from Inbox.
    let mut updated = blocked_bot;
    updated.provider = "openai".into();
    updated.model = "gpt-4o".into();
    let saved = rt.define(&c.owner, updated).await.unwrap();
    assert_eq!(saved.model_blocked, None);
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(!snap
        .inbox
        .unwrap()
        .items
        .iter()
        .any(|i| i.kind == BotInboxKind::MissingModel));

    // A subsequent successful model turn also clears model_blocked if it was set again.
    ports.push_llm(Err("INSUFFICIENT_QUOTA".into()));
    let quota_req = rt
        .send(&c, msg(&format!("bot:{}", saved.id), "Try again"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &quota_req.task_id, BotState::Failed).await;
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .bots
            .iter()
            .find(|b| b.id == saved.id)
            .unwrap()
            .model_blocked
            .as_deref(),
        Some("INSUFFICIENT_QUOTA")
    );
    ports.push_llm(Ok(json!({
        "arguments": {"action": "answer", "text": "Recovered", "verified": true, "verification": "ok"}
    })));
    let ok_req = rt
        .send(&c, msg(&format!("bot:{}", saved.id), "Recover now"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &ok_req.task_id, BotState::Completed).await;
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .bots
            .iter()
            .find(|b| b.id == saved.id)
            .unwrap()
            .model_blocked,
        None
    );

    // Also add Decide (Question + GoalWaiting), Fix (RoomPaused), Suggest (MemoryProposal) and verify ordering & unread_by_conversation.
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "ask",
            "text": "Which branch?"
        }
    })));
    let ask_req = rt
        .send(&c, msg(&format!("bot:{}", saved.id), "Deploy"))
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &ask_req.task_id, BotState::WaitingInput).await;

    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "answer",
            "text": "Got it",
            "verified": true,
            "verification": "noted",
            "memory": "prefer dark mode"
        }
    })));
    let mem_req = rt
        .send(
            &c,
            msg(&format!("bot:{}", saved.id), "Please prefer dark mode"),
        )
        .await
        .unwrap();
    wait_task(&rt, &c.owner, &mem_req.task_id, BotState::Completed).await;

    rt.room(
        &c.owner,
        BotRoom {
            name: "PausedRoom".into(),
            host_id: saved.id.clone(),
            members: vec![saved.id.clone()],
            idle_paused: Some(true),
            idle_pause_reason: Some("Stagnation limit reached".into()),
            goal: Some(BotGroupGoal {
                id: "goal-1".into(),
                title: "Ship v1".into(),
                objective: "Release".into(),
                status: BotGoalStatus::Active,
                waiting_user: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    runner.abort();

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let inbox = snap.inbox.expect("projected inbox");
    assert_eq!(
        inbox.count,
        inbox.decide_count + inbox.fix_count + inbox.suggest_count
    );
    assert!(inbox.decide_count >= 2);
    assert!(inbox.fix_count >= 2);
    assert_eq!(inbox.suggest_count, 1);
    for pair in inbox.items.windows(2) {
        assert!(pair[0].group <= pair[1].group);
    }
    let unread_map = snap
        .unread_by_conversation
        .expect("unread_by_conversation map");
    assert!(
        unread_map
            .get(&format!("bot:{}", saved.id))
            .copied()
            .unwrap_or(0)
            >= 1
    );

    // Muting the Bot clears its entry from unread_by_conversation.
    let mut muted = snap.bots.into_iter().find(|b| b.id == saved.id).unwrap();
    muted.muted = Some(true);
    rt.define(&c.owner, muted).await.unwrap();
    let muted_unread = rt
        .snapshot(&c.owner, 0)
        .await
        .unwrap()
        .unread_by_conversation
        .unwrap();
    assert!(!muted_unread.contains_key(&format!("bot:{}", saved.id)));
}
