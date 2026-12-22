use super::*;
use std::collections::BTreeSet;

#[tokio::test]
async fn search_finds_hot_and_archived_cjk_and_ascii_messages_with_cursor_pagination() {
    let ports = Arc::new(TestPorts::default());
    let store = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let b1 = define_bot(&rt, &c, "Alpha", "openai", "gpt-4o").await;
    let b2 = define_bot(&rt, &c, "Beta", "openai", "gpt-4o").await;
    let conv1 = format!("bot:{}", b1.id);
    let conv2 = format!("bot:{}", b2.id);

    // Seed archived CJK and ASCII matches well before the 96-event hot window.
    let cjk_prefix = "前置背景描述".repeat(12);
    let cjk_suffix = "后续执行方案说明".repeat(12);
    let archived_cjk = format!("{cjk_prefix}季度预算分析报告{cjk_suffix}");
    rt.send(&c, msg(&conv1, &archived_cjk)).await.unwrap();
    rt.send(&c, msg(&conv1, "Archived Quarterly Budget Review 2026"))
        .await
        .unwrap();
    rt.send(&c, msg(&conv2, "Other conversation quarterly budget note"))
        .await
        .unwrap();

    // Push > 110 filler messages so the first messages are evicted from hot Account.events (cap 96).
    for i in 0..60 {
        rt.send(&c, msg(&conv1, &format!("filler turn number {i}")))
            .await
            .unwrap();
    }

    // Add hot CJK and ASCII matches at the tail.
    rt.send(&c, msg(&conv1, "最新一版季度预算分析报告已完成"))
        .await
        .unwrap();
    rt.send(&c, msg(&conv1, "Hot QUARTERLY BUDGET update"))
        .await
        .unwrap();

    // Confirm archived messages actually left the hot snapshot window.
    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(
        !snap
            .messages
            .iter()
            .any(|m| m.payload.text.contains("Archived Quarterly Budget")),
        "setup must evict early messages from hot Account.events"
    );

    // Validation failures: empty, whitespace-only, > 200 chars, negative cursor.
    assert!(rt.search_messages(&c.owner, "", None, 0, 30).await.is_err());
    assert!(rt
        .search_messages(&c.owner, "   \t\n ", None, 0, 30)
        .await
        .is_err());
    let too_long = "a".repeat(201);
    assert!(rt
        .search_messages(&c.owner, &too_long, None, 0, 30)
        .await
        .is_err());
    assert!(rt
        .search_messages(&c.owner, "budget", None, -1, 30)
        .await
        .is_err());

    // CJK search finds both hot and archived messages, newest first, UTF-8 safe snippet.
    let cjk_hits = rt
        .search_messages(&c.owner, "季度预算分析报告", Some(&conv1), 0, 10)
        .await
        .unwrap();
    assert_eq!(cjk_hits.len(), 2);
    assert!(cjk_hits[0].seq > cjk_hits[1].seq);
    assert!(cjk_hits[0].snippet.contains("季度预算分析报告"));
    assert!(cjk_hits[1].snippet.contains("季度预算分析报告"));
    assert!(cjk_hits.iter().all(|h| h.conversation_id == conv1));

    // Case-insensitive ASCII search across all conversations with cursor pagination (limit 2).
    let page1 = rt
        .search_messages(&c.owner, "quarterly budget", None, 0, 2)
        .await
        .unwrap();
    assert_eq!(page1.len(), 2);
    assert!(page1[0].seq > page1[1].seq);

    let page2 = rt
        .search_messages(&c.owner, "quarterly budget", None, page1[1].seq, 2)
        .await
        .unwrap();
    assert_eq!(page2.len(), 1);
    assert!(page2[0].seq < page1[1].seq);

    let page3 = rt
        .search_messages(&c.owner, "quarterly budget", None, page2[0].seq, 2)
        .await
        .unwrap();
    assert!(page3.is_empty());

    let seen_ids: BTreeSet<String> = page1
        .iter()
        .chain(&page2)
        .map(|r| r.message_id.clone())
        .collect();
    assert_eq!(seen_ids.len(), 3);

    // Filtering by conversation_id restricts matches strictly to conv2.
    let conv2_hits = rt
        .search_messages(&c.owner, "quarterly budget", Some(&conv2), 0, 10)
        .await
        .unwrap();
    assert_eq!(conv2_hits.len(), 1);
    assert_eq!(conv2_hits[0].conversation_id, conv2);
}

#[tokio::test]
async fn new_part_advances_model_history_floor_only_when_idle_while_keeping_history_searchable() {
    let ports = Arc::new(TestPorts::default());
    let store = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let b1 = define_bot(&rt, &c, "Lead", "openai", "gpt-4o").await;
    let b2 = define_bot(&rt, &c, "Helper", "openai", "gpt-4o").await;
    let conv = format!("bot:{}", b1.id);

    // Save a Bot memory and a Routine to verify /new-part preserves them intact.
    rt.control_memory(
        &c,
        BotMemoryControl {
            bot_id: b1.id.clone(),
            action: BotMemoryAction::Add,
            text: Some("Always use metric units".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let routine = rt
        .save_routine(
            &c,
            BotRoutine {
                conversation_id: conv.clone(),
                name: "Morning check".into(),
                objective: "Report status".into(),
                schedule: BotSchedule::Interval { minutes: 60 },
                enabled: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let worker = rt.clone();
    let handle = tokio::spawn(async move { worker.serve().await });

    // Turn 1 completes with a distinct marker.
    ports.push_llm(answer_ok("Acknowledged PHOENIX_99", 50, 20));
    let r1 = rt
        .send(&c, msg(&conv, "Remember codeword PHOENIX_99"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &r1.task_id).await;

    // Hold Turn 2 in flight and verify /new-part is rejected while busy.
    ports.hold_request("Hold turn 2");
    ports.push_llm(answer_ok("Finished hold turn 2", 40, 15));
    let r2 = rt.send(&c, msg(&conv, "Hold turn 2")).await.unwrap();
    ports.wait_hold_entered().await;

    let busy_err = rt
        .submit_control(
            &c,
            BotControl {
                action: "new_part".into(),
                task_id: conv.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        busy_err.to_lowercase().contains("busy") || busy_err.to_lowercase().contains("active"),
        "expected busy rejection, got: {busy_err}"
    );

    // Release Turn 2 and wait until idle.
    ports.hold_release.notify_waiters();
    wait_task_terminal(&rt, &c.owner, &r2.task_id).await;

    // Now /new-part succeeds and is idempotent with operation_id.
    let op_id = "new-part-dm-1".to_string();
    rt.submit_control(
        &c,
        BotControl {
            action: "new_part".into(),
            task_id: conv.clone(),
            operation_id: Some(op_id.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    rt.submit_control(
        &c,
        BotControl {
            action: "new_part".into(),
            task_id: conv.clone(),
            operation_id: Some(op_id),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let updated_b1 = snap.bots.iter().find(|b| b.id == b1.id).unwrap();
    assert!(updated_b1.part_cutoff.is_some_and(|s| s > 0));
    let dividers: Vec<_> = snap
        .messages
        .iter()
        .filter(|e| {
            e.conversation_id == conv
                && e.in_chat()
                && e.payload.text.contains("Started a new context part")
        })
        .collect();
    assert_eq!(dividers.len(), 1, "idempotent replay must emit one divider");

    // Turn 3 after /new-part must NOT receive PHOENIX_99 in model history.
    ports.seen_prompts.lock().unwrap().clear();
    ports.push_llm(answer_ok("Fresh context reply", 30, 10));
    let r3 = rt
        .send(&c, msg(&conv, "Fresh question after part"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &r3.task_id).await;

    let prompt3 = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    assert!(
        !prompt3.to_string().contains("PHOENIX_99"),
        "pre-part text must not leak into model prompt (history or mission_ledger): {prompt3}"
    );

    // Turn 4 MUST see Turn 3 in model history, still excluding Turn 1 anywhere in prompt.
    ports.push_llm(answer_ok("Follow up reply", 30, 10));
    let r4 = rt.send(&c, msg(&conv, "Follow up question")).await.unwrap();
    wait_task_terminal(&rt, &c.owner, &r4.task_id).await;

    let prompt4 = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    assert!(prompt4["history"]
        .to_string()
        .contains("Fresh question after part"));
    assert!(
        !prompt4.to_string().contains("PHOENIX_99"),
        "pre-part text must remain absent from entire prompt on Turn 4: {prompt4}"
    );

    // Scrollable GET /history and GET /search MUST still retain pre-part messages.
    let hist = rt.history(&c.owner, &conv, "", 0).await.unwrap();
    assert!(hist.iter().any(|e| e.payload.text.contains("PHOENIX_99")));
    assert!(hist
        .iter()
        .any(|e| e.payload.text.contains("Started a new context part")));
    let hits = rt
        .search_messages(&c.owner, "PHOENIX_99", Some(&conv), 0, 10)
        .await
        .unwrap();
    assert!(!hits.is_empty());

    // Memories and routines remain intact.
    let mems = rt.memories(&c.owner, &b1.id).await.unwrap();
    assert!(mems.iter().any(|m| m.text.contains("metric units")));
    let routines = rt.routines(&c.owner).await.unwrap();
    assert!(routines.iter().any(|r| r.id == routine.id));

    // Room /new-part: per-member cutoffs, busy target rejection, and idle-only reset.
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "Ops".into(),
                host_id: b1.id.clone(),
                members: vec![b1.id.clone(), b2.id.clone()],
                mode: Some(BotRoomMode::AdminFirst),
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();
    let room_conv = format!("room:{}", room.id);

    ports.push_llm(answer_ok("Noted OLD_ROOM_FACT_77", 40, 15));
    let rr1 = rt
        .send(&c, msg(&room_conv, "Share OLD_ROOM_FACT_77"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &rr1.task_id).await;

    // Hold Helper (b2) busy in room via explicit @Helper mention while Lead (b1) is idle.
    ports.hold_request("@Helper keep busy");
    ports.push_llm(answer_ok("Helper done", 25, 10));
    let rr2 = rt
        .send(&c, msg(&room_conv, "@Helper keep busy"))
        .await
        .unwrap();
    ports.wait_hold_entered().await;

    // Targeted /new-part for busy b2 fails.
    assert!(rt
        .submit_control(
            &c,
            BotControl {
                action: "new_part".into(),
                task_id: room_conv.clone(),
                text: Some(b2.id.clone()),
                ..Default::default()
            },
        )
        .await
        .is_err());

    // Untargeted /new-part updates idle b1 only (b2 stays unset).
    rt.submit_control(
        &c,
        BotControl {
            action: "new_part".into(),
            task_id: room_conv.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let room_snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let r_state = room_snap.rooms.iter().find(|r| r.id == room.id).unwrap();
    let cutoffs = r_state.part_cutoffs.as_ref().unwrap();
    assert!(cutoffs.contains_key(&b1.id));
    assert!(!cutoffs.contains_key(&b2.id));

    // Release b2 so room is idle.
    ports.hold_release.notify_waiters();
    wait_task_terminal(&rt, &c.owner, &rr2.task_id).await;

    // b1 (reset) must NOT see OLD_ROOM_FACT_77 anywhere in its prompt (neither history nor mission_ledger),
    // while non-reset b2 MUST still retain pre-part room context!
    ports.seen_prompts.lock().unwrap().clear();
    ports.push_llm(answer_ok("Lead clean part", 25, 10));
    let rr3 = rt
        .send(&c, msg(&room_conv, "Status after part"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &rr3.task_id).await;
    let lead_prompt = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    assert!(
        !lead_prompt.to_string().contains("OLD_ROOM_FACT_77"),
        "reset room member must not receive pre-part room text via history or mission_ledger: {lead_prompt}"
    );

    ports.seen_prompts.lock().unwrap().clear();
    ports.push_llm(answer_ok("Helper remembers", 25, 10));
    let rr4 = rt
        .send(&c, msg(&room_conv, "@Helper what was shared earlier?"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &rr4.task_id).await;
    let helper_before_reset = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    assert!(
        helper_before_reset.to_string().contains("OLD_ROOM_FACT_77"),
        "non-reset room member must still retain pre-part room context: {helper_before_reset}"
    );

    // Now targeted @Helper /new-part resets b2 as well; b2 must no longer see OLD_ROOM_FACT_77 anywhere.
    rt.submit_control(
        &c,
        BotControl {
            action: "new_part".into(),
            task_id: room_conv.clone(),
            text: Some("@Helper".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let room_snap2 = rt.snapshot(&c.owner, 0).await.unwrap();
    let cutoffs2 = room_snap2
        .rooms
        .iter()
        .find(|r| r.id == room.id)
        .unwrap()
        .part_cutoffs
        .as_ref()
        .unwrap();
    assert!(cutoffs2.contains_key(&b2.id));

    ports.seen_prompts.lock().unwrap().clear();
    ports.push_llm(answer_ok("Helper clean part", 25, 10));
    let rr5 = rt
        .send(&c, msg(&room_conv, "@Helper fresh status check"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &rr5.task_id).await;
    let helper_after_reset = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    assert!(
        !helper_after_reset.to_string().contains("OLD_ROOM_FACT_77"),
        "targeted @Helper reset must exclude pre-part text from history and mission_ledger: {helper_after_reset}"
    );

    // Untargeted /new-part when ALL members are idle removes the room mission ledger cleanly.
    rt.submit_control(
        &c,
        BotControl {
            action: "new_part".into(),
            task_id: room_conv.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let all_reset_snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert!(
        all_reset_snap
            .missions
            .as_ref()
            .is_none_or(|m| !m.contains_key(&room_conv)),
        "resetting all active room members must clear the room mission ledger"
    );

    assert!(!rt
        .search_messages(&c.owner, "OLD_ROOM_FACT_77", Some(&room_conv), 0, 10)
        .await
        .unwrap()
        .is_empty());

    handle.abort();
}

#[tokio::test]
async fn new_part_excludes_pre_part_failed_task_from_mission_ledger_active_tasks() {
    let ports = Arc::new(TestPorts::default());
    let store = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let bot = define_bot(&rt, &c, "Lead", "openai", "gpt-4o").await;
    let conv = format!("bot:{}", bot.id);

    let worker = rt.clone();
    let handle = tokio::spawn(async move { worker.serve().await });

    // Turn 1 ends in BotState::Failed with distinctive objective and failure text.
    ports.push_llm(Err("FAILED_SUMMARY_MARKER_66".into()));
    let r1 = rt
        .send(&c, msg(&conv, "Handle FAILED_PRE_PART_SECRET_55"))
        .await
        .unwrap();
    let t1 = wait_task_terminal(&rt, &c.owner, &r1.task_id).await;
    assert_eq!(t1.state, BotState::Failed);

    // /new-part succeeds because BotState::Failed is terminal.
    rt.submit_control(
        &c,
        BotControl {
            action: "new_part".into(),
            task_id: conv.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    // Next turn after /new-part must NOT see the pre-part Failed task's objective or summary anywhere.
    ports.seen_prompts.lock().unwrap().clear();
    ports.push_llm(answer_ok("Clean post-part reply", 20, 10));
    let r2 = rt
        .send(&c, msg(&conv, "Start clean work after failure"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &r2.task_id).await;

    let prompt = ports.seen_prompts.lock().unwrap().last().unwrap().clone();
    let rendered = prompt.to_string();
    assert!(
        !rendered.contains("FAILED_PRE_PART_SECRET_55"),
        "pre-part Failed task objective leaked into post-part prompt: {rendered}"
    );
    assert!(
        !rendered.contains("FAILED_SUMMARY_MARKER_66"),
        "pre-part Failed task summary leaked into post-part prompt: {rendered}"
    );

    handle.abort();
}
