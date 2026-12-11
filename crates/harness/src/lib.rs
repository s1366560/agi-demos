//! `agistack-harness`: unified agent orchestration harness shared across
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

pub mod acp;
pub mod acp_bus;
mod acp_frames;
pub mod attachments;
pub mod audit_log;
pub mod composite_tools;
pub mod deliverables;
pub mod distill;
pub mod event_bridge;
pub mod event_contracts;
pub mod execd_transport;
pub mod fs_observation;
pub mod guards;
pub mod lsp_detect;
mod mounted_roots;
pub mod orchestration;
pub mod plan_todo;
pub mod preset;
pub mod profile;
pub mod project_rules;
pub mod runtime;
pub(crate) mod runtime_types;
pub mod session_actor;
pub mod session_ops;
pub mod session_workspace;
pub mod skills;
pub mod state_ports;
pub mod subagent_tools;
pub mod supervisor;
pub mod terminal;
pub mod workflows;

pub use attachments::{
    AttachmentMeta, AttachmentStorePort, LocalImageOffloadAuthority, SessionQueryTools,
    SESSION_SEARCH_TOOL,
};
pub use audit_log::{AuditEntry, AuditLogService, AuditPersistencePort, AuditRecordInput};
pub use composite_tools::{CompositeToolHost, RUN_CODE_TOOL, SPILL_GREP_TOOL, SPILL_READ_TOOL};
pub use deliverables::{
    DeliverableItem, DeliverablesService, DeliverablesTools, WorkspaceChangeEntry,
    WorkspaceChangesService, PRESENT_DELIVERABLE_TOOL,
};
pub use distill::{DistillOutcome, TelemetrySummary};
pub use execd_transport::{
    build_execd_mcp_config, resolve_local_execd_binary, ExecdMountSpec, ExecdTransportMode,
    WorktreeInfo, WorktreeService,
};
pub use fs_observation::{FsObservationPolicy, FsPortFactory, WorkspaceAuthValidator};
pub use guards::{
    ApprovalBroker, ApprovalDecision, ApprovalLedger, ApprovalProjectionNotifier, PendingApproval,
    PermissionPreset, PermissionPresetPolicy, RepeatToolReminderPolicy, TimeoutAroundMiddleware,
    ASK_USER_TOOL,
};
pub use lsp_detect::{detect_workspace_lsps, find_executable_in_path, DetectedLspSpec};
pub use orchestration::{
    BackgroundJobInfo, GoalService, JobStatus, JobsService, ManagedSchedule, OrchestrationTools,
    SchedulePersistencePort, ScheduleService, SessionGoal,
};
pub use plan_todo::{
    ExecutionMode, PlanDocument, PlanModePolicy, PlanService, PlanStatus, PlanTodoTools, TodoItem,
    TodoService, TodoStatus, SUBMIT_PLAN_TOOL, TODO_READ_TOOL, TODO_WRITE_TOOL,
};
pub use preset::{AgentPreset, PresetCatalog, PresetCatalogFile};
pub use profile::RuntimeProfileConfig;
pub use project_rules::{
    list_workspace_files, list_workspace_files_multi, ProjectRuleEntry, ProjectRulesCatalog,
    WorkspaceFileEntry,
};
pub use runtime::durable_inbox::{
    session_durable_inbox_prefix, DurableInboxEntry, DurableInboxPort, InMemoryDurableInbox,
    DURABLE_INBOX_KEY_PREFIX,
};
pub use session_actor::{HarnessConfig, HarnessEvent, HarnessRuntime};
pub use session_ops::{SessionLineage, SessionSearchHit, WorkspaceReloadSummary};
pub use session_workspace::validate_session_workspace_root_syntax;
pub use skills::{
    SkillCatalog, SkillSummary, SkillTools, LOAD_SKILL_TOOL, READ_SKILL_RESOURCE_TOOL,
};
pub use state_ports::{PersistedPlanState, PersistedWorkflowRun, StatePersistencePort};
pub use subagent_tools::{
    CoordinationTools, SubagentRunnerPort, SubagentSpawnOutcome, SubagentSpawnRequest,
    CANCEL_SUBAGENT_TOOL, LIST_SUBAGENTS_TOOL, SPAWN_SUBAGENT_TOOL, TEAM_TASK_CREATE_TOOL,
    TEAM_TASK_LIST_TOOL, TEAM_TASK_UPDATE_TOOL, WAIT_SUBAGENT_TOOL,
};
pub use supervisor::{LlmSupervisor, SupervisorAuditHook, SupervisorAuditRecord};
pub use terminal::{TerminalManager, TerminalSessionInfo};
pub use workflows::{
    WorkflowDefinition, WorkflowExecutorPort, WorkflowRunResult, WorkflowService, WorkflowStep,
    WorkflowStepOutcome,
};
