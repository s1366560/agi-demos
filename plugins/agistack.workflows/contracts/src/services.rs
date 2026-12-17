//! Typed definitions and scoped persistence for a workflow runner.
use super::WorkflowStepOutcome;
use agistack_core::ports::CoreResult;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkflowStep {
    #[serde(alias = "agent")]
    AgentPrompt {
        id: String,
        prompt: String,
        #[serde(default)]
        preset_id: Option<String>,
    },
    #[serde(alias = "ptc")]
    PtcScript {
        id: String,
        source: String,
        #[serde(default)]
        allowed_tools: Vec<String>,
    },
    Parallel {
        id: String,
        #[serde(alias = "steps")]
        branches: Vec<WorkflowStep>,
    },
    ApprovalGate {
        id: String,
        prompt: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<WorkflowStep>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRunResult {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    pub steps: Vec<WorkflowStepOutcome>,
}

/// Execution callback decoupling `WorkflowService` from concrete `HarnessRuntime`.
#[async_trait]
pub trait WorkflowExecutorPort: Send + Sync {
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

    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()>;
    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>>;
}
