use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotSteerStatus {
    Queued,
    Accepted,
    Rejected,
    #[default]
    #[serde(other)]
    Unknown,
}

dto!(BotSteerReceipt {
    pub steer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub revision: Option<u32>,
    pub status: BotSteerStatus,
});

/// Private adapter protocol. The UI sees only BotSteerReceipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSteer {
    pub steer_id: String,
    pub run_id: String,
    pub task_id: String,
    pub target: String,
    pub revision: Option<u32>,
    pub digest: String,
}
