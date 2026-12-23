//! Read-only side chat and full-text chat search DTOs.
use super::*;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotSideTurnStatus {
    #[default]
    Running,
    Done,
    Failed,
    Cancelled,
}

dto!(BotSideTurn {
    pub id: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub answer: Option<String>,
    pub status: BotSideTurnStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub error: Option<String>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub completed_at: Option<i64>,
});

dto!(BotSideChat {
    pub id: String,
    pub bot_id: String,
    pub title: String,
    pub turns: Vec<BotSideTurn>,
    #[ts(type = "number")]
    pub created_at: i64,
    #[ts(type = "number")]
    pub updated_at: i64,
});

dto!(BotSideAskRequest {
    pub bot_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub chat_id: Option<String>,
    pub question: String,
});

dto!(BotSearchResult {
    pub message_id: String,
    pub conversation_id: String,
    pub task_id: String,
    #[ts(type = "number")]
    pub seq: i64,
    pub from: String,
    pub snippet: String,
    #[ts(type = "number")]
    pub created_at: i64,
});
