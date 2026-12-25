use super::*;

#[tokio::test]
async fn usage_report_aggregates_by_day_bot_and_model_and_batch_model_reports_per_bot_outcomes() {
    let ports = Arc::new(TestPorts::default());
    let store = sqlite::open(std::path::Path::new(":memory:")).unwrap();
    let rt = Runtime::new(store, ports.clone());
    let c = caller();

    let alpha = define_bot(&rt, &c, "Alpha", "openai", "gpt-4o").await;
    let beta = define_bot(&rt, &c, "Beta", "anthropic", "claude-sonnet-4").await;
    let mut gamma = define_bot(&rt, &c, "Gamma", "openai", "gpt-4o-mini").await;
    gamma.archived = true;
    let gamma = rt.define_for(&c, gamma, Default::default()).await.unwrap();

    // 1) Suggest usage (100 in / 40 out = 140)
    ports.push_llm(Ok(json!({
        "arguments": {
            "name": "DraftBot",
            "role": "helper",
            "instructions": "help",
            "skills": [],
            "greeting": "hi",
            "tools": [],
            "targets": []
        },
        "input_tokens": 100,
        "output_tokens": 40,
        "usage": 140
    })));
    rt.suggest(
        &c,
        BotDefinition {
            description: "Help with ops".into(),
            provider: "openai".into(),
            model: "gpt-4o".into(),
            ..Default::default()
        },
        BotCapabilities::default(),
    )
    .await
    .unwrap();

    let worker = rt.clone();
    let handle = tokio::spawn(async move { worker.serve().await });

    // 2) Turn on Alpha (500 in / 200 out = 700)
    ports.push_llm(answer_ok("Alpha answer", 500, 200));
    let t_alpha = rt
        .send(&c, msg(&format!("bot:{}", alpha.id), "Hello Alpha"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &t_alpha.task_id).await;

    // 3) Turn on Beta (300 in / 150 out = 450)
    ports.push_llm(answer_ok("Beta answer", 300, 150));
    let t_beta = rt
        .send(&c, msg(&format!("bot:{}", beta.id), "Hello Beta"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &t_beta.task_id).await;

    // 4) Side chat on Alpha (200 in / 80 out = 280)
    ports.push_llm(side_ok("Side note", 200, 80));
    rt.ask_side_chat(
        &c,
        BotSideAskRequest {
            bot_id: alpha.id.clone(),
            chat_id: None,
            question: "Quick question".into(),
        },
    )
    .await
    .unwrap();

    // Verify 7d usage report totals, buckets, by_bot, by_model, by_kind.
    let report = rt
        .usage_report(&c.owner, BotUsageRange::Days7)
        .await
        .unwrap();
    assert_eq!(report.range, BotUsageRange::Days7);
    assert_eq!(report.input_tokens, 1100);
    assert_eq!(report.output_tokens, 470);
    assert_eq!(report.total_tokens, 1570);
    assert_eq!(report.calls, 4);
    assert_eq!(report.buckets.len(), 7);
    let today_bucket = report.buckets.last().unwrap();
    assert_eq!(today_bucket.total_tokens, 1570);
    assert_eq!(today_bucket.calls, 4);
    assert_eq!(today_bucket.by_bot.get(&alpha.id).copied(), Some(980));
    assert_eq!(today_bucket.by_bot.get(&beta.id).copied(), Some(450));
    assert_eq!(
        today_bucket.by_model.get("openai/gpt-4o").copied(),
        Some(1120)
    );
    assert_eq!(
        today_bucket
            .by_model
            .get("anthropic/claude-sonnet-4")
            .copied(),
        Some(450)
    );

    let alpha_row = report.by_bot.iter().find(|r| r.key == alpha.id).unwrap();
    assert_eq!(alpha_row.label, "Alpha");
    assert_eq!(alpha_row.total_tokens, 980);
    assert_eq!(alpha_row.calls, 2);

    let beta_row = report.by_bot.iter().find(|r| r.key == beta.id).unwrap();
    assert_eq!(beta_row.label, "Beta");
    assert_eq!(beta_row.total_tokens, 450);
    assert_eq!(beta_row.calls, 1);

    let openai_row = report
        .by_model
        .iter()
        .find(|r| r.key == "openai/gpt-4o")
        .unwrap();
    assert_eq!(openai_row.provider.as_deref(), Some("openai"));
    assert_eq!(openai_row.label, "gpt-4o");
    assert_eq!(openai_row.total_tokens, 1120);
    assert_eq!(openai_row.calls, 3);

    let kind_turn = report.by_kind.iter().find(|r| r.key == "turn").unwrap();
    assert_eq!(kind_turn.total_tokens, 1150);
    let kind_side = report.by_kind.iter().find(|r| r.key == "side").unwrap();
    assert_eq!(kind_side.total_tokens, 280);
    let kind_suggest = report.by_kind.iter().find(|r| r.key == "suggest").unwrap();
    assert_eq!(kind_suggest.total_tokens, 140);

    // Check bucket counts across all 5 supported ranges.
    for (range, expected_len) in [
        (BotUsageRange::Hours24, 24),
        (BotUsageRange::Days7, 7),
        (BotUsageRange::Days30, 30),
        (BotUsageRange::Weeks12, 12),
        (BotUsageRange::Months12, 12),
    ] {
        let r = rt.usage_report(&c.owner, range).await.unwrap();
        assert_eq!(r.buckets.len(), expected_len, "range {range:?}");
        assert_eq!(r.total_tokens, 1570, "range {range:?}");
    }

    // Trigger model_blocked on Alpha so we verify batch_update_models clears it.
    ports.push_llm(Err("AUTH_ERROR".into()));
    let t_fail = rt
        .send(&c, msg(&format!("bot:{}", alpha.id), "Trigger auth block"))
        .await
        .unwrap();
    wait_task_terminal(&rt, &c.owner, &t_fail.task_id).await;
    let blocked_snap = rt.snapshot(&c.owner, 0).await.unwrap();
    assert_eq!(
        blocked_snap
            .bots
            .iter()
            .find(|b| b.id == alpha.id)
            .unwrap()
            .model_blocked
            .as_deref(),
        Some("AUTH_ERROR")
    );
    assert!(blocked_snap
        .inbox
        .as_ref()
        .unwrap()
        .items
        .iter()
        .any(|i| i.kind == BotInboxKind::MissingModel && i.bot_id.as_deref() == Some(&alpha.id)));

    // Empty bot_ids rejected.
    assert!(rt
        .batch_update_models(
            &c,
            BotBatchModelRequest {
                bot_ids: vec![],
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                reasoning: None,
            },
        )
        .await
        .is_err());

    // Partial batch update: active alpha + beta succeed, archived gamma + nonexistent fail without aborting valid items.
    let batch = rt
        .batch_update_models(
            &c,
            BotBatchModelRequest {
                bot_ids: vec![
                    alpha.id.clone(),
                    beta.id.clone(),
                    gamma.id.clone(),
                    "missing-id".into(),
                ],
                provider: "deepseek".into(),
                model: "deepseek-chat".into(),
                reasoning: Some("high".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(batch.updated, 2);
    assert_eq!(batch.failed, 2);
    assert_eq!(batch.results.len(), 4);
    assert!(batch.results[0].ok && batch.results[0].bot_id == alpha.id);
    assert!(batch.results[1].ok && batch.results[1].bot_id == beta.id);
    assert!(!batch.results[2].ok && batch.results[2].bot_id == gamma.id);
    assert!(batch.results[2].error.is_some());
    assert!(!batch.results[3].ok && batch.results[3].bot_id == "missing-id");
    assert!(batch.results[3].error.is_some());

    let updated_snap = rt.snapshot(&c.owner, 0).await.unwrap();
    for id in [&alpha.id, &beta.id] {
        let def = updated_snap.bots.iter().find(|b| &b.id == id).unwrap();
        assert_eq!(def.provider, "deepseek");
        assert_eq!(def.model, "deepseek-chat");
        assert_eq!(def.reasoning, "high");
        assert_eq!(def.model_blocked, None);
    }
    assert!(!updated_snap
        .inbox
        .as_ref()
        .unwrap()
        .items
        .iter()
        .any(|i| i.kind == BotInboxKind::MissingModel));
    let gamma_after = updated_snap.bots.iter().find(|b| b.id == gamma.id).unwrap();
    assert_eq!(gamma_after.provider, "openai");
    assert_eq!(gamma_after.model, "gpt-4o-mini");

    handle.abort();
}
