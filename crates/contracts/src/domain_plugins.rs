//! Domain plugin DTOs: memory, graph, schedules, MCP, plan/todo, deliverables,
//! skills/rules/workflows, telemetry, audit, and runtime capabilities.

pub use agistack_observability_contracts::{AuditEntryDto, TelemetrySummaryDto};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

fn default_true() -> bool {
    true
}

fn default_execd_name() -> String {
    "execd".to_string()
}

fn default_local_mode() -> String {
    "local".to_string()
}

fn default_dot() -> String {
    ".".to_string()
}

fn default_stdio() -> String {
    "stdio".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct MemoryItemDto {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub content: String,
    pub tags: Vec<String>,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateMemoryRequest {
    #[serde(default)]
    pub project_id: String,
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct GraphNodeDto {
    pub uuid: String,
    pub name: String,
    pub entity_type: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct GraphEdgeDto {
    pub uuid: String,
    pub source_uuid: String,
    pub target_uuid: String,
    pub relation_type: String,
    pub fact: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct GraphSliceDto {
    pub project_id: String,
    pub nodes: Vec<GraphNodeDto>,
    pub edges: Vec<GraphEdgeDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ScheduleDto {
    pub id: String,
    pub title: String,
    pub kind: String,
    #[ts(type = "number | null")]
    pub next_fire_at_ms: Option<i64>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SettingsNamespaceDto {
    pub namespace: String,
    pub title: String,
    pub description: String,
    #[ts(type = "Record<string, unknown>")]
    pub json_schema: Value,
    #[ts(type = "Record<string, unknown>")]
    pub current_value: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct McpServerSummaryDto {
    pub name: String,
    pub transport: String,
    pub enabled: bool,
    #[ts(type = "number")]
    pub call_timeout_ms: u64,
    pub tool_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AddMcpServerRequest {
    pub name: String,
    /// `"stdio" | "http" | "ws"`
    #[serde(default = "default_stdio")]
    pub transport: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub bearer_token: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub call_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ConnectExecdRequest {
    #[serde(default = "default_execd_name")]
    pub name: String,
    /// `"local" | "docker" | "ssh"`
    #[serde(default = "default_local_mode")]
    pub mode: String,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default = "default_dot")]
    pub workspace_root: String,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub call_timeout_ms: Option<u64>,
}

pub use agistack_plan_todo_contracts::{
    ApprovePlanRequest, ExecutionModeDto, PlanDocumentDto, TodoItemDto,
};

pub use agistack_deliverables_contracts::DeliverableDto;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SkillSummaryDto {
    pub name: String,
    pub description: String,
    pub source_scope: String,
    pub enabled: bool,
    pub allowed_tools: Vec<String>,
    pub resources: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ToggleSkillRequest {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for ToggleSkillRequest {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ProjectRuleDto {
    pub name: String,
    pub path: String,
    pub byte_len: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkflowSummaryDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub step_count: usize,
    #[ts(type = "Array<Record<string, unknown>>")]
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RegisterWorkflowRequest {
    pub id: String,
    pub name: String,
    pub description: String,
    #[ts(type = "Array<Record<string, unknown>>")]
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RunWorkflowRequest {
    #[serde(default)]
    #[ts(optional)]
    pub session_id: Option<String>,
}

/// Step execution summary inlined into [`WorkflowRunDto`] (intentionally NOT exported
/// as a standalone `.ts` file so `WorkflowStepOutcomeDto.ts` is never generated).
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkflowStepOutcome {
    pub step_id: String,
    pub kind: String,
    pub status: String,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkflowRunDto {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    #[ts(inline)]
    pub steps: Vec<WorkflowStepOutcome>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct DistillSessionResponse {
    pub session_id: String,
    pub memories_saved: usize,
    pub graph_edges_upserted: usize,
    pub skipped: bool,
    pub rationale: String,
    #[ts(type = "number")]
    pub latency_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct CapabilitiesStatusDto {
    pub lsp_active: bool,
    pub lsp_language: Option<String>,
    pub lsp_command: Option<String>,
    pub detected_languages: Vec<String>,
    pub docker_available: bool,
    pub sandbox_backend: String,
    pub browser_mounted: bool,
    pub cua_mounted: bool,
    pub vector_index_enabled: bool,
    pub dynamic_providers: Vec<String>,
}
