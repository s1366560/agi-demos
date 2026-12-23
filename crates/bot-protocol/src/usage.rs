//! Token usage metering and analytics report DTOs.
use super::*;
use std::collections::BTreeMap;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotUsageKind {
    #[default]
    Turn,
    Observe,
    Side,
    Suggest,
    Intro,
    Routine,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotUsageRange {
    #[serde(rename = "24h")]
    Hours24,
    #[default]
    #[serde(rename = "7d")]
    Days7,
    #[serde(rename = "30d")]
    Days30,
    #[serde(rename = "12w")]
    Weeks12,
    #[serde(rename = "12m")]
    Months12,
}

impl BotUsageRange {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
            Self::Weeks12 => "12w",
            Self::Months12 => "12m",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "24h" => Some(Self::Hours24),
            "7d" => Some(Self::Days7),
            "30d" => Some(Self::Days30),
            "12w" => Some(Self::Weeks12),
            "12m" => Some(Self::Months12),
            _ => None,
        }
    }
}

dto!(BotUsageBucket {
    pub label: String,
    #[ts(type = "number")]
    pub start_ms: i64,
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub total_tokens: u64,
    pub calls: u32,
    #[ts(type = "Record<string, number>")]
    pub by_bot: BTreeMap<String, u64>,
    #[ts(type = "Record<string, number>")]
    pub by_model: BTreeMap<String, u64>,
});

dto!(BotUsageBreakdown {
    pub key: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider: Option<String>,
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub total_tokens: u64,
    pub calls: u32,
});

dto!(BotUsageReport {
    pub range: BotUsageRange,
    #[ts(type = "number")]
    pub from_ms: i64,
    #[ts(type = "number")]
    pub to_ms: i64,
    #[ts(type = "number")]
    pub input_tokens: u64,
    #[ts(type = "number")]
    pub output_tokens: u64,
    #[ts(type = "number")]
    pub total_tokens: u64,
    pub calls: u32,
    pub buckets: Vec<BotUsageBucket>,
    pub by_bot: Vec<BotUsageBreakdown>,
    pub by_model: Vec<BotUsageBreakdown>,
    pub by_kind: Vec<BotUsageBreakdown>,
});
