use agistack_bot_protocol::*;
use std::collections::BTreeMap;

#[test]
fn populated_snapshot_room_and_memory_roundtrip() {
    let snap = BotSnapshot {
        revision: 42,
        sections: Some(vec![BotSection {
            id: "s1".into(),
            name: "Engineering".into(),
            collapsed: false,
            color: Some("blue".into()),
            order: 0,
        }]),
        inbox: Some(BotInbox {
            count: 1,
            decide_count: 1,
            fix_count: 0,
            suggest_count: 0,
            items: vec![BotInboxItem {
                id: "approval:t1".into(),
                group: BotInboxGroup::Decide,
                kind: BotInboxKind::Approval,
                ref_id: "t1".into(),
                conversation_id: "bot:b1".into(),
                bot_id: Some("b1".into()),
                room_id: None,
                task_id: Some("t1".into()),
                title: "Approve write".into(),
                summary: "Write file".into(),
                created_at: 100,
            }],
        }),
        unread_by_conversation: Some(BTreeMap::from([("bot:b1".into(), 2)])),
        private_archives: Some(vec![BotPrivateArchive {
            bot_id: "p1".into(),
            bot_name: "Vault".into(),
            workspace: "/repo/secret".into(),
            archived_at: 100,
        }]),
        side_chat_counts: Some(BTreeMap::from([("b1".into(), 3)])),
        bots: vec![BotDefinition {
            id: "b1".into(),
            name: "Chief".into(),
            is_main: Some(true),
            private: Some(false),
            section_id: Some("s1".into()),
            pinned: Some(true),
            pin_order: Some(1),
            color: Some("blue".into()),
            part_cutoff: Some(15),
            model_blocked: Some("AUTH_ERROR".into()),
            ..Default::default()
        }],
        rooms: vec![BotRoom {
            id: "r1".into(),
            name: "Core".into(),
            host_id: "b1".into(),
            members: vec!["b1".into()],
            notice: Some("Ship cleanly".into()),
            mode: Some(BotRoomMode::AdminFirst),
            workspace: Some("/repo".into()),
            approval_mode: Some(BotApprovalMode::AskBeforeAction),
            section_id: Some("s1".into()),
            pinned: Some(true),
            pin_order: Some(2),
            todos: Some(vec![BotGroupTodo {
                id: "td1".into(),
                text: "Verify tests".into(),
                done: true,
                created_by: "user".into(),
                created_at: 100,
                done_by: Some("b1".into()),
                done_at: Some(200),
            }]),
            board_tasks: Some(vec![BotBoardTask {
                id: "bt1".into(),
                member_id: "b1".into(),
                objective: "Audit diffs".into(),
                status: BotBoardTaskStatus::Review,
                progress: "Almost done".into(),
                result: String::new(),
                user_note: Some("Check edge cases".into()),
                cancel_reason: None,
                created_at: 100,
                updated_at: 200,
            }]),
            goal: Some(BotGroupGoal {
                id: "g1".into(),
                title: "Release M1".into(),
                objective: "Land DTOs".into(),
                acceptance: "Tests pass".into(),
                constraints: vec!["Zero warnings".into()],
                status: BotGoalStatus::Active,
                waiting_user: false,
                current_stage: 0,
                stages: vec![BotGoalStage {
                    title: "Stage 1".into(),
                    acceptance: "Bindings clean".into(),
                    status: BotGoalStageStatus::Active,
                    evidence: None,
                    rework_note: None,
                    tasks: vec![BotGoalTask {
                        id: "gt1".into(),
                        member_id: "b1".into(),
                        title: "Add DTOs".into(),
                        status: BotGoalTaskStatus::Working,
                        report: None,
                    }],
                }],
                summary: None,
                evidence: None,
                origin_bot_id: Some("b1".into()),
                created_at: 100,
                updated_at: 200,
            }),
            past_goals: Some(vec![]),
            idle_paused: Some(false),
            idle_pause_reason: None,
            part_cutoffs: Some(BTreeMap::from([("b1".into(), 12)])),
            ..Default::default()
        }],
        messages: vec![BotEnvelope {
            room_mode: Some(BotRoomMessageKind::Call),
            ..Default::default()
        }],
        ..Default::default()
    };
    let parsed: BotSnapshot = serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
    assert_eq!(parsed, snap);

    let mem = BotMemory {
        id: "m1".into(),
        scope: Some(BotMemoryScope::Team),
        scope_id: Some("team".into()),
        topic: Some("style".into()),
        author: Some("bot:b1".into()),
        ..Default::default()
    };
    let parsed_mem: BotMemory =
        serde_json::from_str(&serde_json::to_string(&mem).unwrap()).unwrap();
    assert_eq!(parsed_mem, mem);
}
