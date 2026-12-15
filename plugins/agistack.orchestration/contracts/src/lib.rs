//! Public agistack.orchestration contracts.
use serde::{Deserialize, Serialize};

pub const TOPIC_SCHEDULE_FIRED: &str = "schedule.fired";

#[cfg(feature = "core-conversions")]
mod conversions;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ScheduleDto {
    pub id: String,
    pub title: String,
    pub kind: String,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub next_fire_at_ms: Option<i64>,
    pub active: bool,
}

#[cfg(feature = "services")]
mod services;
#[cfg(feature = "services")]
pub use services::*;
