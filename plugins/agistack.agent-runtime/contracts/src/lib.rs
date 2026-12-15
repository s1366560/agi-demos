//! Public event topics and request shape. The agent runtime alone checks
//! ownership and visibility against its session store.
use serde::Serialize;
use serde_json::Value;

#[cfg(feature = "in-host")]
mod native;
#[cfg(feature = "in-host")]
pub use native::{authorize_session_via_bus, request_session_owner};

pub const AGENT_RUNTIME_PLUGIN_ID: &str = "agistack.agent-runtime";
pub const TOPIC_PROMPT_ASSEMBLE: &str = "prompt.assemble";
pub const TOPIC_TOOLS_CATALOG: &str = "tools.catalog";
pub const TOPIC_TOOLS_PIPELINE: &str = "tools.pipeline";
pub const TOPIC_TOOLS_INVOKE_PREFIX: &str = "tools.invoke.";
pub const TOPIC_AGENT_CMD_SEND: &str = "agent.command.send_message";
pub const TOPIC_AGENT_CMD_PLUGIN_EVENT: &str = "agent.command.plugin_event";
pub const TOPIC_AGENT_CMD_AUTHORIZE: &str = "agent.command.authorize";
pub const TOPIC_AGENT_SESSION_DELETED: &str = "agent.session.deleted";

pub fn tool_invoke_topic(tool_name: &str) -> String {
    format!("{TOPIC_TOOLS_INVOKE_PREFIX}{tool_name}")
}

/// The caller is authenticated by the event envelope. A request can never
/// set or override the caller's tenant, role or capabilities.
#[derive(Clone, Copy, Serialize)]
pub struct AuthorizeSession<'a> {
    pub session_id: &'a str,
    pub create_if_missing: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub include_workspace: bool,
}

impl<'a> AuthorizeSession<'a> {
    pub fn existing(session_id: &'a str) -> Self {
        Self {
            session_id,
            create_if_missing: false,
            include_workspace: false,
        }
    }

    pub fn payload(self) -> Value {
        serde_json::json!(self)
    }

    /// Keep legacy callers' optional flags fail-closed.
    pub fn from_payload(payload: &'a Value) -> Self {
        Self {
            session_id: payload["session_id"].as_str().unwrap_or_default(),
            create_if_missing: payload["create_if_missing"] == true,
            include_workspace: payload["include_workspace"] == true,
        }
    }
}

pub fn normalize_tenant_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

const MAX_SESSION_ID_LEN: usize = 128;

pub fn validate_session_id(raw: &str) -> Result<&str, SessionAuthError> {
    if raw.is_empty() {
        return Err(SessionAuthError::BadRequest(
            "session_id must not be empty".to_string(),
        ));
    }
    if raw.len() > MAX_SESSION_ID_LEN {
        return Err(SessionAuthError::BadRequest(
            "session_id must not exceed 128 bytes".to_string(),
        ));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(SessionAuthError::BadRequest(
            "session_id must not contain control characters or whitespace".to_string(),
        ));
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
        return Err(SessionAuthError::BadRequest(
            "session_id must not contain '/', '\\', or '..'".to_string(),
        ));
    }
    if raw
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"tenant:"))
    {
        return Err(SessionAuthError::BadRequest(
            "session_id must not start with reserved prefix 'tenant:'".to_string(),
        ));
    }
    Ok(raw)
}

pub enum SessionAuthError {
    BadRequest(String),
    NotFound(String),
    Forbidden(String),
    Internal(String),
}
