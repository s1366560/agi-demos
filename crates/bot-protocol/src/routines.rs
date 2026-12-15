//! Personal routines. The server computes every occurrence, including the interval anchor.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotSchedule {
    Once {
        date: String,
        time: String,
        time_zone: String,
    },
    Interval {
        minutes: u32,
    },
    Daily {
        time: String,
        time_zone: String,
    },
    Weekly {
        weekdays: Vec<u8>,
        time: String,
        time_zone: String,
    },
    Monthly {
        day: u8,
        time: String,
        time_zone: String,
    },
    Cron {
        expression: String,
        time_zone: String,
    },
}

impl Default for BotSchedule {
    fn default() -> Self {
        Self::Daily {
            time: "09:00".into(),
            time_zone: "UTC".into(),
        }
    }
}

dto!(BotRoutine {
    pub id: String, pub version: u32, pub conversation_id: String,
    pub name: String, pub objective: String, pub schedule: BotSchedule,
    pub report: bool, pub enabled: bool,
    #[ts(type="number | null")] pub next_run_at: Option<i64>,
    pub exhausted: bool,
    pub last_error: String,
});

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(rename_all = "snake_case")]
pub enum BotRoutineAction {
    Pause,
    Resume,
    Run,
    Remove,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub struct BotRoutineControl {
    pub id: String,
    pub version: u32,
    pub action: BotRoutineAction,
}
