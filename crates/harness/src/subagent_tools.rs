//! First-class interaction & multi-agent coordination tools:
//! - `ask_user`: structured HITL clarification prompt (suspends via `PermissionPresetPolicy` + `ApprovalBroker`)
//! - `spawn_subagent`: managed child agent (`spawn` | `fork` | `external`, blocking or non-blocking `wait: false`)
//! - `wait_subagent`, `list_subagents`, `cancel_subagent`: live subagent coordination & subtree cancellation
//! - `team_task_create`, `team_task_update`, `team_task_list`: CAS/DAG-validated `TeamTaskBoard` tools

use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::{
    SessionLog, SubagentCatalogEntry, TeamTaskSnapshot, TeamTaskStatus,
};
use agistack_core::agent::subagent::{SubagentMode, SubagentRecordSummary, SubagentSettledEvent};
use agistack_core::agent::team_task_board::TeamTaskBoard;
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::guards::ASK_USER_TOOL;

pub const SPAWN_SUBAGENT_TOOL: &str = "spawn_subagent";
pub const WAIT_SUBAGENT_TOOL: &str = "wait_subagent";
pub const LIST_SUBAGENTS_TOOL: &str = "list_subagents";
pub const CANCEL_SUBAGENT_TOOL: &str = "cancel_subagent";
pub const TEAM_TASK_CREATE_TOOL: &str = "team_task_create";
pub const TEAM_TASK_UPDATE_TOOL: &str = "team_task_update";
pub const TEAM_TASK_LIST_TOOL: &str = "team_task_list";

/// Outcome returned when `spawn_subagent` starts or completes a child subagent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentSpawnOutcome {
    pub child_session_id: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub status: String,
    pub preset_id: String,
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: String,
    pub final_text: Option<String>,
}

/// Structured spawn request passed into [`SubagentRunnerPort::spawn_child_with_spec`].
#[derive(Debug, Clone)]
pub struct SubagentSpawnRequest {
    pub parent_session_id: String,
    pub prompt: String,
    pub preset_id: Option<String>,
    pub role: Option<String>,
    pub mode: SubagentMode,
    pub external_backend: Option<String>,
    pub wait: bool,
    pub allowed_tools: Vec<String>,
    pub max_steps: u32,
    pub writable_scopes: Vec<String>,
    pub next_depth: u32,
    pub parent_cancel: Option<LoopCancellation>,
}

impl SubagentSpawnRequest {
    pub fn simple(
        parent_session_id: impl Into<String>,
        prompt: impl Into<String>,
        preset_id: Option<String>,
        next_depth: u32,
    ) -> Self {
        Self {
            parent_session_id: parent_session_id.into(),
            prompt: prompt.into(),
            preset_id,
            role: None,
            mode: SubagentMode::Fork,
            external_backend: None,
            wait: true,
            allowed_tools: Vec::new(),
            max_steps: 0,
            writable_scopes: Vec::new(),
            next_depth,
            parent_cancel: None,
        }
    }
}

/// Callback port executed by subagent tools without introducing cyclic `Arc` ownership.
#[async_trait]
pub trait SubagentRunnerPort: Send + Sync {
    async fn spawn_child(
        &self,
        parent_session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome>;

    async fn spawn_child_with_spec(
        &self,
        req: SubagentSpawnRequest,
    ) -> CoreResult<SubagentSpawnOutcome> {
        self.spawn_child(
            &req.parent_session_id,
            &req.prompt,
            req.preset_id.as_deref(),
            req.next_depth,
        )
        .await
    }

    async fn wait_child(
        &self,
        _parent_session_id: &str,
        _target: &str,
        _cancel: Option<&LoopCancellation>,
    ) -> CoreResult<SubagentSettledEvent> {
        Err(CoreError::Tool(
            "wait_subagent is not supported by this runner".into(),
        ))
    }

    async fn list_children(
        &self,
        _parent_session_id: &str,
    ) -> CoreResult<Vec<SubagentRecordSummary>> {
        Ok(Vec::new())
    }

    async fn cancel_child(
        &self,
        _parent_session_id: &str,
        _target: &str,
    ) -> CoreResult<Vec<String>> {
        Err(CoreError::Tool(
            "cancel_subagent is not supported by this runner".into(),
        ))
    }
}

/// Session-scoped interactive + multi-agent coordination tool host.
pub struct CoordinationTools {
    session_id: String,
    can_spawn: bool,
    current_depth: u32,
    max_spawn_depth: u32,
    spawner: Option<Arc<dyn SubagentRunnerPort>>,
    board: Arc<Mutex<TeamTaskBoard>>,
    pending_task_updates: Arc<Mutex<Vec<TeamTaskSnapshot>>>,
    pending_subagents: Arc<Mutex<Vec<SubagentCatalogEntry>>>,
}

impl CoordinationTools {
    pub fn new(
        session_id: impl Into<String>,
        session_snapshot: &SessionLog,
        can_spawn: bool,
        current_depth: u32,
        max_spawn_depth: u32,
        spawner: Option<Arc<dyn SubagentRunnerPort>>,
    ) -> Self {
        let board = TeamTaskBoard::from_authorized_session(session_snapshot).unwrap_or_default();
        Self {
            session_id: session_id.into(),
            can_spawn,
            current_depth,
            max_spawn_depth,
            spawner,
            board: Arc::new(Mutex::new(board)),
            pending_task_updates: Arc::new(Mutex::new(Vec::new())),
            pending_subagents: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn drain_task_updates(&self) -> Vec<TeamTaskSnapshot> {
        self.pending_task_updates
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    pub fn drain_subagents(&self) -> Vec<SubagentCatalogEntry> {
        self.pending_subagents
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }
}

fn parse_status(raw: &str) -> CoreResult<TeamTaskStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pending" => Ok(TeamTaskStatus::Pending),
        "in_progress" => Ok(TeamTaskStatus::InProgress),
        "completed" => Ok(TeamTaskStatus::Completed),
        "deleted" => Ok(TeamTaskStatus::Deleted),
        other => Err(CoreError::Tool(format!(
            "invalid team task status '{other}' (expected pending|in_progress|completed|deleted)"
        ))),
    }
}

fn parse_mode(raw: Option<&str>) -> CoreResult<SubagentMode> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("fork") => Ok(SubagentMode::Fork),
        Some("spawn") => Ok(SubagentMode::Spawn),
        Some("external") => Ok(SubagentMode::External),
        Some(other) => Err(CoreError::Tool(format!(
            "invalid subagent mode '{other}' (expected spawn|fork|external)"
        ))),
    }
}

fn default_wait_true() -> bool {
    true
}

#[async_trait]
impl ToolHost for CoordinationTools {
    fn list_tools(&self) -> Vec<String> {
        let mut out = vec![
            ASK_USER_TOOL.into(),
            TEAM_TASK_CREATE_TOOL.into(),
            TEAM_TASK_UPDATE_TOOL.into(),
            TEAM_TASK_LIST_TOOL.into(),
        ];
        if self.spawner.is_some() {
            out.push(LIST_SUBAGENTS_TOOL.into());
            out.push(WAIT_SUBAGENT_TOOL.into());
            out.push(CANCEL_SUBAGENT_TOOL.into());
            if self.can_spawn && self.current_depth < self.max_spawn_depth {
                out.push(SPAWN_SUBAGENT_TOOL.into());
            }
        }
        out
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            ASK_USER_TOOL => Some(ToolDefinition::new(
                ASK_USER_TOOL,
                "Pause the turn and ask the human user a structured clarifying question.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["question"],
                    "properties": {
                        "question": { "type": "string", "minLength": 1 },
                        "options": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            SPAWN_SUBAGENT_TOOL => Some(ToolDefinition::new(
                SPAWN_SUBAGENT_TOOL,
                "Spawn or zero-copy fork an isolated child subagent (optionally non-blocking with wait=false or via external_backend).",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["prompt"],
                    "properties": {
                        "prompt": { "type": "string", "minLength": 1 },
                        "preset_id": { "type": "string" },
                        "role": { "type": "string" },
                        "mode": { "type": "string", "enum": ["fork", "spawn", "external"] },
                        "external_backend": { "type": "string" },
                        "wait": { "type": "boolean" },
                        "allowed_tools": { "type": "array", "items": { "type": "string" } },
                        "max_steps": { "type": "integer", "minimum": 1 },
                        "writable_scopes": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            WAIT_SUBAGENT_TOOL => Some(ToolDefinition::new(
                WAIT_SUBAGENT_TOOL,
                "Wait for a background subagent (by slash path or child_session_id) to settle and return its summary.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["target"],
                    "properties": {
                        "target": { "type": "string", "minLength": 1 }
                    }
                }),
            )),
            LIST_SUBAGENTS_TOOL => Some(ToolDefinition::new(
                LIST_SUBAGENTS_TOOL,
                "List subagents in this session tree with status, slash path, mode, and depth.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            CANCEL_SUBAGENT_TOOL => Some(ToolDefinition::new(
                CANCEL_SUBAGENT_TOOL,
                "Cancel an active subagent and all of its descendants.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["target"],
                    "properties": {
                        "target": { "type": "string", "minLength": 1 }
                    }
                }),
            )),
            TEAM_TASK_CREATE_TOOL => Some(ToolDefinition::new(
                TEAM_TASK_CREATE_TOOL,
                "Create a new DAG-tracked team task in Pending state with optional dependencies and write scopes.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["subject"],
                    "properties": {
                        "id": { "type": "string" },
                        "subject": { "type": "string", "minLength": 1 },
                        "description": { "type": "string" },
                        "blocked_by": { "type": "array", "items": { "type": "string" } },
                        "write_scopes": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            TEAM_TASK_UPDATE_TOOL => Some(ToolDefinition::new(
                TEAM_TASK_UPDATE_TOOL,
                "Update an existing team task with optimistic CAS revision validation (pending -> in_progress -> completed).",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "expected_revision", "status"],
                    "properties": {
                        "id": { "type": "string", "minLength": 1 },
                        "expected_revision": { "type": "integer", "minimum": 1 },
                        "status": { "type": "string", "enum": ["pending", "in_progress", "completed", "deleted"] },
                        "owner_id": { "type": "string" },
                        "owner_name": { "type": "string" },
                        "description": { "type": "string" },
                        "blocked_by": { "type": "array", "items": { "type": "string" } },
                        "write_scopes": { "type": "array", "items": { "type": "string" } }
                    }
                }),
            )),
            TEAM_TASK_LIST_TOOL => Some(ToolDefinition::new(
                TEAM_TASK_LIST_TOOL,
                "List all visible team DAG tasks, readiness status, and write-scope overlap warnings.",
                json!({ "type": "object", "additionalProperties": false, "properties": {} }),
            )),
            _ => None,
        }
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        match name {
            TEAM_TASK_LIST_TOOL | LIST_SUBAGENTS_TOOL | WAIT_SUBAGENT_TOOL => {
                ToolRiskMetadata::read_only()
            }
            ASK_USER_TOOL
            | TEAM_TASK_CREATE_TOOL
            | TEAM_TASK_UPDATE_TOOL
            | CANCEL_SUBAGENT_TOOL => ToolRiskMetadata::safe_control(),
            SPAWN_SUBAGENT_TOOL => ToolRiskMetadata::workspace_write(),
            _ => ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.call_with_cancel("", tool, input_json, None)
            .await
            .map(|r| r.output_json)
    }

    async fn call_with_cancel(
        &self,
        _call_id: &str,
        tool: &str,
        input_json: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ToolResult> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(CoreError::Cancelled(format!(
                "TOOL_CANCELLED: '{tool}' cancelled before coordination dispatch"
            )));
        }
        let text = match tool {
            ASK_USER_TOOL => {
                return Err(CoreError::Tool(
                    "AWAITING_HUMAN: ask_user requires interactive human response".into(),
                ));
            }
            SPAWN_SUBAGENT_TOOL => {
                if !self.can_spawn || self.current_depth >= self.max_spawn_depth {
                    return Err(CoreError::Tool(format!(
                        "subagent spawning denied (can_spawn={}, depth={}/{})",
                        self.can_spawn, self.current_depth, self.max_spawn_depth
                    )));
                }
                let spawner = self
                    .spawner
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("subagent spawner unavailable".into()))?;
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    prompt: String,
                    #[serde(default)]
                    preset_id: Option<String>,
                    #[serde(default)]
                    role: Option<String>,
                    #[serde(default)]
                    mode: Option<String>,
                    #[serde(default)]
                    external_backend: Option<String>,
                    #[serde(default = "default_wait_true")]
                    wait: bool,
                    #[serde(default)]
                    allowed_tools: Vec<String>,
                    #[serde(default)]
                    max_steps: u32,
                    #[serde(default)]
                    writable_scopes: Vec<String>,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid spawn_subagent args: {e}")))?;
                let mode = if args
                    .external_backend
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    SubagentMode::External
                } else {
                    parse_mode(args.mode.as_deref())?
                };
                let role_label = args.role.clone().unwrap_or_else(|| "subagent".into());
                let outcome = spawner
                    .spawn_child_with_spec(SubagentSpawnRequest {
                        parent_session_id: self.session_id.clone(),
                        prompt: args.prompt,
                        preset_id: args.preset_id,
                        role: args.role,
                        mode,
                        external_backend: args.external_backend,
                        wait: args.wait,
                        allowed_tools: args.allowed_tools,
                        max_steps: args.max_steps,
                        writable_scopes: args.writable_scopes,
                        next_depth: self.current_depth + 1,
                        parent_cancel: cancel.cloned(),
                    })
                    .await?;
                if let Ok(mut guard) = self.pending_subagents.lock() {
                    guard.push(SubagentCatalogEntry {
                        child_session_id: outcome.child_session_id.clone(),
                        parent_session_id: self.session_id.clone(),
                        name: if outcome.path.is_empty() {
                            role_label.clone()
                        } else {
                            outcome.path.clone()
                        },
                        mode: outcome.preset_id.clone(),
                        label: format!("{} ({})", role_label, outcome.preset_id),
                    });
                }
                json!({
                    "child_session_id": outcome.child_session_id,
                    "path": outcome.path,
                    "status": outcome.status,
                    "preset_id": outcome.preset_id,
                    "turn": outcome.turn,
                    "steps_executed": outcome.steps_executed,
                    "reason": outcome.reason,
                    "summary": outcome.final_text,
                })
                .to_string()
            }
            WAIT_SUBAGENT_TOOL => {
                let spawner = self
                    .spawner
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("subagent spawner unavailable".into()))?;
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    target: String,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid wait_subagent args: {e}")))?;
                let settled = spawner
                    .wait_child(&self.session_id, &args.target, cancel)
                    .await?;
                serde_json::to_string(&settled).unwrap_or_default()
            }
            LIST_SUBAGENTS_TOOL => {
                let spawner = self
                    .spawner
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("subagent spawner unavailable".into()))?;
                let items = spawner.list_children(&self.session_id).await?;
                json!({ "subagents": items }).to_string()
            }
            CANCEL_SUBAGENT_TOOL => {
                let spawner = self
                    .spawner
                    .as_ref()
                    .ok_or_else(|| CoreError::Tool("subagent spawner unavailable".into()))?;
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    target: String,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid cancel_subagent args: {e}")))?;
                let cancelled = spawner.cancel_child(&self.session_id, &args.target).await?;
                json!({ "cancelled": cancelled }).to_string()
            }
            TEAM_TASK_CREATE_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    #[serde(default)]
                    id: Option<String>,
                    subject: String,
                    #[serde(default)]
                    description: String,
                    #[serde(default)]
                    blocked_by: Vec<String>,
                    #[serde(default)]
                    write_scopes: Vec<String>,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid team_task_create args: {e}")))?;
                let id = args
                    .id
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("task-{}", &Uuid::new_v4().to_string()[..8]));
                let snapshot = TeamTaskSnapshot {
                    id,
                    revision: 1,
                    subject: args.subject,
                    description: args.description,
                    status: TeamTaskStatus::Pending,
                    owner_id: None,
                    owner_name: None,
                    blocked_by: args.blocked_by,
                    write_scopes: args.write_scopes,
                };
                {
                    let mut board = self
                        .board
                        .lock()
                        .map_err(|_| CoreError::Tool("team task board lock poisoned".into()))?;
                    board.compare_and_set(None, snapshot.clone())?;
                }
                if let Ok(mut pending) = self.pending_task_updates.lock() {
                    pending.push(snapshot.clone());
                }
                serde_json::to_string(&snapshot).unwrap_or_default()
            }
            TEAM_TASK_UPDATE_TOOL => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Args {
                    id: String,
                    expected_revision: u64,
                    status: String,
                    #[serde(default)]
                    owner_id: Option<String>,
                    #[serde(default)]
                    owner_name: Option<String>,
                    #[serde(default)]
                    description: Option<String>,
                    #[serde(default)]
                    blocked_by: Option<Vec<String>>,
                    #[serde(default)]
                    write_scopes: Option<Vec<String>>,
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid team_task_update args: {e}")))?;
                let status = parse_status(&args.status)?;
                let next_snapshot = {
                    let mut board = self
                        .board
                        .lock()
                        .map_err(|_| CoreError::Tool("team task board lock poisoned".into()))?;
                    let existing = board.task(&args.id).cloned().ok_or_else(|| {
                        CoreError::Tool(format!("unknown team task '{}'", args.id))
                    })?;
                    let owner_id = args.owner_id.or(existing.owner_id);
                    let owner_name = args.owner_name.or(existing.owner_name);
                    let next = TeamTaskSnapshot {
                        id: existing.id,
                        revision: existing.revision + 1,
                        subject: existing.subject,
                        description: args.description.unwrap_or(existing.description),
                        status,
                        owner_id,
                        owner_name,
                        blocked_by: args.blocked_by.unwrap_or(existing.blocked_by),
                        write_scopes: args.write_scopes.unwrap_or(existing.write_scopes),
                    };
                    board.compare_and_set(Some(args.expected_revision), next.clone())?;
                    next
                };
                if let Ok(mut pending) = self.pending_task_updates.lock() {
                    pending.push(next_snapshot.clone());
                }
                serde_json::to_string(&next_snapshot).unwrap_or_default()
            }
            TEAM_TASK_LIST_TOOL => {
                let board = self
                    .board
                    .lock()
                    .map_err(|_| CoreError::Tool("team task board lock poisoned".into()))?;
                let tasks: Vec<Value> = board
                    .visible()
                    .map(|t| {
                        let status = match t.status {
                            TeamTaskStatus::Pending => "pending",
                            TeamTaskStatus::InProgress => "in_progress",
                            TeamTaskStatus::Completed => "completed",
                            TeamTaskStatus::Deleted => "deleted",
                        };
                        json!({
                            "id": t.id,
                            "revision": t.revision,
                            "subject": t.subject,
                            "description": t.description,
                            "status": status,
                            "ready": board.is_ready(&t.id),
                            "owner_id": t.owner_id,
                            "owner_name": t.owner_name,
                            "blocked_by": t.blocked_by,
                            "write_scopes": t.write_scopes,
                        })
                    })
                    .collect();
                let warnings = board.write_scope_warnings();
                json!({ "tasks": tasks, "write_scope_warnings": warnings }).to_string()
            }
            other => {
                return Err(CoreError::Tool(format!(
                    "unknown coordination tool: {other}"
                )));
            }
        };
        Ok(ToolResult::text(text))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordination_tools_classify_subagent_and_team_tools_accurately() {
        let log = SessionLog::new("s1");
        let tools = CoordinationTools::new("s1", &log, true, 0, 2, None);
        assert_eq!(
            tools.tool_risk(SPAWN_SUBAGENT_TOOL),
            ToolRiskMetadata::workspace_write()
        );
        assert_eq!(
            tools.tool_risk(LIST_SUBAGENTS_TOOL),
            ToolRiskMetadata::read_only()
        );
        assert_eq!(
            tools.tool_risk(WAIT_SUBAGENT_TOOL),
            ToolRiskMetadata::read_only()
        );
        assert_eq!(
            tools.tool_risk(CANCEL_SUBAGENT_TOOL),
            ToolRiskMetadata::safe_control()
        );
        assert_eq!(
            tools.tool_risk(TEAM_TASK_LIST_TOOL),
            ToolRiskMetadata::read_only()
        );
        assert_eq!(
            tools.tool_risk(ASK_USER_TOOL),
            ToolRiskMetadata::safe_control()
        );
        assert_eq!(
            tools.tool_risk("unknown_tool"),
            ToolRiskMetadata::fail_closed()
        );
    }
}
