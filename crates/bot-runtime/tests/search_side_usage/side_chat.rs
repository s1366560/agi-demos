use super::*;

#[tokio::test]
async fn side_chat_uses_bot_side_answer_over_llm_generate_rejects_rooms_and_never_mutates_main_history(
) {
    let ports = Arc::new(TestPorts::default());
    let store = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let bot = rt
        .define_for(
            &c,
            BotDefinition {
                name: "Analyst".into(),
                provider: "openai".into(),
                model: "gpt-4o".into(),
                workspace: ".".into(),
                tools: vec!["read".into()],
                preapproved: vec!["read".into()],
                ..Default::default()
            },
            [("read".into(), "b-read".into())].into(),
        )
        .await
        .unwrap();
    let mut archived = define_bot(&rt, &c, "ArchivedBot", "openai", "gpt-4o").await;
    archived.archived = true;
    rt.define_for(&c, archived.clone(), Default::default())
        .await
        .unwrap();
    let room = rt
        .save_room(
            &c,
            BotRoom {
                name: "TeamRoom".into(),
                host_id: bot.id.clone(),
                members: vec![bot.id.clone()],
                ..Default::default()
            },
            false,
        )
        .await
        .unwrap();

    // Fail-closed input validation: rooms, unknown bot, archived bot, empty question.
    for bad_req in [
        BotSideAskRequest {
            bot_id: format!("room:{}", room.id),
            chat_id: None,
            question: "What is happening?".into(),
        },
        BotSideAskRequest {
            bot_id: "missing-bot".into(),
            chat_id: None,
            question: "Hi?".into(),
        },
        BotSideAskRequest {
            bot_id: archived.id.clone(),
            chat_id: None,
            question: "Hi?".into(),
        },
        BotSideAskRequest {
            bot_id: bot.id.clone(),
            chat_id: None,
            question: "   \n ".into(),
        },
    ] {
        assert!(rt.ask_side_chat(&c, bad_req).await.is_err());
    }
    assert!(rt
        .list_side_chats(&c.owner, &format!("room:{}", room.id))
        .await
        .is_err());

    let conv = format!("bot:{}", bot.id);
    let worker = rt.clone();
    let handle = tokio::spawn(async move { worker.serve().await });

    // Complete Turn 1 so the Bot has completed history.
    ports.push_llm(answer_ok("Completed baseline report Q1", 60, 25));
    let r1 = rt
        .send(&c, msg(&conv, "Summarize Q1 baseline"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &r1.task_id).await;

    // Start Turn 2 which enters an in-flight tool call (`read`) and holds inside `tools.invoke`.
    ports.hold_tool("read");
    ports.push_llm(Ok(json!({
        "arguments": {
            "action": "tool",
            "tool": "read",
            "arguments": {"path": "INFLIGHT_SECRET_FILE.txt"},
            "text": "Reading file"
        },
        "input_tokens": 50,
        "output_tokens": 20,
        "usage": 70
    })));
    ports.push_tool(Ok(json!({"output": "file contents"})));

    let r2 = rt.send(&c, msg(&conv, "Inspect the file")).await.unwrap();
    ports.wait_tool_hold_entered().await;

    let before_history = rt.history(&c.owner, &conv, "", 0).await.unwrap();
    let before_snap = rt.snapshot(&c.owner, 0).await.unwrap();
    let before_msg_count = before_snap.messages.len();

    // Ask a side question while Turn 2 has an in-flight tool call.
    ports.seen_llm_inputs.lock().unwrap().clear();
    ports.push_llm(side_ok("Q1 baseline was already completed.", 120, 45));
    let chat1 = rt
        .ask_side_chat(
            &c,
            BotSideAskRequest {
                bot_id: bot.id.clone(),
                chat_id: None,
                question: "What did Q1 say?".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(chat1.bot_id, bot.id);
    assert_eq!(chat1.turns.len(), 1);
    assert_eq!(chat1.turns[0].status, BotSideTurnStatus::Done);
    assert_eq!(
        chat1.turns[0].answer.as_deref(),
        Some("Q1 baseline was already completed.")
    );

    // Inspect the exact llm.bot.generate call for /side.
    let side_call = ports
        .seen_llm_inputs
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(side_call["tool"]["name"], "bot_side_answer");
    assert_eq!(
        side_call["tool"]["parameters"]["required"],
        json!(["answer"])
    );
    assert!(side_call["system"]
        .as_str()
        .unwrap_or("")
        .contains("bot_side_answer"));
    let side_prompt = side_call["prompt"].as_str().unwrap_or("");
    assert!(
        side_prompt.contains("Completed baseline report Q1"),
        "side snapshot must include completed turn history"
    );
    assert!(
        !side_prompt.contains("INFLIGHT_SECRET_FILE.txt"),
        "side snapshot must never include in-flight incomplete tool calls: {side_prompt}"
    );

    // Zero mutation to main conversation history or active tasks.
    let after_history = rt.history(&c.owner, &conv, "", 0).await.unwrap();
    assert_eq!(before_history.len(), after_history.len());
    let after_snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(after_snap.messages.len(), before_msg_count);
    assert_eq!(
        after_snap
            .side_chat_counts
            .as_ref()
            .and_then(|m| m.get(&bot.id))
            .copied(),
        Some(1)
    );

    // Follow-up turn on the same side chat thread.
    ports.push_llm(side_ok("Follow-up clarification.", 90, 30));
    let chat1_v2 = rt
        .ask_side_chat(
            &c,
            BotSideAskRequest {
                bot_id: bot.id.clone(),
                chat_id: Some(chat1.id.clone()),
                question: "Any other detail?".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(chat1_v2.id, chat1.id);
    assert_eq!(chat1_v2.turns.len(), 2);
    assert_eq!(chat1_v2.turns[1].status, BotSideTurnStatus::Done);
    let snap_after_followup = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(
        snap_after_followup
            .side_chat_counts
            .as_ref()
            .and_then(|m| m.get(&bot.id))
            .copied(),
        Some(1),
        "follow-up must not increment thread count"
    );

    // Review Focus #3: Fail-closed when model omits bot_side_answer, returns empty or non-string answer, or wrong tool.
    for bad_reply in [
        Ok(
            json!({"text": "prose without bot_side_answer", "input_tokens": 30, "output_tokens": 10, "usage": 40}),
        ),
        Ok(
            json!({"arguments": {"answer": "   "}, "input_tokens": 20, "output_tokens": 5, "usage": 25}),
        ),
        Ok(
            json!({"arguments": {"answer": 12345}, "input_tokens": 20, "output_tokens": 5, "usage": 25}),
        ),
        Ok(
            json!({"tool": "bash", "arguments": {"answer": "sneaky"}, "input_tokens": 20, "output_tokens": 5, "usage": 25}),
        ),
    ] {
        ports.push_llm(bad_reply);
        assert!(rt
            .ask_side_chat(
                &c,
                BotSideAskRequest {
                    bot_id: bot.id.clone(),
                    chat_id: Some(chat1.id.clone()),
                    question: "Should fail closed".into(),
                },
            )
            .await
            .is_err());
    }

    // Failed turns are durably recorded with Failed status and zero mutation to main history.
    let listed = rt.list_side_chats(&c.owner, &bot.id).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].turns.len(), 6);
    for failed_turn in &listed[0].turns[2..] {
        assert_eq!(failed_turn.status, BotSideTurnStatus::Failed);
        assert!(failed_turn.answer.is_none());
        assert!(failed_turn.error.is_some());
    }
    assert_eq!(
        rt.history(&c.owner, &conv, "", 0).await.unwrap().len(),
        before_history.len(),
        "failed side turns must never mutate main history"
    );

    // Release Turn 2 and ensure it completes cleanly unaffected by /side.
    ports.push_llm(answer_ok("Turn 2 complete", 40, 15));
    ports.tool_hold_release.notify_waiters();
    let t2 = wait_task_terminal(&rt, &c.owner, &r2.task_id).await;
    assert_eq!(t2.state, BotState::Completed);

    // Usage report records side-chat usage under kind == "side".
    let usage = rt
        .usage_report(&c.owner, BotUsageRange::Hours24)
        .await
        .unwrap();
    let side_usage = usage
        .by_kind
        .iter()
        .find(|b| b.key == "side")
        .expect("side usage must be recorded");
    assert!(side_usage.total_tokens >= (120 + 45 + 90 + 30));

    // Create a second side chat thread, then delete both (one with bot_id, one resolving bot_id).
    ports.push_llm(side_ok("Second thread answer", 50, 20));
    let chat2 = rt
        .ask_side_chat(
            &c,
            BotSideAskRequest {
                bot_id: bot.id.clone(),
                chat_id: None,
                question: "Second thread?".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .side_chat_counts
            .unwrap()[&bot.id],
        2
    );

    rt.delete_side_chat(&c.owner, &bot.id, &chat1.id)
        .await
        .unwrap();
    assert_eq!(
        rt.list_side_chats(&c.owner, &bot.id).await.unwrap().len(),
        1
    );
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .side_chat_counts
            .unwrap()[&bot.id],
        1
    );
    // Asking on a deleted chat_id fails closed.
    assert!(rt
        .ask_side_chat(
            &c,
            BotSideAskRequest {
                bot_id: bot.id.clone(),
                chat_id: Some(chat1.id.clone()),
                question: "Revive?".into(),
            },
        )
        .await
        .is_err());

    // Delete second thread resolving bot_id automatically when bot_id is empty.
    rt.delete_side_chat(&c.owner, "", &chat2.id).await.unwrap();
    assert!(rt
        .list_side_chats(&c.owner, &bot.id)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        rt.snapshot(&c.owner, 0)
            .await
            .unwrap()
            .side_chat_counts
            .unwrap()
            .get(&bot.id)
            .copied()
            .unwrap_or(0),
        0
    );

    handle.abort();
}

#[tokio::test]
async fn concurrent_side_chat_followups_preserve_all_turns_without_lost_update() {
    let ports = Arc::new(TestPorts::default());
    let store = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let bot = define_bot(&rt, &c, "ConcurrentBot", "openai", "gpt-4o").await;

    // Create the initial side chat thread with Turn 1.
    ports.push_llm(side_ok("Initial answer", 100, 30));
    let chat = rt
        .ask_side_chat(
            &c,
            BotSideAskRequest {
                bot_id: bot.id.clone(),
                chat_id: None,
                question: "Initial question".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(chat.turns.len(), 1);

    // Barrier forces both concurrent follow-ups to overlap in llm.bot.generate after reading Turn 1.
    ports.set_side_barrier(2);
    let fut_a = rt.ask_side_chat(
        &c,
        BotSideAskRequest {
            bot_id: bot.id.clone(),
            chat_id: Some(chat.id.clone()),
            question: "Follow-up A".into(),
        },
    );
    let fut_b = rt.ask_side_chat(
        &c,
        BotSideAskRequest {
            bot_id: bot.id.clone(),
            chat_id: Some(chat.id.clone()),
            question: "Follow-up B".into(),
        },
    );
    let (res_a, res_b) = tokio::join!(fut_a, fut_b);
    res_a.expect("follow-up A must succeed");
    res_b.expect("follow-up B must succeed");

    let listed = rt.list_side_chats(&c.owner, &bot.id).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].turns.len(),
        3,
        "both concurrent follow-up turns must be preserved: {:?}",
        listed[0].turns
    );
    assert!(listed[0]
        .turns
        .iter()
        .any(|t| t.question == "Follow-up A"
            && t.answer.as_deref() == Some("Answer for: Follow-up A")));
    assert!(listed[0]
        .turns
        .iter()
        .any(|t| t.question == "Follow-up B"
            && t.answer.as_deref() == Some("Answer for: Follow-up B")));

    let snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(
        snap.side_chat_counts.unwrap().get(&bot.id).copied(),
        Some(1)
    );
    let usage = rt
        .usage_report(&c.owner, BotUsageRange::Hours24)
        .await
        .unwrap();
    assert_eq!(usage.calls, 3);
    assert_eq!(usage.total_tokens, 130 + 60 + 60);
}
