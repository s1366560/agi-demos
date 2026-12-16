//! Portable `wasm32-unknown-unknown` guest for `agistack.bot-agent-bridge`.
//! Routes `bot.agent.v1` delegation actions directly to `agistack.agent-runtime`
//! over the Host Event Bus without ambient process or filesystem authority.

use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginManifestV2,
};
use serde_json::{json, Value};

const PROVIDER: &str = "agistack.agent-runtime";
const TOPIC_BRIDGE: &str = "bot.agent.v1";

fn replay_events(events: &[Value]) -> Value {
    let mut answer = String::new();
    let mut end = "";
    let mut interrupted = false;
    for event in events {
        let payload = &event["payload"];
        match payload["type"].as_str() {
            Some("turn_start" | "user_message") => {
                answer.clear();
                end = "";
                interrupted = false;
            }
            Some("assistant_attempt") => interrupted = true,
            Some("assistant_message") => {
                interrupted = payload["data"]["interrupted"] == true;
                answer = payload["data"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|item| item["kind"] == "text")
                    .filter_map(|item| item["text"].as_str())
                    .collect();
            }
            Some("turn_end") => end = payload["data"]["reason"].as_str().unwrap_or(""),
            _ => {}
        }
    }
    if interrupted && end == "completed" {
        return json!({
            "status": "unknown",
            "text": "The Agent response was interrupted. Verify the outcome."
        });
    }
    match end {
        "completed" if !answer.trim().is_empty() => {
            json!({ "status": "completed", "text": answer })
        }
        "aborted" => json!({ "status": "cancelled", "text": answer }),
        "error" | "refusal" | "max_steps" => json!({
            "status": "failed",
            "text": if answer.is_empty() { end } else { &answer }
        }),
        "" => json!({ "status": "running", "text": answer }),
        _ => json!({
            "status": "unknown",
            "text": "The result is uncertain. Check the outcome before retrying."
        }),
    }
}

#[agistack_plugin(AgentBridgeGuestFactory)]
#[derive(Default)]
pub struct AgentBridgeGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for AgentBridgeGuest {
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
        if env.topic != TOPIC_BRIDGE {
            return Ok(Value::Null);
        }
        let action = env
            .payload
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("list");
        let task_id = env
            .payload
            .get("task_id")
            .or_else(|| env.payload.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let sid = format!("bot-agent-{}-{}", env.tenant_id, task_id);

        match action {
            "list" => {
                let res = host
                    .events_request_to(PROVIDER, "agent.command.targets", json!({}))
                    .await
                    .unwrap_or_else(|_| json!({ "targets": [] }));
                let targets = res.get("targets").cloned().unwrap_or_else(|| json!([]));
                Ok(json!({ "status": "completed", "text": "", "targets": targets }))
            }
            "start" | "delegate" | "run" => {
                let prompt = env
                    .payload
                    .get("prompt")
                    .or_else(|| env.payload.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let target = env.payload.get("target").and_then(Value::as_str);
                let _ = host
                    .events_request_to(
                        PROVIDER,
                        "agent.command.open_private",
                        json!({ "session_id": sid, "target": target }),
                    )
                    .await?;
                let res = host
                    .events_request_to(
                        PROVIDER,
                        "agent.command.send_message",
                        json!({
                            "session_id": sid,
                            "message": prompt,
                            "preset_id": target,
                            "private": true,
                        }),
                    )
                    .await?;
                let text = res
                    .get("final_text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                Ok(json!({
                    "status": "completed",
                    "text": text,
                    "session_id": sid,
                }))
            }
            "poll" | "recover" | "status" => {
                match host
                    .events_request_to(
                        PROVIDER,
                        "agent.session.events",
                        json!({ "private": true, "session_id": sid }),
                    )
                    .await
                {
                    Ok(snap) => {
                        let events = snap
                            .get("events")
                            .and_then(Value::as_array)
                            .map_or(&[][..], Vec::as_slice);
                        Ok(replay_events(events))
                    }
                    Err(_) => Ok(json!({
                        "status": "unknown",
                        "text": "Agent history unavailable"
                    })),
                }
            }
            "steer" => {
                let text = env
                    .payload
                    .get("text")
                    .or_else(|| env.payload.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let res = host
                    .events_request_to(
                        PROVIDER,
                        "agent.command.steer_private",
                        json!({ "session_id": sid, "message": text }),
                    )
                    .await?;
                Ok(res)
            }
            "approve" | "resolve_approval" => {
                let res = host
                    .events_request_to(
                        PROVIDER,
                        "agent.command.resolve_approval",
                        json!({
                            "session_id": sid,
                            "approval_id": env.payload.get("approval_id"),
                            "decision": env.payload.get("decision"),
                        }),
                    )
                    .await?;
                Ok(res)
            }
            "cancel" => {
                let _ = host
                    .events_request_to(
                        PROVIDER,
                        "agent.command.cancel",
                        json!({ "session_id": sid }),
                    )
                    .await;
                Ok(json!({ "status": "cancelled", "text": "Delegation cancelled" }))
            }
            other => Err(PluginError::new(
                "bad_request",
                format!("unsupported bot.agent.v1 action '{other}'"),
            )),
        }
    }
}
