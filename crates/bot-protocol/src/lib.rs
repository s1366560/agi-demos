//! Bot Protocol v1. The authenticated caller supplies identity out of band.
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub const VERSION: &str = "1.0";

macro_rules! dto {
    ($name:ident { $($body:tt)* }) => {
        #[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, TS)]
        #[ts(export, export_to = "../../../plugins/agistack.bot/contracts/src/generated/")]
        #[serde(default)]
        pub struct $name { $($body)* }
    };
}

dto!(BotRun {
    #[ts(type="number")] pub seq:i64,
    pub task:BotTask,
});

dto!(BotMaterialInput {
    pub conversation_id:String, pub kind:String, pub title:String,
    pub source:String, pub content:String,
    #[ts(optional)] pub refresh_id:Option<String>,
});
dto!(BotMaterial {
    pub id:String, pub version:u32, pub conversation_id:String,
    pub kind:String, pub title:String, pub source:String, pub content:String,
    pub excerpt:String, pub digest:String,
    #[ts(type="number")] pub created_at:i64,
    #[ts(type="number")] pub seq:i64,
});
mod acp;
pub use acp::*;
mod routines;
pub use routines::*;
mod memory;
pub use memory::*;
mod steer;
pub use steer::*;
mod events;
pub use events::*;
mod mission;
pub use mission::*;
mod team;
pub use team::*;
mod group;
pub use group::*;
mod side;
pub use side::*;
mod usage;
pub use usage::*;

dto!(BotEndpoint {
    #[ts(optional)] pub available: Option<bool>,
    pub target: String, pub transport: String, pub workspace: String,
    pub allow_network: bool, pub binding: String,
});

dto!(BotFileChange {
    pub path: String, pub before: Option<String>, pub content: String,
    pub version: Option<String>, pub status: String,
});

/// This policy applies only to workspace tools. Connected services have
/// separate grants and never inherit workspace automation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotApprovalMode {
    ReadOnly,
    AskBeforeAction,
    Auto,
}

pub const WORKSPACE_TOOLS: &[&str] = &[
    "read", "list", "glob", "grep", "write", "edit", "patch", "bash",
];

pub fn is_workspace_read(name: &str) -> bool {
    matches!(name, "read" | "list" | "glob" | "grep")
}

dto!(BotDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub autonomous: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub approval_mode: Option<BotApprovalMode>,
    #[ts(optional)] pub acp_grants: Option<Vec<BotEndpoint>>,
    pub id: String, pub version: u32, pub name: String, pub avatar: String,
    pub description: String, pub role: String, pub instructions: String, pub greeting: String,
    pub model: String, pub provider: String, pub reasoning: String,
    pub context_tokens: u32, pub memory: String, pub skills: Vec<String>,
    pub workspace: String, pub tools: Vec<String>, pub preapproved: Vec<String>,
    pub allow_network: bool, pub targets: Vec<String>,
    pub concurrency: u32, pub max_depth: u32, pub timeout_seconds: u32,
    pub token_budget: u32, pub disabled: bool, pub archived: bool,
    #[ts(optional)] pub allow_public_links: Option<bool>,
    #[ts(optional)] pub muted: Option<bool>,
    #[ts(optional)] pub introduce: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub is_main: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub private: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub section_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub pin_order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")] pub part_cutoff: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub model_blocked: Option<String>,
});

dto!(BotRoom {
    pub id: String, pub name: String, pub host_id: String,
    pub members: Vec<String>, pub version: u32, pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub notice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub mode: Option<BotRoomMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub approval_mode: Option<BotApprovalMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub section_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub pin_order: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub todos: Option<Vec<BotGroupTodo>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub board_tasks: Option<Vec<BotBoardTask>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub goal: Option<BotGroupGoal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub past_goals: Option<Vec<BotGroupGoal>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub idle_paused: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub idle_pause_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, number>")]
    pub part_cutoffs: Option<std::collections::BTreeMap<String, i64>>,
});

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(rename_all = "snake_case")]
pub enum BotState {
    #[default]
    Accepted,
    Planning,
    Running,
    WaitingInput,
    WaitingApproval,
    WaitingChildren,
    Reviewing,
    Completed,
    Failed,
    Cancelling,
    Cancelled,
    Unknown,
}

impl BotState {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }

    pub fn needs_coordinator_attention(self) -> bool {
        matches!(
            self,
            Self::Failed
                | Self::Cancelled
                | Self::Unknown
                | Self::WaitingInput
                | Self::WaitingApproval
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotOutcome {
    Verified,
    Unsatisfactory,
    NotExecuted,
    Uncertain,
}

// Evidence is metadata produced by the scoped provider. It contains no host
// path, source body, model-generated file claims, or reusable authorization.
dto!(BotReadReceipt {
    pub call_id:String, pub workspace:String, pub path:String, pub version:String,
    #[ts(optional)] pub requested_offset:Option<u32>,
    #[ts(optional)] pub requested_limit:Option<u32>,
    pub offset_line:u32, pub returned_lines:u32, pub delivered_lines:u32,
    pub model_lines:u32, pub truncated:bool, pub failed:bool,
    #[ts(optional)] pub model_ranges: Option<Vec<[u32; 2]>>,
});
dto!(BotBudgetBlock {
    pub reason:String, pub limit:u32, pub input_estimate:u32, pub reserve:u32, pub used:u32,
});
dto!(BotReviewObligation {
    pub review_id:String, pub target:String, pub objective:String,
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotApprovalKind {
    Tool,
    File,
    Question,
    Peer,
    #[default]
    #[serde(other)]
    Unknown,
}

dto!(BotApproval {
    pub kind: BotApprovalKind, pub target: String,
    #[ts(optional)] pub tool: Option<String>,
    #[ts(optional)] pub workspace: Option<String>,
    #[ts(optional)] pub network: Option<bool>,
    #[ts(optional)] pub arguments: Option<String>,
});

/// Resource the active phase is waiting for, independent of model-authored progress.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotActivity {
    Tool,
    Peer,
    Model,
}

dto!(BotWorkspaceChoice {
    pub id: String, pub label: String,
});

dto!(BotTask {
    // Current tool paused by pre-dispatch policy. Earlier steps may have run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub blocked_tool: Option<String>,
    // Task-bound execution folder. An unscoped request has no workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub workspace_choices: Option<Vec<BotWorkspaceChoice>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub activity: Option<BotActivity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub approval: Option<BotApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub progress_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub steer_receipts: Option<Vec<BotSteerReceipt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub once_workspace: Option<bool>,
    #[ts(optional)] pub control_action: Option<String>,
    #[ts(optional)] pub related_candidates: Option<Vec<String>>,
    #[ts(optional)] pub pending_control: Option<String>,
    #[ts(optional)] pub requirements_revision: Option<u32>,
    #[ts(optional)] pub required_reviews: Option<u32>,
    #[ts(optional)] pub satisfied_reviews: Option<u32>,
    #[ts(optional)] pub pending_reviews: Option<Vec<BotReviewObligation>>,
    #[ts(optional)] pub budget_block: Option<BotBudgetBlock>,
    #[ts(optional)] pub read_receipts: Option<Vec<BotReadReceipt>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub memory_receipt: Option<BotMemoryReceipt>,
    #[ts(optional, type="number")] pub revision: Option<i64>,
    // Refer to the public protocol package, including during direct cargo test exports.
    #[ts(optional, type = "import('@agistack/plugin-contracts/generated/FailureInfo').FailureInfo")]
    pub failure: Option<agistack_contracts::recovery::FailureInfo>,
    #[ts(optional)] pub successor_id: Option<String>,
    #[ts(optional)] pub retry_of: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub retry_requires_confirmation: Option<bool>,
    #[ts(optional)] pub tracking_stopped: Option<bool>,
    #[ts(optional)] pub outcome: Option<BotOutcome>,
    #[ts(optional)] pub evidence: Option<String>,
    #[ts(optional)] pub changes: Option<Vec<BotFileChange>>,
    pub task_id: String, pub request_id: String, pub root_task_id: String,
    pub parent_task_id: Option<String>, pub conversation_id: String, pub bot_id: String,
    pub target: String, pub objective: String, pub state: BotState,
    pub result: String, pub progress: String, pub approval_id: Option<String>,
    pub approval_text: String, pub tokens: u32,
    #[ts(optional)] pub control: Option<bool>,
    #[ts(optional)] pub related_task_id: Option<String>,
    #[ts(optional)] pub routine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub last_heartbeat_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub deadline_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub retry_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub side_effects_possible: Option<bool>,
    #[ts(type="number")] pub created_at: i64, #[ts(type="number")] pub updated_at: i64,
});

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
pub enum BotKind {
    #[default]
    #[serde(rename = "message.send")]
    Message,
    #[serde(rename = "task.delegate")]
    Delegate,
    #[serde(rename = "task.accepted")]
    Accepted,
    #[serde(rename = "task.progress")]
    Progress,
    #[serde(rename = "task.input_required")]
    Input,
    #[serde(rename = "task.approval_required")]
    Approval,
    #[serde(rename = "task.result")]
    Result,
    #[serde(rename = "task.failed")]
    Failed,
    #[serde(rename = "task.cancel")]
    Cancel,
    #[serde(rename = "task.cancelled")]
    Cancelled,
}

dto!(BotPayload {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub progress_code: Option<String>,
    pub text: String, pub objective: String, pub deliverables: Vec<String>,
});

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../plugins/agistack.bot/contracts/src/generated/"
)]
#[serde(rename_all = "snake_case")]
pub enum BotAudience {
    User,
    Agent,
    Activity,
}

dto!(BotEnvelope {
    #[ts(optional)] pub requirements_revision: Option<u32>,
    pub version: String, pub message_id: String,
    #[serde(rename = "type")] pub kind: BotKind,
    pub from: String, pub to: String, pub conversation_id: String,
    pub request_id: String, pub task_id: String, pub parent_task_id: Option<String>,
    pub root_task_id: String, pub delegation_id: Option<String>, pub reply_to: Option<String>,
    pub payload: BotPayload,
    #[ts(optional)] pub visible: Option<bool>,
    #[ts(optional)] pub audience: Option<BotAudience>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub room_mode: Option<BotRoomMessageKind>,
    #[ts(type="number")] pub seq: i64, #[ts(type="number")] pub created_at: i64,
});

impl BotEnvelope {
    /// Pre-upgrade envelopes have no visibility bit. Match their original chat projection.
    pub fn in_chat(&self) -> bool {
        self.visible.unwrap_or_else(|| {
            (self.to == "user" || self.from == "user")
                && !matches!(
                    self.kind,
                    BotKind::Accepted | BotKind::Progress | BotKind::Cancel
                )
        })
    }
}

dto!(BotMessage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub acp_selection: Option<BotAcpSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub workspace_once: Option<String>,
    pub message_id: String, pub conversation_id: String, pub text: String,
    #[ts(optional)] pub reply_to: Option<String>,
    #[ts(optional)] pub mentions: Option<Vec<String>>,
    // An exact excerpt selected by the authenticated user, never by a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub remember: Option<String>,
});

dto!(BotReceipt {
    pub message_id: String, pub request_id: String, pub task_id: String,
});

dto!(BotControl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub related_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub review_id: Option<String>,
    #[ts(optional)] pub operation_id: Option<String>,
    #[ts(optional, type="number")] pub expected_revision: Option<i64>,
    #[ts(optional)] pub outcome: Option<BotOutcome>,
    pub task_id: String, pub action: String,
    #[ts(optional)] pub text: Option<String>,
    #[ts(optional)] pub approval_id: Option<String>,
    #[ts(optional, type = "number")] pub through_seq: Option<i64>,
});

dto!(BotSnapshot {
    // Explicit acknowledgements of the current task revisions, independent of chat cursors.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional, type="Record<string, number>")]
    pub activity_reads: Option<std::collections::BTreeMap<String, i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub sections: Option<Vec<BotSection>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub inbox: Option<BotInbox>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, number>")]
    pub unread_by_conversation: Option<std::collections::BTreeMap<String, u32>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub missions: Option<std::collections::BTreeMap<String, BotMissionLedger>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub private_archives: Option<Vec<BotPrivateArchive>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "Record<string, number>")]
    pub side_chat_counts: Option<std::collections::BTreeMap<String, u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[ts(optional)] pub has_more: Option<bool>,
    #[ts(type="number")] pub revision: i64, pub bots: Vec<BotDefinition>,
    pub rooms: Vec<BotRoom>, pub tasks: Vec<BotTask>, pub messages: Vec<BotEnvelope>,
});

dto!(BotStatus {
    #[ts(type="number")] pub revision: i64, pub pending_approvals: u32, pub unread: u32,
});

dto!(BotModelOption {
    pub provider: String, pub model: String, pub name: String, pub active: bool,
});

dto!(BotFolder {
    pub path: String,
    pub parent: Option<String>,
    pub directories: Vec<String>,
});

dto!(BotCapabilities {
    #[ts(optional)] pub system_folders: Option<bool>,
    #[ts(optional)] pub endpoints: Option<Vec<BotEndpoint>>,
    #[ts(optional)] pub models: Option<Vec<BotModelOption>>,
    pub tools: Vec<String>, pub targets: Vec<String>, pub root: String,
});

#[cfg(test)]
mod selected_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn future_decision_types_remain_readable_without_granting_authority() {
        let task: BotTask = serde_json::from_value(json!({
            "approval": {"kind":"future_tool","target":"peer"},
            "steer_receipts":[{"steer_id":"one","status":"future_state"}]
        }))
        .unwrap();
        assert_eq!(task.approval.unwrap().kind, BotApprovalKind::Unknown);
        assert_eq!(
            task.steer_receipts.unwrap()[0].status,
            BotSteerStatus::Unknown
        );
    }

    #[test]
    fn acp_selection_is_in_message_identity_only_when_present() {
        let value = json!({
            "bot_version":1,"binding":"a","workspace":"changes","allow_network":false,
            "request":{"bot_id":"x","target":"acp:review","paths":["a"],"editable":["a"],"create":["b"]},
            "files":[{"path":"a","size":1,"version":"v1"}]
        });
        let msg: BotMessage = serde_json::from_value(json!({"acp_selection":value})).unwrap();
        assert_eq!(json!(msg)["acp_selection"], value);
        assert!(json!(BotMessage::default()).get("acp_selection").is_none());
    }

    #[test]
    fn legacy_definitions_rooms_and_snapshots_deserialize_with_safe_defaults() {
        let bot: BotDefinition = serde_json::from_str(r#"{"id":"b1","name":"Old"}"#).unwrap();
        assert_eq!(bot.is_main, None);
        assert_eq!(bot.private, None);
        assert_eq!(bot.section_id, None);
        assert_eq!(bot.pinned, None);
        assert_eq!(bot.pin_order, None);
        assert_eq!(bot.color, None);
        assert_eq!(bot.part_cutoff, None);
        assert_eq!(bot.model_blocked, None);

        let room: BotRoom =
            serde_json::from_str(r#"{"id":"r1","name":"Team","host_id":"b1","members":["b1"]}"#)
                .unwrap();
        assert_eq!(room.notice, None);
        assert_eq!(room.mode, None);
        assert_eq!(room.workspace, None);
        assert_eq!(room.approval_mode, None);
        assert_eq!(room.section_id, None);
        assert_eq!(room.pinned, None);
        assert_eq!(room.pin_order, None);
        assert_eq!(room.todos, None);
        assert_eq!(room.board_tasks, None);
        assert_eq!(room.goal, None);
        assert_eq!(room.past_goals, None);
        assert_eq!(room.idle_paused, None);
        assert_eq!(room.idle_pause_reason, None);
        assert_eq!(room.part_cutoffs, None);

        let env: BotEnvelope = serde_json::from_str(
            r#"{"version":"1.0","message_id":"m1","type":"message.send","from":"user","to":"bot:b1","conversation_id":"bot:b1"}"#,
        )
        .unwrap();
        assert_eq!(env.room_mode, None);

        let mem: BotMemory =
            serde_json::from_str(r#"{"id":"mem1","version":1,"text":"Remember this"}"#).unwrap();
        assert_eq!(mem.scope, None);
        assert_eq!(mem.scope_id, None);
        assert_eq!(mem.topic, None);
        assert_eq!(mem.author, None);

        let snap: BotSnapshot =
            serde_json::from_str(r#"{"revision":1,"bots":[],"rooms":[],"tasks":[],"messages":[]}"#)
                .unwrap();
        assert_eq!(snap.sections, None);
        assert_eq!(snap.inbox, None);
        assert_eq!(snap.unread_by_conversation, None);
        assert_eq!(snap.missions, None);
        assert_eq!(snap.private_archives, None);
        assert_eq!(snap.side_chat_counts, None);
    }
}
