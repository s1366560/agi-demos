use agistack_bot_protocol::*;
use std::collections::BTreeMap;

fn assert_roundtrip<T>(value: T)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let encoded = serde_json::to_string(&value).unwrap();
    let decoded: T = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, value);
}

#[test]
fn optional_none_fields_are_omitted_on_serialization() {
    let bot = serde_json::to_value(BotDefinition::default()).unwrap();
    for key in [
        "is_main",
        "private",
        "section_id",
        "pinned",
        "pin_order",
        "color",
        "part_cutoff",
        "model_blocked",
    ] {
        assert!(bot.get(key).is_none(), "BotDefinition should omit {key}");
    }
    let room = serde_json::to_value(BotRoom::default()).unwrap();
    for key in [
        "notice",
        "mode",
        "workspace",
        "approval_mode",
        "section_id",
        "pinned",
        "pin_order",
        "todos",
        "board_tasks",
        "goal",
        "past_goals",
        "idle_paused",
        "idle_pause_reason",
        "part_cutoffs",
    ] {
        assert!(room.get(key).is_none(), "BotRoom should omit {key}");
    }
    let env = serde_json::to_value(BotEnvelope::default()).unwrap();
    assert!(env.get("room_mode").is_none());
    let mem = serde_json::to_value(BotMemory::default()).unwrap();
    for key in ["scope", "scope_id", "topic", "author"] {
        assert!(mem.get(key).is_none(), "BotMemory should omit {key}");
    }
    let snap = serde_json::to_value(BotSnapshot::default()).unwrap();
    for key in [
        "sections",
        "inbox",
        "unread_by_conversation",
        "missions",
        "private_archives",
        "side_chat_counts",
    ] {
        assert!(snap.get(key).is_none(), "BotSnapshot should omit {key}");
    }
    let section = serde_json::to_value(BotSection::default()).unwrap();
    assert!(section.get("color").is_none());
    let todo = serde_json::to_value(BotGroupTodo::default()).unwrap();
    assert!(todo.get("done_by").is_none() && todo.get("done_at").is_none());
    let journal = serde_json::to_value(BotMemoryJournalEntry::default()).unwrap();
    assert!(journal.get("before").is_none() && journal.get("after").is_none());
    let side_turn = serde_json::to_value(BotSideTurn::default()).unwrap();
    assert!(
        side_turn.get("answer").is_none()
            && side_turn.get("error").is_none()
            && side_turn.get("completed_at").is_none()
    );
}

#[test]
fn new_dto_structs_roundtrip_with_populated_fields() {
    assert_roundtrip(BotSectionCommand {
        action: BotSectionAction::Reorder,
        section_ids: Some(vec!["sec-1".into(), "sec-2".into()]),
        ..Default::default()
    });
    assert_roundtrip(BotBatchModelRequest {
        bot_ids: vec!["b1".into(), "b2".into()],
        provider: "anthropic".into(),
        model: "claude-sonnet".into(),
        reasoning: Some("medium".into()),
    });
    assert_roundtrip(BotBatchModelResult {
        updated: 1,
        failed: 1,
        results: vec![
            BotBatchModelItemResult {
                bot_id: "b1".into(),
                ok: true,
                error: None,
            },
            BotBatchModelItemResult {
                bot_id: "b2".into(),
                ok: false,
                error: Some("not found".into()),
            },
        ],
    });
    assert_roundtrip(BotGroupTodoCommand {
        room_id: "r1".into(),
        action: "check".into(),
        todo_id: Some("td1".into()),
        text: None,
        done: Some(true),
    });
    assert_roundtrip(BotBoardTaskCommand {
        room_id: "r1".into(),
        action: "note".into(),
        task_id: Some("bt1".into()),
        note: Some("Please verify edge case".into()),
        ..Default::default()
    });
    assert_roundtrip(BotGroupGoalCommand {
        room_id: "r1".into(),
        action: "pass".into(),
        evidence: Some("tests passed".into()),
        ..Default::default()
    });
    assert_roundtrip(BotRoomStopCommand {
        room_id: "r1".into(),
        member_id: Some("b1".into()),
    });
    assert_roundtrip(BotMemoryJournalEntry {
        id: "mj1".into(),
        seq: 7,
        scope: BotMemoryScope::Group,
        scope_id: "r1".into(),
        op: BotMemoryJournalOp::Edit,
        memory_id: "m1".into(),
        before: Some("old".into()),
        after: Some("new".into()),
        actor: "bot:b1".into(),
        created_at: 1_700_000_000,
        undone: false,
    });
    let mem_ctrl = serde_json::to_value(BotMemoryControl::default()).unwrap();
    for key in ["text", "scope", "scope_id", "topic"] {
        assert!(
            mem_ctrl.get(key).is_none(),
            "BotMemoryControl should omit {key}"
        );
    }
    assert_roundtrip(BotMemoryControl {
        bot_id: "b1".into(),
        id: "m1".into(),
        version: 2,
        action: BotMemoryAction::Edit,
        text: Some("updated".into()),
        scope: Some(BotMemoryScope::Group),
        scope_id: Some("r1".into()),
        topic: Some("ops".into()),
    });
    assert_roundtrip(BotMemoryUndoCommand {
        entry_id: "mj1".into(),
        scope: Some(BotMemoryScope::Group),
        scope_id: Some("r1".into()),
    });
    assert_roundtrip(BotSideChat {
        id: "sc1".into(),
        bot_id: "b1".into(),
        title: "Quick check".into(),
        turns: vec![BotSideTurn {
            id: "st1".into(),
            question: "Status?".into(),
            answer: Some("All green".into()),
            status: BotSideTurnStatus::Done,
            error: None,
            created_at: 100,
            completed_at: Some(105),
        }],
        created_at: 100,
        updated_at: 105,
    });
    assert_roundtrip(BotSideAskRequest {
        bot_id: "b1".into(),
        chat_id: Some("sc1".into()),
        question: "Why?".into(),
    });
    assert_roundtrip(BotSearchResult {
        message_id: "msg1".into(),
        conversation_id: "bot:b1".into(),
        task_id: "t1".into(),
        seq: 11,
        from: "bot:b1".into(),
        snippet: "matched text".into(),
        created_at: 1_700_000_000,
    });
    assert_roundtrip(BotUsageReport {
        range: BotUsageRange::Days7,
        from_ms: 1_000,
        to_ms: 2_000,
        input_tokens: 1_200,
        output_tokens: 800,
        total_tokens: 2_000,
        calls: 2,
        buckets: vec![BotUsageBucket {
            label: "2026-12-22".into(),
            start_ms: 1_000,
            input_tokens: 1_200,
            output_tokens: 800,
            total_tokens: 2_000,
            calls: 2,
            by_bot: BTreeMap::from([("b1".into(), 2_000)]),
            by_model: BTreeMap::from([("anthropic/claude".into(), 2_000)]),
        }],
        by_bot: vec![BotUsageBreakdown {
            key: "b1".into(),
            label: "Chief".into(),
            provider: None,
            input_tokens: 1_200,
            output_tokens: 800,
            total_tokens: 2_000,
            calls: 2,
        }],
        by_model: vec![BotUsageBreakdown {
            key: "anthropic/claude".into(),
            label: "claude".into(),
            provider: Some("anthropic".into()),
            input_tokens: 1_200,
            output_tokens: 800,
            total_tokens: 2_000,
            calls: 2,
        }],
        by_kind: vec![],
    });
}
