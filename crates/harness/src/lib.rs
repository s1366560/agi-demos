//! `agistack-harness`: unified agent orchestration harness shared across
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

pub mod acp;
pub mod acp_bus;
mod acp_frames;
pub mod attachments;
pub mod audit_log;
pub mod composite_tools;
pub mod distill;
pub mod event_bridge;
pub mod event_contracts;
pub mod fs_observation;
pub mod guards;
mod mounted_roots;
pub mod preset;
pub mod profile;
pub mod project_rules;
pub mod runtime;
pub(crate) mod runtime_types;
pub mod session_actor;
pub mod session_ops;
pub mod session_workspace;
pub mod state_ports;
pub mod subagent_tools;
pub mod supervisor;
pub mod terminal;
pub mod worktree;

pub use attachments::{
    AttachmentMeta, AttachmentStorePort, LocalImageOffloadAuthority, SessionQueryTools,
    SESSION_SEARCH_TOOL,
};
pub use audit_log::{AuditEntry, AuditLogService, AuditPersistencePort, AuditRecordInput};
pub use composite_tools::{CompositeToolHost, RUN_CODE_TOOL, SPILL_GREP_TOOL, SPILL_READ_TOOL};
pub use distill::{DistillOutcome, TelemetrySummary};
pub use fs_observation::{FsObservationPolicy, FsPortFactory, WorkspaceAuthValidator};
pub use guards::{
    ApprovalBroker, ApprovalDecision, ApprovalLedger, ApprovalProjectionNotifier, PendingApproval,
    PermissionPreset, PermissionPresetPolicy, RepeatToolReminderPolicy, TimeoutAroundMiddleware,
    ASK_USER_TOOL,
};
pub use preset::{AgentPreset, PresetCatalog, PresetCatalogFile};
pub use profile::RuntimeProfileConfig;
pub use project_rules::{list_workspace_files, list_workspace_files_multi, WorkspaceFileEntry};
pub use runtime::durable_inbox::{
    session_durable_inbox_prefix, DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox,
    DURABLE_INBOX_KEY_PREFIX,
};
pub use runtime::turn_overrides::{
    narrow_allowed_tools, persist_inline_attachments, InlineAttachmentInput, SendOperationOptions,
    TurnExecutionOverrides,
};
pub use session_actor::{HarnessConfig, HarnessEvent, HarnessRuntime};
pub use session_ops::{SessionLineage, SessionSearchHit, WorkspaceReloadSummary};
pub use session_workspace::validate_session_workspace_root_syntax;
pub use state_ports::{PersistedWorkflowRun, StatePersistencePort};
pub use subagent_tools::{
    CoordinationTools, SubagentRunnerPort, SubagentSpawnOutcome, SubagentSpawnRequest,
    CANCEL_SUBAGENT_TOOL, LIST_SUBAGENTS_TOOL, SPAWN_SUBAGENT_TOOL, TEAM_TASK_CREATE_TOOL,
    TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL, WAIT_SUBAGENT_TOOL,
};
pub use supervisor::{LlmSupervisor, SupervisorAuditHook, SupervisorAuditRecord};
pub use terminal::{TerminalManager, TerminalSessionInfo};
pub use worktree::{WorktreeInfo, WorktreeService};
