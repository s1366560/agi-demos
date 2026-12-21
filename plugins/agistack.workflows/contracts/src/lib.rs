//! Public agistack.workflows contracts.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TOPIC_WORKFLOWS_MOUNT_DIR: &str = "workflows.mount_dir";
pub const TOPIC_WORKFLOWS_UNMOUNT_DIR: &str = "workflows.unmount_dir";

mod definition;
pub use definition::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkflowSummaryDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub step_count: usize,
    #[cfg_attr(test, ts(type = "Array<Record<string, unknown>>"))]
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct RegisterWorkflowRequest {
    pub id: String,
    pub name: String,
    pub description: String,
    #[cfg_attr(test, ts(type = "Array<Record<string, unknown>>"))]
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
#[serde(deny_unknown_fields)]
pub struct RunWorkflowRequest {
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub session_id: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional, type = "Record<string, unknown>"))]
    pub input: Option<std::collections::BTreeMap<String, Value>>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub decision: Option<WorkflowDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub resume_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub intervention: Option<WorkflowIntervention>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
#[serde(deny_unknown_fields)]
pub struct WorkflowDecision {
    pub run_id: String,
    pub approval_call_id: String,
    pub approve: bool,
}

/// Step execution summary inlined into [`WorkflowRunDto`] (intentionally NOT exported
/// as a standalone `.ts` file so `WorkflowStepOutcomeDto.ts` is never generated).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct WorkflowStepOutcome {
    pub step_id: String,
    pub kind: String,
    pub status: String,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkflowRunDto {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    #[cfg_attr(test, ts(inline))]
    pub steps: Vec<WorkflowStepOutcome>,
}

#[cfg(feature = "services")]
mod services;
#[cfg(feature = "services")]
pub use services::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
#[serde(deny_unknown_fields)]
pub struct WorkflowIntervention {
    pub operation_id: String,
    #[cfg_attr(test, ts(type = "Record<string, unknown>"))]
    pub supervision: Value,
}

/// Projection of the original Agent operation in a suspended workflow step.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkflowAgentStep {
    pub operation_id: String,
    pub status: String,
    pub code: Option<String>,
    #[cfg_attr(test, ts(type = "number | null"))]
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
    pub actions: Vec<String>,
}

/// Reauthorize a run by ID before opening any output or decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct WorkflowIssueDto {
    pub run_id: String,
    pub status: String,
}
