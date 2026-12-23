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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotMemoryAction {
    #[default]
    Confirm,
    Add,
    Edit,
    Delete,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotMemoryScope {
    #[default]
    Bot,
    Group,
    Team,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotMemoryJournalOp {
    #[default]
    Add,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<BotMemoryScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub author: Option<String>,
});

// A historical write receipt contains no private memory content.
dto!(BotMemoryReceipt {
    pub id: String, pub version: u32, pub status: BotMemoryStatus,
});

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub struct BotMemoryControl {
    #[serde(default)]
    pub bot_id: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub version: u32,
    pub action: BotMemoryAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<BotMemoryScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub topic: Option<String>,
}

dto!(BotMemoryJournalEntry {
    pub id: String,
    #[ts(type = "number")]
    pub seq: i64,
    pub scope: BotMemoryScope,
    pub scope_id: String,
    pub op: BotMemoryJournalOp,
    pub memory_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub before: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub after: Option<String>,
    pub actor: String,
    #[ts(type = "number")]
    pub created_at: i64,
    pub undone: bool,
});

dto!(BotMemoryUndoCommand {
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope: Option<BotMemoryScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub scope_id: Option<String>,
});
