//! Public wire data, persisted records and event topics for plans and todos.
use serde::{Deserialize, Serialize};

pub const TOPIC_PLAN_APPROVED: &str = "plan.approved";
pub const TOPIC_PLAN_UPDATED: &str = "plan.updated";
pub const TOPIC_PLAN_MODE_GET: &str = "plan.mode.get";
pub const TOPIC_PLAN_MODE_SET: &str = "plan.mode.set";
pub const TOPIC_PLAN_GET: &str = "plan.get";

pub const SUBMIT_PLAN_TOOL: &str = "submit_plan";
pub const TODO_WRITE_TOOL: &str = "todo_write";
pub const TODO_READ_TOOL: &str = "todo_read";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionMode {
    #[default]
    Execute,
    Plan,
}

impl ExecutionMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "execute" | "exec" => Some(Self::Execute),
            "plan" => Some(Self::Plan),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Execute => "execute",
            Self::Plan => "plan",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Draft,
    PendingApproval,
    Approved,
    Rejected,
}

impl PlanStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::PendingApproval => "pending_approval",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanDocument {
    pub session_id: String,
    pub version: u32,
    pub title: String,
    pub content_markdown: String,
    pub status: PlanStatus,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::InProgress => "in_progress",
            Self::Completed => "completed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedPlanState {
    pub session_id: String,
    pub mode: ExecutionMode,
    pub plan: Option<PlanDocument>,
    pub updated_at_ms: i64,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ExecutionModeDto {
    // `"execute" | "plan"`
    pub mode: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct PlanDocumentDto {
    pub session_id: String,
    pub version: u32,
    pub title: String,
    pub content_markdown: String,
    // `"draft" | "pending_approval" | "approved" | "rejected"`
    pub status: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct ApprovePlanRequest {
    #[serde(default = "default_true")]
    pub approve: bool,
    #[serde(default)]
    pub feedback: Option<String>,
}

impl Default for ApprovePlanRequest {
    fn default() -> Self {
        Self {
            approve: true,
            feedback: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct TodoItemDto {
    pub id: String,
    pub content: String,
    // `"pending" | "in_progress" | "completed"`
    pub status: String,
}
