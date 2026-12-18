use crate::BotState;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(rename_all = "snake_case")]
pub enum RequirementStatus {
    #[default]
    Active,
    Superseded,
    Satisfied,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(default)]
pub struct RequirementEntry {
    pub revision: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub source_message_id: Option<String>,
    pub text: String,
    pub status: RequirementStatus,
    #[ts(type = "number")]
    pub created_at: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(default)]
pub struct TrackedTaskNode {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent_task_id: Option<String>,
    pub target: String,
    pub objective: String,
    pub state: BotState,
    pub retry_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub last_heartbeat_ms: Option<i64>,
    pub side_effects_possible: bool,
    pub summary: String,
}

/// Durable conversation-scoped coordinator ledger pinned across turns and
/// context compaction so active goals, requirements, and child tasks are never lost.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(default)]
pub struct BotMissionLedger {
    pub conversation_id: String,
    pub revision: u32,
    pub active_goal: String,
    pub requirements: Vec<RequirementEntry>,
    pub active_tasks: Vec<TrackedTaskNode>,
    pub decisions: Vec<String>,
    #[ts(type = "number")]
    pub updated_at: i64,
}
