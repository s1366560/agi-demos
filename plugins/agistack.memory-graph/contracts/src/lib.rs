//! Public agistack.memory-graph contracts.
use serde::{Deserialize, Serialize};

pub const TOPIC_AGENT_SESSION_DISTILL: &str = "agent.session.distill";

#[cfg(feature = "core-conversions")]
mod conversions;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct MemoryItemDto {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CreateMemoryRequest {
    #[serde(default)]
    pub project_id: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct GraphNodeDto {
    pub uuid: String,
    pub name: String,
    pub entity_type: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct GraphEdgeDto {
    pub uuid: String,
    pub source_uuid: String,
    pub target_uuid: String,
    pub relation_type: String,
    pub fact: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct GraphSliceDto {
    pub project_id: String,
    pub nodes: Vec<GraphNodeDto>,
    pub edges: Vec<GraphEdgeDto>,
}
