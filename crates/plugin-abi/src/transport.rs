//! Serializable guest data. Host permissions, credentials and body streams never
//! cross this boundary. Caller metadata describes a request, not a grant.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Event sent by the Host. Never trust a guest to establish a caller identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct EventEnvelope {
    pub event_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub seq: u64,
    pub topic: String,
    pub source_plugin: String,
    pub tenant_id: String,
    pub user_id: String,
    #[serde(default)]
    pub caller_superadmin: bool,
    #[serde(default)]
    pub caller_role: String,
    #[serde(default)]
    pub caller_auth_method: String,
    pub trace_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub timestamp_ms: i64,
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct CallContext {
    pub tenant_id: String,
    pub user_id: String,
    pub role: String,
}

/// Guest invocation kind 1. The host supplies the authenticated caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct ToolInput {
    pub tool: String,
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub args: Value,
    pub ctx: CallContext,
}

/// Guest invocation kind 4. Projection folds have no host operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct ProjectionFoldInput {
    pub projection_id: String,
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub state: Value,
    #[cfg_attr(test, ts(type = "import('../json').Json"))]
    pub event: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginHttpRequest {
    pub method: String,
    pub plugin_id: String,
    pub relative_path: String,
    pub full_path: String,
    pub path_params: BTreeMap<String, String>,
    pub query: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub principal: CallContext,
    pub trace_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginHttpResponse {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl PluginHttpResponse {
    pub fn not_found() -> Self {
        Self {
            status: 404,
            headers: BTreeMap::new(),
            body: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginError {
    pub code: String,
    pub message: String,
}

impl PluginError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn not_implemented(operation: &str) -> Self {
        Self::new(
            "not_implemented",
            format!("unsupported operation: {operation}"),
        )
    }
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PluginError {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn invocation_inputs_preserve_guest_json_keys() {
        let tool = json!({
            "tool": "echo",
            "args": { "message": "test" },
            "ctx": { "tenant_id": "t", "user_id": "u", "role": "member" }
        });
        let input: ToolInput = serde_json::from_value(tool.clone()).unwrap();
        assert_eq!(serde_json::to_value(input).unwrap(), tool);
        let fold = json!({
            "projection_id": "counter",
            "state": { "count": 0 },
            "event": { "step": 2 }
        });
        let input: ProjectionFoldInput = serde_json::from_value(fold.clone()).unwrap();
        assert_eq!(serde_json::to_value(input).unwrap(), fold);
    }
}

#[cfg(test)]
#[test]
fn event_bindings_use_json_numbers_and_a_portable_payload() {
    use ts_rs::TS;
    let declaration = EventEnvelope::decl();
    assert!(declaration.contains("seq: number"));
    assert!(declaration.contains("timestamp_ms: number"));
    assert!(declaration.contains("payload: import('../json').Json"));
}
