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

/// One delivery. An old notice can lack a verified operation binding.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ScheduleOccurrence {
    pub schedule_id: String,
    pub session_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub due_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub supervision_target: Option<std::collections::BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub supervision_restriction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub current_operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub reserved_supervision_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub actions: Option<Vec<String>>,
}

/// No job command, label or output enters the background check.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct JobIssueDto {
    pub job_id: String,
    pub session_id: String,
    pub status: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ScheduleDeliveryNoticeDto {
    pub schedule_id: String,
    pub session_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub due_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub failed: Option<bool>,
}
