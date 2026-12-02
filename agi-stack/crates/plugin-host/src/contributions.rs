// Generated from shared/schemas/plugins/contributions.schema.json.
// Schema SHA-256: 3d7a848ed0b17e538a282c8b777fba0beda8ac220e52446a1f199c87578952dc
// Do not edit by hand; run scripts/generate_contribution_manifest.py.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScopeKind {
    #[serde(rename = "root")]
    Root,
    #[serde(rename = "tenant")]
    Tenant,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "session")]
    Session,
    #[serde(rename = "shared")]
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventMode {
    #[serde(rename = "emit")]
    Emit,
    #[serde(rename = "serial")]
    Serial,
    #[serde(rename = "bail")]
    Bail,
    #[serde(rename = "waterfall")]
    Waterfall,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandKind {
    #[serde(rename = "tool")]
    Tool,
    #[serde(rename = "guest")]
    Guest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandScope {
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "tenant")]
    Tenant,
    #[serde(rename = "shared")]
    Shared,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolAbi {
    #[serde(rename = "invoke")]
    Invoke,
    #[serde(rename = "score")]
    Score,
    #[serde(rename = "mcp.stdio")]
    McpStdio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiSlotKind {
    #[serde(rename = "nav_item")]
    NavItem,
    #[serde(rename = "settings_page")]
    SettingsPage,
    #[serde(rename = "conversation_renderer")]
    ConversationRenderer,
    #[serde(rename = "conversation_surface")]
    ConversationSurface,
    #[serde(rename = "tool_result_renderer")]
    ToolResultRenderer,
    #[serde(rename = "session_workspace_surface")]
    SessionWorkspaceSurface,
    #[serde(rename = "workspace_collaboration_surface")]
    WorkspaceCollaborationSurface,
    #[serde(rename = "new_thread_composer_surface")]
    NewThreadComposerSurface,
    #[serde(rename = "my_work_queue_surface")]
    MyWorkQueueSurface,
    #[serde(rename = "activity_inbox_surface")]
    ActivityInboxSurface,
    #[serde(rename = "authenticated_shell_surface")]
    AuthenticatedShellSurface,
    #[serde(rename = "keyboard_shortcuts_surface")]
    KeyboardShortcutsSurface,
    #[serde(rename = "status_bar_surface")]
    StatusBarSurface,
    #[serde(rename = "titlebar_surface")]
    TitlebarSurface,
    #[serde(rename = "sidebar_surface")]
    SidebarSurface,
    #[serde(rename = "right_sidebar_surface")]
    RightSidebarSurface,
    #[serde(rename = "new_task_flow_surface")]
    NewTaskFlowSurface,
    #[serde(rename = "command_palette_surface")]
    CommandPaletteSurface,
    #[serde(rename = "workspace_create_surface")]
    WorkspaceCreateSurface,
    #[serde(rename = "workspace_settings_surface")]
    WorkspaceSettingsSurface,
    #[serde(rename = "workbench_tab_bar_surface")]
    WorkbenchTabBarSurface,
    #[serde(rename = "settings_window_surface")]
    SettingsWindowSurface,
    #[serde(rename = "session_canvas_surface")]
    SessionCanvasSurface,
    #[serde(rename = "workbench_surface")]
    WorkbenchSurface,
    #[serde(rename = "work_panel")]
    WorkPanel,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Scope {
    pub kind: ScopeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventContract {
    pub event: String,
    pub mode: EventMode,
    pub payload_schema: serde_json::Map<String, serde_json::Value>,
    pub result_schema: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Events {
    pub emits: Vec<EventContract>,
    pub handles: Vec<EventContract>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    pub abi: ToolAbi,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub permissions: Vec<String>,
    pub input_schema: serde_json::Map<String, serde_json::Value>,
    pub output_schema: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_aliases: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Command {
    pub id: String,
    pub kind: CommandKind,
    pub scope: CommandScope,
    pub tool: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepts_input: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscribes: Option<Vec<String>>,
    pub permissions: Vec<String>,
    pub host_capabilities: Vec<String>,
    pub payload: serde_json::Map<String, serde_json::Value>,
    pub input_schema: serde_json::Map<String, serde_json::Value>,
    pub output_schema: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skill {
    pub id: String,
    pub instructions: String,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubAgent {
    pub id: String,
    pub name: String,
    pub description: String,
    pub instructions: String,
    pub tools: Vec<String>,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiContribution {
    pub slot: String,
    pub path: String,
    pub digest: String,
    pub targets: Vec<String>,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Storage {
    pub schema_version: i64,
    pub permissions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContributionManifest {
    pub schema: String,
    pub generation: i64,
    pub scope: Scope,
    pub events: Events,
    pub config_schema: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<Skill>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagents: Option<Vec<SubAgent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commands: Option<Vec<Command>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<Vec<UiContribution>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<Storage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<serde_json::Map<String, serde_json::Value>>>,
}
