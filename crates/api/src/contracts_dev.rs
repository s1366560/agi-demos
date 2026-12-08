//! Phase 2 & Phase 3 `ts-rs` API contracts (Plan Mode, Todos, Skills,
//! Workspace Diff/Revert, Deliverables, Local Attachments, Cross-Session Search,
//! Session Lineage, Unified `agistack-execd` Mounts, Git Worktrees, PTY Terminals,
//! and Declarative Workflows).

use agistack_harness::{
    AttachmentMeta, DeliverableItem, ExecutionMode, PlanDocument, SessionLineage, SessionSearchHit,
    SkillSummary, TerminalSessionInfo, TodoItem, WorkflowDefinition, WorkflowRunResult,
    WorkflowStepOutcome, WorkspaceChangeEntry, WorktreeInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ExecutionModeDto {
    /// `"execute" | "plan"`
    pub mode: String,
}

impl From<ExecutionMode> for ExecutionModeDto {
    fn from(m: ExecutionMode) -> Self {
        Self {
            mode: m.as_str().to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct PlanDocumentDto {
    pub session_id: String,
    pub version: u32,
    pub title: String,
    pub content_markdown: String,
    /// `"draft" | "pending_approval" | "approved" | "rejected"`
    pub status: String,
    #[ts(type = "number")]
    pub updated_at_ms: i64,
}

impl From<PlanDocument> for PlanDocumentDto {
    fn from(p: PlanDocument) -> Self {
        Self {
            session_id: p.session_id,
            version: p.version,
            title: p.title,
            content_markdown: p.content_markdown,
            status: p.status.as_str().to_string(),
            updated_at_ms: p.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ApprovePlanRequest {
    pub approve: bool,
    #[serde(default)]
    pub feedback: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TodoItemDto {
    pub id: String,
    pub content: String,
    /// `"pending" | "in_progress" | "completed"`
    pub status: String,
}

impl From<TodoItem> for TodoItemDto {
    fn from(t: TodoItem) -> Self {
        Self {
            id: t.id,
            content: t.content,
            status: t.status.as_str().to_string(),
        }
    }
}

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

impl From<SkillSummary> for SkillSummaryDto {
    fn from(s: SkillSummary) -> Self {
        Self {
            name: s.name,
            description: s.description,
            source_scope: s.source_scope,
            enabled: s.enabled,
            allowed_tools: s.allowed_tools,
            resources: s.resources,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ToggleSkillRequest {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceChangeDto {
    pub path: String,
    pub status: String,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub diff: String,
}

impl From<WorkspaceChangeEntry> for WorkspaceChangeDto {
    fn from(c: WorkspaceChangeEntry) -> Self {
        Self {
            path: c.path,
            status: c.status,
            added_lines: c.added_lines,
            removed_lines: c.removed_lines,
            diff: c.diff,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RevertFileRequest {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct DeliverableDto {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub kind: String,
    pub content: String,
    pub path: Option<String>,
    #[ts(type = "number")]
    pub created_at_ms: i64,
}

impl From<DeliverableItem> for DeliverableDto {
    fn from(d: DeliverableItem) -> Self {
        Self {
            id: d.id,
            session_id: d.session_id,
            title: d.title,
            kind: d.kind,
            content: d.content,
            path: d.path,
            created_at_ms: d.created_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct UploadAttachmentRequest {
    pub session_id: String,
    pub filename: String,
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct AttachmentMetaDto {
    pub id: String,
    pub session_id: String,
    pub filename: String,
    pub mime_type: String,
    #[ts(type = "number")]
    pub byte_size: u64,
    pub sha256: String,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    pub url: String,
}

impl From<AttachmentMeta> for AttachmentMetaDto {
    fn from(a: AttachmentMeta) -> Self {
        let url = format!("/api/v1/attachments/{}", a.id);
        Self {
            id: a.id,
            session_id: a.session_id,
            filename: a.filename,
            mime_type: a.mime_type,
            byte_size: a.byte_size,
            sha256: a.sha256,
            created_at_ms: a.created_at_ms,
            url,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SessionSearchHitDto {
    pub session_id: String,
    #[ts(type = "number")]
    pub seq: u64,
    pub snippet: String,
}

impl From<SessionSearchHit> for SessionSearchHitDto {
    fn from(h: SessionSearchHit) -> Self {
        Self {
            session_id: h.session_id,
            seq: h.seq,
            snippet: h.snippet,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SessionLineageDto {
    pub session_id: String,
    pub parent_session_id: Option<String>,
    #[ts(type = "number")]
    pub inherited_event_count: u64,
    pub ancestors: Vec<String>,
    pub children: Vec<String>,
}

impl From<SessionLineage> for SessionLineageDto {
    fn from(l: SessionLineage) -> Self {
        Self {
            session_id: l.session_id,
            parent_session_id: l.parent_session_id,
            inherited_event_count: l.inherited_event_count,
            ancestors: l.ancestors,
            children: l.children,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ConnectExecdRequest {
    pub name: String,
    /// `"local" | "docker" | "ssh"`
    pub mode: String,
    #[serde(default)]
    pub target: Option<String>,
    pub workspace_root: String,
    #[serde(default)]
    pub binary_path: Option<String>,
    #[serde(default)]
    #[ts(type = "number | null")]
    pub call_timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorktreeDto {
    pub path: String,
    pub head: String,
    pub branch: Option<String>,
    pub bare: bool,
}

impl From<WorktreeInfo> for WorktreeDto {
    fn from(w: WorktreeInfo) -> Self {
        Self {
            path: w.path,
            head: w.head,
            branch: w.branch,
            bare: w.bare,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateWorktreeRequest {
    pub branch: String,
    pub dir_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TerminalSessionDto {
    pub terminal_id: String,
    pub cwd: String,
    pub shell: String,
    pub cols: u16,
    pub rows: u16,
    #[ts(type = "number")]
    pub created_at_ms: i64,
    pub alive: bool,
}

impl From<TerminalSessionInfo> for TerminalSessionDto {
    fn from(t: TerminalSessionInfo) -> Self {
        Self {
            terminal_id: t.terminal_id,
            cwd: t.cwd,
            shell: t.shell,
            cols: t.cols,
            rows: t.rows,
            created_at_ms: t.created_at_ms,
            alive: t.alive,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct CreateTerminalRequest {
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalServerFrame {
    Output { data: String },
    Exit { message: String },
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

impl From<WorkflowDefinition> for WorkflowSummaryDto {
    fn from(w: WorkflowDefinition) -> Self {
        let step_count = w.steps.len();
        let steps = w
            .steps
            .into_iter()
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect();
        Self {
            id: w.id,
            name: w.name,
            description: w.description,
            step_count,
            steps,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RegisterWorkflowRequest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[ts(type = "Array<Record<string, unknown>>")]
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkflowStepOutcomeDto {
    pub step_id: String,
    pub kind: String,
    pub status: String,
    pub output: String,
}

impl From<WorkflowStepOutcome> for WorkflowStepOutcomeDto {
    fn from(o: WorkflowStepOutcome) -> Self {
        Self {
            step_id: o.step_id,
            kind: o.kind,
            status: o.status,
            output: o.output,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkflowRunDto {
    pub run_id: String,
    pub workflow_id: String,
    pub session_id: String,
    pub status: String,
    pub steps: Vec<WorkflowStepOutcomeDto>,
}

impl From<WorkflowRunResult> for WorkflowRunDto {
    fn from(r: WorkflowRunResult) -> Self {
        Self {
            run_id: r.run_id,
            workflow_id: r.workflow_id,
            session_id: r.session_id,
            status: r.status,
            steps: r
                .steps
                .into_iter()
                .map(WorkflowStepOutcomeDto::from)
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RunWorkflowRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct SessionSummaryDto {
    pub session_id: String,
    pub title: Option<String>,
    pub parent_session_id: Option<String>,
    pub agent_preset: Option<String>,
    #[ts(type = "number")]
    pub updated_at_ms: u64,
}

impl From<agistack_core::agent::session::SessionHeader> for SessionSummaryDto {
    fn from(h: agistack_core::agent::session::SessionHeader) -> Self {
        Self {
            session_id: h.session_id,
            title: h.title,
            parent_session_id: h.parent_session_id,
            agent_preset: h.agent_preset,
            updated_at_ms: h.updated_at_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct RenameSessionRequest {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceFileEntryDto {
    pub path: String,
    pub is_dir: bool,
    #[ts(type = "number")]
    pub size_bytes: u64,
}

impl From<agistack_harness::WorkspaceFileEntry> for WorkspaceFileEntryDto {
    fn from(f: agistack_harness::WorkspaceFileEntry) -> Self {
        Self {
            path: f.path,
            is_dir: f.is_dir,
            size_bytes: f.size_bytes,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct ProjectRuleDto {
    pub name: String,
    pub path: String,
    pub byte_len: usize,
}

impl From<agistack_harness::ProjectRuleEntry> for ProjectRuleDto {
    fn from(r: agistack_harness::ProjectRuleEntry) -> Self {
        Self {
            name: r.name,
            path: r.path,
            byte_len: r.byte_len,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct WorkspaceReloadResponse {
    pub skills_count: usize,
    pub workflows_count: usize,
    pub rules_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TestLlmRequest {
    pub provider: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
pub struct TestLlmResponse {
    pub ok: bool,
    pub provider: String,
    pub model: String,
    #[ts(type = "number")]
    pub latency_ms: u64,
    pub message: String,
    pub available_models: Vec<String>,
}
