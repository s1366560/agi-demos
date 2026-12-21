//! Canonical inter-plugin event topics and shared payload helpers.
//!
//! Zero direct plugin-to-plugin references: all collaboration flows strictly
//! through the Host's `HostEventBus` using these canonical topic contracts.

pub use agistack_agent_runtime_contracts::{
    tool_invoke_topic, TOPIC_AGENT_CMD_AUTHORIZE, TOPIC_AGENT_CMD_SEND,
    TOPIC_AGENT_SESSION_DELETED, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG,
    TOPIC_TOOLS_INVOKE_PREFIX, TOPIC_TOOLS_PIPELINE,
};

pub const TOPIC_WIRE_SESSION_EVENT: &str = "wire.session_event";
pub const TOPIC_WIRE_STREAM_FRAME: &str = "wire.stream_frame";
pub const TOPIC_WIRE_PROJECTION: &str = "wire.projection";
pub const TOPIC_WIRE_ERROR: &str = "wire.error";

pub const TOPIC_AGENT_CMD_SNAPSHOT: &str = "agent.command.snapshot";
pub const TOPIC_AGENT_CMD_STEER: &str = "agent.command.steer";
pub const TOPIC_AGENT_CMD_CANCEL: &str = "agent.command.cancel";
pub const TOPIC_AGENT_CMD_APPROVAL: &str = "agent.command.resolve_approval";
pub const TOPIC_AGENT_CMD_APPROVALS_LIST: &str = "agent.command.approvals.list";
pub const TOPIC_AGENT_PRE_STEP: &str = "agent.pre_step";
pub const TOPIC_AGENT_AUDIT_RECORD: &str = "agent.audit.record";
pub use agistack_observability_contracts::{TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_TELEMETRY_SUMMARY};
pub use agistack_subagent_team_contracts::{
    TOPIC_AGENT_SUBAGENT_CANCEL, TOPIC_AGENT_SUBAGENT_LIST, TOPIC_AGENT_SUBAGENT_SPAWN,
    TOPIC_AGENT_SUBAGENT_WAIT,
};

pub const TOPIC_AGENT_SESSION_SEARCH: &str = "agent.session.search";
pub const TOPIC_AGENT_SESSION_EVENTS: &str = "agent.session.events";
pub use agistack_memory_graph_contracts::TOPIC_AGENT_SESSION_DISTILL;

pub use agistack_dev_workspace_contracts::{TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED};
pub const TOPIC_LLM_REBIND: &str = "llm.model.rebound";
pub const TOPIC_LLM_TEST: &str = "llm.test";
pub const TOPIC_SANDBOX_CONFIG_UPDATED: &str = "sandbox.config.updated";
pub const TOPIC_SANDBOX_PROVIDER_REBOUND: &str = "sandbox.provider.rebound";
pub const TOPIC_SANDBOX_PROVIDER_DEGRADED: &str = "sandbox.provider.degraded";
pub const TOPIC_AGENT_EXECUTION_DISPATCH: &str = "agent.execution.dispatch";
pub const TOPIC_AGENT_EXECUTION_CONTROL: &str = "agent.execution.control";

pub use agistack_skills_rules_contracts::{
    TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR, TOPIC_SKILLS_ACTIVATED, TOPIC_SKILLS_CHANGED,
    TOPIC_SKILLS_MOUNT_DIR, TOPIC_SKILLS_PROVIDER_INVALIDATE, TOPIC_SKILLS_REGISTER_PROVIDER,
    TOPIC_SKILLS_REGISTER_RUNTIME, TOPIC_SKILLS_UNMOUNT_DIR, TOPIC_SKILLS_UNREGISTER_PROVIDER,
    TOPIC_SKILLS_UNREGISTER_RUNTIME, TOPIC_WORKSPACE_FILE_MUTATED,
};

pub use agistack_workflows_contracts::{TOPIC_WORKFLOWS_MOUNT_DIR, TOPIC_WORKFLOWS_UNMOUNT_DIR};

pub use agistack_mcp_contracts::{TOPIC_MCP_CONNECT, TOPIC_MCP_DISCONNECT};

pub const TOPIC_CAPABILITIES_PROBE: &str = "capabilities.probe";
pub use agistack_orchestration_contracts::TOPIC_SCHEDULE_FIRED;
pub use agistack_plan_todo_contracts::{
    TOPIC_PLAN_APPROVED, TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET,
    TOPIC_PLAN_UPDATED,
};

pub const TOPIC_PTC_CALLBACK_PREFIX: &str = "ptc.callback.";

pub fn ptc_callback_topic(id: &str) -> String {
    format!("{TOPIC_PTC_CALLBACK_PREFIX}{id}")
}
