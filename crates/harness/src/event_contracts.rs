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

pub const TOPIC_AGENT_CMD_SNAPSHOT: &str = "agent.command.snapshot";
pub const TOPIC_AGENT_CMD_STEER: &str = "agent.command.steer";
pub const TOPIC_AGENT_CMD_CANCEL: &str = "agent.command.cancel";
pub const TOPIC_AGENT_CMD_APPROVAL: &str = "agent.command.resolve_approval";
pub const TOPIC_AGENT_CMD_APPROVALS_LIST: &str = "agent.command.approvals.list";
pub const TOPIC_AGENT_PRE_STEP: &str = "agent.pre_step";
pub const TOPIC_AGENT_AUDIT_RECORD: &str = "agent.audit.record";
pub use agistack_observability_contracts::{TOPIC_AGENT_AUDIT_LIST, TOPIC_AGENT_TELEMETRY_SUMMARY};
pub const TOPIC_AGENT_SUBAGENT_SPAWN: &str = "agent.subagent.spawn";
pub const TOPIC_AGENT_SUBAGENT_LIST: &str = "agent.subagent.list";
pub const TOPIC_AGENT_SUBAGENT_WAIT: &str = "agent.subagent.wait";
pub const TOPIC_AGENT_SUBAGENT_CANCEL: &str = "agent.subagent.cancel";
pub const TOPIC_AGENT_SESSION_SEARCH: &str = "agent.session.search";
pub const TOPIC_AGENT_SESSION_EVENTS: &str = "agent.session.events";
pub const TOPIC_AGENT_SESSION_DISTILL: &str = "agent.session.distill";

pub use agistack_dev_workspace_contracts::{TOPIC_WORKSPACE_RELOAD, TOPIC_WORKSPACE_SWITCHED};
pub const TOPIC_LLM_REBIND: &str = "llm.model.rebound";
pub const TOPIC_LLM_TEST: &str = "llm.test";
pub const TOPIC_SANDBOX_CONFIG_UPDATED: &str = "sandbox.config.updated";

pub const TOPIC_SKILLS_MOUNT_DIR: &str = "skills.mount_dir";
pub const TOPIC_SKILLS_UNMOUNT_DIR: &str = "skills.unmount_dir";
pub const TOPIC_WORKFLOWS_MOUNT_DIR: &str = "workflows.mount_dir";
pub const TOPIC_WORKFLOWS_UNMOUNT_DIR: &str = "workflows.unmount_dir";
pub const TOPIC_RULES_MOUNT_DIR: &str = "rules.mount_dir";
pub const TOPIC_RULES_UNMOUNT_DIR: &str = "rules.unmount_dir";

pub const TOPIC_MCP_CONNECT: &str = "mcp.server.connect";
pub const TOPIC_MCP_DISCONNECT: &str = "mcp.server.disconnect";

pub const TOPIC_CAPABILITIES_PROBE: &str = "capabilities.probe";
pub use agistack_plan_todo_contracts::{
    TOPIC_PLAN_APPROVED, TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET,
    TOPIC_PLAN_UPDATED,
};
pub const TOPIC_SCHEDULE_FIRED: &str = "schedule.fired";

pub const TOPIC_PTC_CALLBACK_PREFIX: &str = "ptc.callback.";

pub fn ptc_callback_topic(id: &str) -> String {
    format!("{TOPIC_PTC_CALLBACK_PREFIX}{id}")
}
