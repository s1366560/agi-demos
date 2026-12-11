//! First-class interaction & multi-agent coordination tools:
//! - `ask_user`: structured HITL clarification prompt (suspends via `PermissionPresetPolicy`)
//! - `spawn_subagent`: zero-copy forked child agent bounded by preset `can_spawn` & `max_spawn_depth`
//! - `team_task_create`, `team_task_update`, `team_task_list`: CAS/DAG-validated `TeamTaskBoard` tools

use std::sync::{Arc, Mutex};

use agistack_core::agent::session::{
    SessionLog, SubagentCatalogEntry, TeamTaskSnapshot, TeamTaskStatus,
};
use agistack_core::agent::team_task_board::TeamTaskBoard;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::guards::ASK_USER_TOOL;

pub const SPAWN_SUBAGENT_TOOL: &str = "spawn_subagent";
pub const TEAM_TASK_CREATE_TOOL: &str = "team_task_create";
pub const TEAM_TASK_UPDATE_TOOL: &str = "team_task_update";
pub const TEAM_TASK_LIST_TOOL: &str = "team_task_list";

/// Outcome returned when `spawn_subagent` completes a child turn.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SubagentSpawnOutcome {
    pub child_session_id: String,
    pub preset_id: String,
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: String,
    pub final_text: Option<String>,
}

/// Callback port executed by `spawn_subagent` without introducing cyclic `Arc` ownership.
#[async_trait]
pub trait SubagentRunnerPort: Send + Sync {
    async fn spawn_child(
        &self,
        parent_session_id: &str,
        prompt: &str,
        preset_id: Option<&str>,
        next_depth: u32,
    ) -> CoreResult<SubagentSpawnOutcome>;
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

#[async_trait]
impl ToolHost for CoordinationTools {
    fn list_tools(&self) -> Vec<String> {
        let mut out = vec![
            ASK_USER_TOOL.into(),
            TEAM_TASK_CREATE_TOOL.into(),
            TEAM_TASK_UPDATE_TOOL.into(),
            TEAM_TASK_LIST_TOOL.into(),
        ];
        if self.can_spawn && self.spawner.is_some() && self.current_depth < self.max_spawn_depth {
            out.push(SPAWN_SUBAGENT_TOOL.into());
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
                "Fork this session zero-copy into an isolated child subagent to complete a focused subtask.",
                json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["prompt"],
                    "properties": {
                        "prompt": { "type": "string", "minLength": 1 },
                        "preset_id": { "type": "string" },
                        "role": { "type": "string" }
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

    fn tool_risk(&self, name: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        match name {
            TEAM_TASK_LIST_TOOL => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
            }
            ASK_USER_TOOL | TEAM_TASK_CREATE_TOOL | TEAM_TASK_UPDATE_TOOL => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::safe_control()
            }
            SPAWN_SUBAGENT_TOOL => {
                agistack_core::agent::tool_pipeline::ToolRiskMetadata::workspace_write()
            }
            _ => agistack_core::agent::tool_pipeline::ToolRiskMetadata::fail_closed(),
        }
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            ASK_USER_TOOL => Err(CoreError::Tool(
                "AWAITING_HUMAN: ask_user requires interactive human response".into(),
            )),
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
                }
                let args: Args = serde_json::from_str(input_json)
                    .map_err(|e| CoreError::Tool(format!("invalid spawn_subagent args: {e}")))?;
                let outcome = spawner
                    .spawn_child(
                        &self.session_id,
                        &args.prompt,
                        args.preset_id.as_deref(),
                        self.current_depth + 1,
                    )
                    .await?;
                if let Ok(mut guard) = self.pending_subagents.lock() {
                    let role = args.role.unwrap_or_else(|| "subagent".into());
                    guard.push(SubagentCatalogEntry {
                        child_session_id: outcome.child_session_id.clone(),
                        parent_session_id: self.session_id.clone(),
                        name: role.clone(),
                        mode: outcome.preset_id.clone(),
                        label: format!("{} ({})", role, outcome.preset_id),
                    });
                }
                Ok(json!({
                    "child_session_id": outcome.child_session_id,
                    "preset_id": outcome.preset_id,
                    "turn": outcome.turn,
                    "steps_executed": outcome.steps_executed,
                    "reason": outcome.reason,
                    "summary": outcome.final_text,
                })
                .to_string())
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
                Ok(serde_json::to_string(&snapshot).unwrap_or_default())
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
                Ok(serde_json::to_string(&next_snapshot).unwrap_or_default())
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
                Ok(json!({ "tasks": tasks, "write_scope_warnings": warnings }).to_string())
            }
            other => Err(CoreError::Tool(format!(
                "unknown coordination tool: {other}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::tool_pipeline::ToolRiskMetadata;

    #[test]
    fn coordination_tools_classify_spawn_subagent_as_workspace_write() {
        let log = SessionLog::new("s1");
        let tools = CoordinationTools::new("s1", &log, true, 0, 2, None);
        assert_eq!(
            tools.tool_risk(SPAWN_SUBAGENT_TOOL),
            ToolRiskMetadata::workspace_write()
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
