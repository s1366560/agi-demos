//! DTOs, request structs, and external provider trait for `SubagentTree` (ADR-0017).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::doom_loop::CostBudget;
use crate::agent::loop_driver::{LoopCancellation, SurfaceModelPort};
use crate::agent::session::{
    ContentBlock, EpochHeader, SessionLog, SessionSeq, SubagentCatalogEntry,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
use crate::ports::{Clock, CoreResult, ToolHost};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCapacity {
    pub running: usize,
    pub limit: usize,
}

#[async_trait]
pub trait SubagentProvider: Send + Sync {
    fn provider_name(&self) -> &str;

    async fn run_external(
        &self,
        child_session_id: &str,
        prompt: &[ContentBlock],
        capabilities: &SubagentCapabilities,
    ) -> CoreResult<(String, String)>;

    /// Cancellable external provider execution hook. Defaults to checking `cancel`
    /// before delegating to [`Self::run_external`].
    async fn run_external_cancellable(
        &self,
        child_session_id: &str,
        prompt: &[ContentBlock],
        capabilities: &SubagentCapabilities,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<(String, String)> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(crate::ports::CoreError::Cancelled(format!(
                "subagent '{child_session_id}' cancelled before external dispatch"
            )));
        }
        self.run_external(child_session_id, prompt, capabilities)
            .await
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentMode {
    Spawn,
    Fork,
    External,
}

impl SubagentMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spawn => "spawn",
            Self::Fork => "fork",
            Self::External => "external",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubagentStatus {
    Active,
    Idle,
    AwaitingHuman,
    Settled,
    Failed,
}

impl SubagentStatus {
    pub(super) fn can_execute(self) -> bool {
        matches!(self, Self::Active | Self::Idle)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentCapabilities {
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub max_steps: u32,
    #[serde(default)]
    pub writable_scopes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentActivationSpec {
    pub name: String,
    pub label: String,
    pub mode: SubagentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary_seq: Option<SessionSeq>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_backend: Option<String>,
    #[serde(default)]
    pub capabilities: SubagentCapabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentSettledEvent {
    pub path: String,
    pub child_session_id: String,
    pub parent_path: String,
    pub summary: String,
    pub stop_reason: String,
    pub failed: bool,
}

impl SubagentSettledEvent {
    pub fn is_pause(reason: &str) -> bool {
        matches!(
            reason,
            "awaiting_human" | "awaitinghuman" | "SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED"
        )
    }

    pub fn waiting(&self) -> bool {
        Self::is_pause(&self.stop_reason)
    }

    /// A waiting child has no success/failure bit or final summary to consume.
    pub fn tool_result(&self) -> serde_json::Value {
        if self.waiting() {
            serde_json::json!({
                "status":"awaiting_human", "path":self.path, "parent_path":self.parent_path,
                "child_session_id":self.child_session_id,"operation_id":self.child_session_id,
                "stop_reason":self.stop_reason,
            })
        } else {
            serde_json::json!(self)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubagentRecordSummary {
    pub path: String,
    pub child_session_id: String,
    pub parent_path: String,
    pub parent_session_id: String,
    pub label: String,
    pub mode: SubagentMode,
    pub status: SubagentStatus,
    pub depth: u32,
    pub inherited_event_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SubagentRecord {
    pub path: String,
    pub child_session_id: String,
    pub parent_path: String,
    pub parent_session_id: String,
    pub label: String,
    pub mode: SubagentMode,
    pub status: SubagentStatus,
    pub inherited_event_count: usize,
    pub preset_id: Option<String>,
    pub external_backend: Option<String>,
    pub capabilities: SubagentCapabilities,
    pub session: SessionLog,
    pub summary: Option<String>,
    pub stop_reason: Option<String>,
    pub cancellation: LoopCancellation,
}

impl SubagentRecord {
    pub fn to_catalog_entry(&self) -> SubagentCatalogEntry {
        SubagentCatalogEntry {
            child_session_id: self.child_session_id.clone(),
            parent_session_id: self.parent_session_id.clone(),
            name: self.path.clone(),
            mode: self.mode.as_str().to_string(),
            label: self.label.clone(),
        }
    }

    pub fn to_summary(&self) -> SubagentRecordSummary {
        let depth = self.path.split('/').count().saturating_sub(1) as u32;
        SubagentRecordSummary {
            path: self.path.clone(),
            child_session_id: self.child_session_id.clone(),
            parent_path: self.parent_path.clone(),
            parent_session_id: self.parent_session_id.clone(),
            label: self.label.clone(),
            mode: self.mode,
            status: self.status,
            depth,
            inherited_event_count: self.inherited_event_count,
            preset_id: self.preset_id.clone(),
            external_backend: self.external_backend.clone(),
            summary: self.summary.clone(),
            stop_reason: self.stop_reason.clone(),
        }
    }
}

/// Execution parameters for [`super::subagent::SubagentTree::execute_child_turn`].
pub struct ChildTurnRequest<'a> {
    pub caller_path: &'a str,
    pub target_path: &'a str,
    pub prompt: Vec<ContentBlock>,
    pub header: &'a EpochHeader,
    pub model: &'a dyn SurfaceModelPort,
    pub tools: &'a dyn ToolHost,
    pub pipeline: &'a ToolExecutionPipeline,
    pub base_tool_step: &'a ToolStep,
    pub spill: Option<&'a dyn SpillStorePort>,
    pub external_provider: Option<&'a dyn SubagentProvider>,
    pub clock: &'a dyn Clock,
    pub budget: CostBudget,
}

/// Settlement parameters for [`super::subagent::SubagentTree::settle`].
pub struct SubagentSettleRequest<'a> {
    pub target_path: &'a str,
    pub message_id: String,
    pub summary: String,
    pub stop_reason: String,
    pub failed: bool,
    pub timestamp_ms: u64,
}
