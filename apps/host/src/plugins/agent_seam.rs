//! Thin Host capability seam (`host.agent.op`) exposing `agistack_harness::HarnessRuntime`
//! session lifecycle, presets, and permission controls to the portable
//! `agistack.agent-runtime` `wasm_module` plugin.

use std::sync::Arc;

use agistack_harness::{HarnessRuntime, PermissionPreset};
use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_AGENT_OP: &str = "host.agent.op";

pub(crate) fn register_host_agent_seam(manager: &Arc<PluginManager>, harness: Arc<HarnessRuntime>) {
    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_AGENT_OP,
        Arc::new(move |env| {
            let harness = Arc::clone(&harness);
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "route" => {
                        let method = env
                            .payload
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("GET");
                        let path = env
                            .payload
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let body = env
                            .payload
                            .get("body")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        match (method, path) {
                            ("GET", "/presets") => {
                                let items: Vec<Value> = harness
                                    .presets()
                                    .list()
                                    .into_iter()
                                    .map(|p| {
                                        json!({
                                            "id": p.id,
                                            "name": p.name,
                                            "display_name": p.display_name,
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "presets": items }))
                            }
                            ("GET", "/permissions") => {
                                let preset =
                                    format!("{:?}", harness.permission_preset()).to_lowercase();
                                Ok(json!({ "preset": preset }))
                            }
                            ("PUT", "/permissions") => {
                                let raw = body
                                    .get("preset")
                                    .and_then(Value::as_str)
                                    .unwrap_or("full_access");
                                let preset = match raw {
                                    "read_only" => PermissionPreset::ReadOnly,
                                    "workspace_write" => PermissionPreset::WorkspaceWrite,
                                    "full_access" => PermissionPreset::FullAccess,
                                    other => {
                                        return Err(RuntimeError::Other(format!(
                                            "invalid permission preset: {other}"
                                        )));
                                    }
                                };
                                harness.set_permission_preset(preset);
                                Ok(json!({ "preset": raw }))
                            }
                            ("GET", "/sessions") => {
                                let sessions = harness
                                    .list_sessions()
                                    .await
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                Ok(json!({ "sessions": sessions }))
                            }
                            ("DELETE", p) if p.starts_with("/sessions/") => {
                                let id = p.trim_start_matches("/sessions/");
                                let deleted = harness
                                    .delete_session(id)
                                    .await
                                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                                Ok(json!({ "session_id": id, "deleted": deleted }))
                            }
                            _ => Err(RuntimeError::Other(format!("not found: {method} {path}"))),
                        }
                    }
                    "event" => {
                        let topic = env
                            .payload
                            .get("topic")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        Ok(json!({ "handled": true, "topic": topic }))
                    }
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.agent.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
