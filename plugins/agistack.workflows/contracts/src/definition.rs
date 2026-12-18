//! Shared workflow format, including the portable policy guest.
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
