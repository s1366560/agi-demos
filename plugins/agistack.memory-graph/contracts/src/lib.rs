//! Public agistack.memory-graph contracts.
use serde::{Deserialize, Serialize};

pub const TOPIC_AGENT_SESSION_DISTILL: &str = "agent.session.distill";

#[cfg(feature = "core-conversions")]
mod conversions;
#[cfg(feature = "core-conversions")]
pub mod storage;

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

/// Distillation remains an audited model tool call. Only the prompt and
/// bounded input/output budgets are package-defined.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DistillPlan {
    pub instruction: String,
    pub skip_description: String,
    pub message_window: usize,
    pub max_tokens: u32,
}

impl Default for DistillPlan {
    fn default() -> Self {
        Self {
            instruction: "You are an Agent-First memory distiller. Inspect the session transcript and call `memory_save` for durable architectural decisions, preferences, or facts, and `graph_upsert` for structured entity relationships. If nothing merits long-term storage, call `skip_distillation` with your rationale.".into(),
            skip_description: "Explicitly declare that this transcript contains no durable facts worth saving to long-term memory.".into(),
            message_window:24,
            max_tokens:1024,
        }
    }
}

impl DistillPlan {
    pub fn valid(&self) -> bool {
        !self.instruction.trim().is_empty()
            && self.instruction.len() <= 8192
            && !self.skip_description.trim().is_empty()
            && self.skip_description.len() <= 1024
            && (1..=24).contains(&self.message_window)
            && (1..=1024).contains(&self.max_tokens)
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum MemoryIndexStatus {
    Indexed,
    Disabled,
    EmbeddingFailed,
    IndexFailed,
    Superseded,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct MemoryWriteDto {
    #[serde(flatten)]
    pub item: MemoryItemDto,
    pub indexed_vector: bool,
    pub index_status: MemoryIndexStatus,
}
