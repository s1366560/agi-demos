//! Public event requests to the Agent runtime and their response data.

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TOPIC_AGENT_AUDIT_LIST: &str = "agent.audit.list";
pub const TOPIC_AGENT_TELEMETRY_SUMMARY: &str = "agent.telemetry.summary";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct TelemetrySummaryDto {
    pub total_sessions: usize,
    #[cfg_attr(test, ts(type = "number"))]
    pub total_turns: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub prompt_tokens: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub completion_tokens: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub cached_tokens: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub cache_write_tokens: u64,
    pub kv_cache_hit_rate: f64,
    pub audit_events_count: usize,
    pub dynamic_providers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct AuditEntryDto {
    pub id: String,
    pub kind: String,
    pub session_id: Option<String>,
    pub agent_id: String,
    pub tool_name: String,
    pub verdict: String,
    pub rationale: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub latency_ms: u64,
    #[cfg_attr(test, ts(type = "Record<string, unknown>"))]
    pub payload: Value,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ObservabilityRefreshDto {
    pub version: String,
    pub source_instance: Option<String>,
    pub summary: Option<TelemetrySummaryDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub average_turns_per_session: Option<f64>,
    pub audit: Vec<AuditEntryDto>,
    pub failed_stage: Option<String>,
}
