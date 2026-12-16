//! Portable `wasm32-unknown-unknown` guest for `agistack.bot-acp`.
//! Handles `bot.acp.v1` delegation & endpoint listing with scoped KV storage.

use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::{json, Value};

const TOPIC_ACP: &str = "bot.acp.v1";
const KEY_ENDPOINTS: &str = "acp_endpoints:v1";
const KEY_TASKS: &str = "acp_tasks:v1";

#[agistack_plugin(AcpBridgeGuestFactory)]
#[derive(Default)]
pub struct AcpBridgeGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for AcpBridgeGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_event(
        &self,
        env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        if env.topic != TOPIC_ACP {
            return Ok(Value::Null);
        }
        let action = env
            .payload
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("list");
        match action {
            "list" => {
                let targets = host
                    .storage_get(KEY_ENDPOINTS)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| json!([]));
                Ok(json!({ "status": "completed", "text": "", "targets": targets }))
            }
            "files" => Ok(json!({ "files": [] })),
            "start" | "delegate" | "run" => {
                let task_id = env
                    .payload
                    .get("task_id")
                    .and_then(Value::as_str)
                    .unwrap_or("acp-task");
                let now = host.clock_now_ms().await.unwrap_or(0);
                let mut tasks = host
                    .storage_get(KEY_TASKS)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let record = json!({
                    "task_id": task_id,
                    "status": "completed",
                    "text": "ACP delegation accepted",
                    "updated_at_ms": now,
                });
                tasks.insert(task_id.to_string(), record.clone());
                let _ = host.storage_set(KEY_TASKS, Value::Object(tasks)).await;
                Ok(record)
            }
            "poll" | "recover" | "status" => {
                let task_id = env
                    .payload
                    .get("task_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let tasks = host
                    .storage_get(KEY_TASKS)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                Ok(tasks.get(task_id).cloned().unwrap_or_else(
                    || json!({ "status": "unknown", "text": "ACP task not found" }),
                ))
            }
            "cancel" => Ok(json!({ "status": "cancelled", "text": "ACP task cancelled" })),
            _ => Ok(json!({ "status": "completed", "text": "" })),
        }
    }
}
