//! Typed definitions and scoped persistence for a workflow runner.
use super::{WorkflowDefinition, WorkflowStepOutcome};
use agistack_core::ports::CoreResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunResult {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    pub steps: Vec<WorkflowStepOutcome>,
    // Private persistence fields must never be included in the HTTP result.
    #[serde(skip)]
    pub checkpoint: Option<WorkflowCheckpoint>,
}

/// These values originate in the authorized run, never in an approval request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowCheckpoint {
    pub artifact: String,
    pub definition: WorkflowDefinition,
    pub input: std::collections::BTreeMap<String, serde_json::Value>,
    pub definition_digest: String,
    pub resolved_digest: String,
    pub binding: String,
    pub progress_digest: String,
}

impl WorkflowRunResult {
    pub fn encode_steps(&self) -> serde_json::Result<String> {
        match &self.checkpoint {
            Some(checkpoint) => serde_json::to_string(&serde_json::json!({
                "checkpoint":checkpoint, "steps": self.steps,
            })),
            None => serde_json::to_string(&self.steps),
        }
    }

    pub fn decode_steps(
        raw: &str,
    ) -> serde_json::Result<(Vec<WorkflowStepOutcome>, Option<WorkflowCheckpoint>)> {
        #[derive(Deserialize)]
        struct Stored {
            steps: Vec<WorkflowStepOutcome>,
            checkpoint: WorkflowCheckpoint,
        }
        if raw.trim_start().starts_with('[') {
            Ok((serde_json::from_str(raw)?, None))
        } else {
            let stored: Stored = serde_json::from_str(raw)?;
            Ok((stored.steps, Some(stored.checkpoint)))
        }
    }
}

/// Execution callback decoupling `WorkflowService` from concrete `HarnessRuntime`.
#[async_trait]
pub trait WorkflowExecutorPort: Send + Sync {
    async fn policy(
        &self,
        _artifact: &str,
        _operation: &str,
        _input: serde_json::Value,
    ) -> CoreResult<serde_json::Value> {
        Err(agistack_core::ports::CoreError::Storage(
            "workflow policy unavailable".into(),
        ))
    }

    fn tracks_operations(&self) -> bool {
        false
    }
    fn intervention(&self) -> Option<&super::WorkflowIntervention> {
        None
    }
    async fn agent_operation(&self, _command: serde_json::Value) -> CoreResult<serde_json::Value> {
        Err(agistack_core::ports::CoreError::Storage(
            "workflow journal unavailable".into(),
        ))
    }

    async fn run_agent_prompt(
        &self,
        session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
    ) -> CoreResult<String>;

    async fn run_ptc_script(
        &self,
        session_id: &str,
        program_id: &str,
        source: &str,
        allowed_tools: &[String],
    ) -> CoreResult<String>;

    fn request_gate_approval(&self, session_id: &str, gate_id: &str, prompt: &str) -> String;
}

pub trait WorkflowStore: Send + Sync {
    fn save_workflow(&self, def: &WorkflowDefinition) -> CoreResult<()>;
    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>>;

    fn running_workflow_ids(&self) -> CoreResult<Vec<String>>;
    fn claim_workflow_run(&self, id: &str) -> CoreResult<Option<Box<dyn Send + Sync>>>;
    fn workflow_policy_in_use(&self, artifact: &str) -> CoreResult<bool>;
    fn advance_workflow_run(
        &self,
        expected: &WorkflowRunResult,
        next: &WorkflowRunResult,
    ) -> CoreResult<bool>;
    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()>;
    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>>;
    /// Visit all current checkpoints in one session without the history list limit.
    fn visit_session_workflow_runs(
        &self,
        session_id: &str,
        visit: &mut dyn FnMut(WorkflowRunResult) -> CoreResult<()>,
    ) -> CoreResult<()>;
    /// Load the current checkpoint, or the exact reply to a particular approval.
    fn load_workflow_run(
        &self,
        run_id: &str,
        approval_call_id: Option<&str>,
    ) -> CoreResult<Option<WorkflowRunResult>>;

    /// Atomically transition the expected checkpoint and its approval receipt.
    /// Only the winning caller may execute a newly claimed continuation.
    fn compare_and_set_workflow_run(
        &self,
        expected: &WorkflowRunResult,
        next: &WorkflowRunResult,
        approval_call_id: &str,
    ) -> CoreResult<bool>;
}
