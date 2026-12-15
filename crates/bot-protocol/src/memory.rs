use super::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotMemorySource {
    #[default]
    Setting,
    Message,
    Proposal,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotMemoryStatus {
    #[default]
    Pending,
    Saved,
    Full,
    Invalid,
    Deleted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotMemoryAction {
    Confirm,
    Edit,
    Delete,
}

dto!(BotMemory {
    pub id: String, pub version: u32, pub conversation_id: String,
    pub source: BotMemorySource, pub state: BotMemoryStatus,
    #[ts(optional)] pub task_id: Option<String>,
    #[ts(optional)] pub message_id: Option<String>,
    pub text: String,
    #[ts(type = "number")] pub updated_at: i64,
});

// A historical write receipt contains no private memory content.
dto!(BotMemoryReceipt {
    pub id: String, pub version: u32, pub status: BotMemoryStatus,
});

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub struct BotMemoryControl {
    pub bot_id: String,
    pub id: String,
    pub version: u32,
    pub action: BotMemoryAction,
    #[ts(optional)]
    pub text: Option<String>,
}
