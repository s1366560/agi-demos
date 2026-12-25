use agistack_bot_protocol::*;
use serde_json::{json, Value};

fn assert_wire<T>(value: T, expected: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    let serialized = serde_json::to_value(&value).unwrap();
    assert_eq!(serialized, Value::String(expected.to_string()));
    let parsed: T = serde_json::from_value(serialized).unwrap();
    assert_eq!(parsed, value);
}

#[test]
fn new_enums_use_snake_case_wire_representations() {
    for (v, s) in [
        (BotSectionAction::Create, "create"),
        (BotSectionAction::Rename, "rename"),
        (BotSectionAction::Recolor, "recolor"),
        (BotSectionAction::Collapse, "collapse"),
        (BotSectionAction::Reorder, "reorder"),
        (BotSectionAction::Dissolve, "dissolve"),
    ] {
        assert_wire(v, s);
    }
    for (v, s) in [
        (BotInboxGroup::Decide, "decide"),
        (BotInboxGroup::Fix, "fix"),
        (BotInboxGroup::Suggest, "suggest"),
    ] {
        assert_wire(v, s);
    }
    assert!(BotInboxGroup::Decide < BotInboxGroup::Fix);
    assert!(BotInboxGroup::Fix < BotInboxGroup::Suggest);

    for (v, s) in [
        (BotInboxKind::Approval, "approval"),
        (BotInboxKind::Question, "question"),
        (BotInboxKind::WorkspaceChoice, "workspace_choice"),
        (BotInboxKind::PolicyBlock, "policy_block"),
        (BotInboxKind::GoalWaiting, "goal_waiting"),
        (BotInboxKind::Failed, "failed"),
        (BotInboxKind::MissingModel, "missing_model"),
        (BotInboxKind::RoomPaused, "room_paused"),
        (BotInboxKind::MemoryProposal, "memory_proposal"),
        (BotInboxKind::Unknown, "unknown"),
    ] {
        assert_wire(v, s);
    }
    let future_kind: BotInboxKind = serde_json::from_value(json!("future_alert")).unwrap();
    assert_eq!(future_kind, BotInboxKind::Unknown);

    assert_wire(BotRoomMode::AdminFirst, "admin_first");
    assert_wire(BotRoomMode::Everyone, "everyone");
    assert_wire(BotRoomMessageKind::Visible, "visible");
    assert_wire(BotRoomMessageKind::Invite, "invite");
    assert_wire(BotRoomMessageKind::Call, "call");

    for (v, s) in [
        (BotBoardTaskStatus::Active, "active"),
        (BotBoardTaskStatus::Review, "review"),
        (BotBoardTaskStatus::Blocked, "blocked"),
        (BotBoardTaskStatus::Done, "done"),
        (BotBoardTaskStatus::Cancelled, "cancelled"),
    ] {
        assert_wire(v, s);
    }
    for (v, s) in [
        (BotGoalStatus::Drafting, "drafting"),
        (BotGoalStatus::Active, "active"),
        (BotGoalStatus::Paused, "paused"),
        (BotGoalStatus::Complete, "complete"),
        (BotGoalStatus::Stopped, "stopped"),
    ] {
        assert_wire(v, s);
    }
    assert_wire(BotGoalStageStatus::Pending, "pending");
    assert_wire(BotGoalStageStatus::Active, "active");
    assert_wire(BotGoalStageStatus::Passed, "passed");
    for (v, s) in [
        (BotGoalTaskStatus::Pending, "pending"),
        (BotGoalTaskStatus::Working, "working"),
        (BotGoalTaskStatus::Reported, "reported"),
        (BotGoalTaskStatus::Done, "done"),
    ] {
        assert_wire(v, s);
    }
    assert_wire(BotMemoryAction::Confirm, "confirm");
    assert_wire(BotMemoryAction::Add, "add");
    assert_wire(BotMemoryAction::Edit, "edit");
    assert_wire(BotMemoryAction::Delete, "delete");
    assert_wire(BotMemoryScope::Bot, "bot");
    assert_wire(BotMemoryScope::Group, "group");
    assert_wire(BotMemoryScope::Team, "team");
    assert_wire(BotMemoryJournalOp::Add, "add");
    assert_wire(BotMemoryJournalOp::Edit, "edit");
    assert_wire(BotMemoryJournalOp::Delete, "delete");
    for (v, s) in [
        (BotSideTurnStatus::Running, "running"),
        (BotSideTurnStatus::Done, "done"),
        (BotSideTurnStatus::Failed, "failed"),
        (BotSideTurnStatus::Cancelled, "cancelled"),
    ] {
        assert_wire(v, s);
    }
    for (v, s) in [
        (BotUsageKind::Turn, "turn"),
        (BotUsageKind::Observe, "observe"),
        (BotUsageKind::Side, "side"),
        (BotUsageKind::Suggest, "suggest"),
        (BotUsageKind::Intro, "intro"),
        (BotUsageKind::Routine, "routine"),
    ] {
        assert_wire(v, s);
    }
    for (v, s) in [
        (BotUsageRange::Hours24, "24h"),
        (BotUsageRange::Days7, "7d"),
        (BotUsageRange::Days30, "30d"),
        (BotUsageRange::Weeks12, "12w"),
        (BotUsageRange::Months12, "12m"),
    ] {
        assert_wire(v, s);
        assert_eq!(BotUsageRange::parse(s), Some(v));
        assert_eq!(v.as_str(), s);
    }
    assert_eq!(BotUsageRange::parse("invalid"), None);
}
