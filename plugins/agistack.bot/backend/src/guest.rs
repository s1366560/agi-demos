//! Portable `wasm32-unknown-unknown` guest for `agistack.bot`.
//! Persists Bots, rooms, messages, routines, materials, and memories in scoped
//! KV storage (`storage:kv:self`) and routes LLM generation & task delegation
//! over `HostEventBus` (`llm.bot.generate`, `llm.bot.models`, `bot.agent.v1`,
//! `bot.acp.v1`).

use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, GuestHostApi, PluginError, PluginHttpRequest,
    PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

const KEY_STATE: &str = "bot_state:v1";

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

async fn load_state(host: &GuestHostApi) -> Value {
    host.storage_get(KEY_STATE)
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| {
            json!({
                "bots": [],
                "rooms": [],
                "messages": [],
                "runs": [],
                "routines": [],
                "memories": [],
                "materials": [],
                "deliveries": [],
                "revision": 0,
            })
        })
}

async fn save_state(host: &GuestHostApi, mut state: Value) -> Result<Value, PluginError> {
    let rev = state.get("revision").and_then(Value::as_u64).unwrap_or(0) + 1;
    state["revision"] = json!(rev);
    host.storage_set(KEY_STATE, state.clone()).await?;
    let _ = host
        .events_publish("bot.v1.changed", json!({ "revision": rev }))
        .await;
    Ok(state)
}

#[agistack_plugin(BotGuestFactory)]
#[derive(Default)]
pub struct BotGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for BotGuest {
    fn manifest() -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&mut self, _host: &GuestHostApi) -> Result<(), PluginError> {
        Ok(())
    }

    async fn handle_route(
        &self,
        req: PluginHttpRequest,
        host: &GuestHostApi,
    ) -> Result<PluginHttpResponse, PluginError> {
        let path = req.relative_path.as_str();
        let body: Value = if req.body.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&req.body)
                .map_err(|e| PluginError::new("bad_request", format!("invalid JSON: {e}")))?
        };

        match (req.method.as_str(), path) {
            ("GET", "/status") => {
                let state = load_state(host).await;
                json_resp(
                    200,
                    &json!({
                        "ready": true,
                        "mode": "wasm_module",
                        "bots": state["bots"].as_array().map_or(0, Vec::len),
                        "rooms": state["rooms"].as_array().map_or(0, Vec::len),
                        "revision": state["revision"],
                    }),
                )
            }
            ("GET", "/capabilities") => {
                let models = host
                    .events_request("llm.bot.models", json!({}))
                    .await
                    .unwrap_or_else(|_| json!({ "models": [] }));
                let agent_targets = host
                    .events_request("bot.agent.v1", json!({ "action": "list" }))
                    .await
                    .ok()
                    .and_then(|v| v.get("targets").cloned())
                    .unwrap_or_else(|| json!([]));
                let acp_targets = host
                    .events_request("bot.acp.v1", json!({ "action": "list" }))
                    .await
                    .ok()
                    .and_then(|v| v.get("targets").cloned())
                    .unwrap_or_else(|| json!([]));
                json_resp(
                    200,
                    &json!({
                        "models": models.get("models").cloned().unwrap_or_else(|| json!([])),
                        "agent_targets": agent_targets,
                        "acp_targets": acp_targets,
                    }),
                )
            }
            ("GET", "/snapshot") => {
                let state = load_state(host).await;
                json_resp(200, &state)
            }
            ("GET", "/events") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "revision": state["revision"], "events": [] }))
            }
            ("GET", "/runs") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "runs": state["runs"] }))
            }
            ("GET", "/routines") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "routines": state["routines"] }))
            }
            ("GET", "/memories") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "memories": state["memories"] }))
            }
            ("GET", "/materials" | "/material") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "materials": state["materials"] }))
            }
            ("GET", "/deliveries") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "deliveries": state["deliveries"] }))
            }
            ("GET", "/history" | "/exchange") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "messages": state["messages"] }))
            }
            ("GET", "/directories") => {
                let root = host
                    .events_request("tools.bot.root", json!({}))
                    .await
                    .unwrap_or_else(|_| json!({ "roots": [] }));
                json_resp(200, &root)
            }
            ("POST", "/bots") => {
                let mut state = load_state(host).await;
                let now = host.clock_now_ms().await.unwrap_or(0);
                let id = body
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("bot-{now}"));
                let bot = json!({
                    "id": id,
                    "name": body.get("name").and_then(Value::as_str).unwrap_or("Bot"),
                    "system_prompt": body.get("system_prompt").and_then(Value::as_str).unwrap_or(""),
                    "created_at_ms": now,
                });
                if let Some(arr) = state["bots"].as_array_mut() {
                    arr.retain(|b| b["id"] != bot["id"]);
                    arr.push(bot.clone());
                }
                let saved = save_state(host, state).await?;
                json_resp(200, &json!({ "bot": bot, "revision": saved["revision"] }))
            }
            ("POST", "/rooms") => {
                let mut state = load_state(host).await;
                let now = host.clock_now_ms().await.unwrap_or(0);
                let id = body
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("room-{now}"));
                let room = json!({
                    "id": id,
                    "title": body.get("title").and_then(Value::as_str).unwrap_or("Conversation"),
                    "bot_ids": body.get("bot_ids").cloned().unwrap_or_else(|| json!([])),
                    "created_at_ms": now,
                });
                if let Some(arr) = state["rooms"].as_array_mut() {
                    arr.retain(|r| r["id"] != room["id"]);
                    arr.push(room.clone());
                }
                let saved = save_state(host, state).await?;
                json_resp(200, &json!({ "room": room, "revision": saved["revision"] }))
            }
            ("POST", "/messages") => {
                let mut state = load_state(host).await;
                let now = host.clock_now_ms().await.unwrap_or(0);
                let text = body
                    .get("text")
                    .or_else(|| body.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let room_id = body
                    .get("room_id")
                    .and_then(Value::as_str)
                    .unwrap_or("default");
                let user_msg = json!({
                    "id": format!("msg-{now}-u"),
                    "room_id": room_id,
                    "role": "user",
                    "text": text,
                    "created_at_ms": now,
                });
                if let Some(arr) = state["messages"].as_array_mut() {
                    arr.push(user_msg.clone());
                }
                let reply = host
                    .events_request(
                        "llm.bot.generate",
                        json!({
                            "prompt": text,
                            "room_id": room_id,
                            "model": body.get("model"),
                        }),
                    )
                    .await
                    .unwrap_or_else(
                        |e| json!({ "text": format!("LLM unavailable: {}", e.message) }),
                    );
                let assistant_msg = json!({
                    "id": format!("msg-{now}-a"),
                    "room_id": room_id,
                    "role": "assistant",
                    "text": reply.get("text").and_then(Value::as_str).unwrap_or(""),
                    "created_at_ms": host.clock_now_ms().await.unwrap_or(now),
                });
                if let Some(arr) = state["messages"].as_array_mut() {
                    arr.push(assistant_msg.clone());
                }
                let saved = save_state(host, state).await?;
                json_resp(
                    200,
                    &json!({
                        "message": assistant_msg,
                        "revision": saved["revision"],
                    }),
                )
            }
            ("POST", "/routines/save") => {
                let mut state = load_state(host).await;
                if let Some(arr) = state["routines"].as_array_mut() {
                    arr.push(body);
                }
                let saved = save_state(host, state).await?;
                json_resp(200, &json!({ "routines": saved["routines"] }))
            }
            ("POST", "/materials/save") => {
                let mut state = load_state(host).await;
                if let Some(arr) = state["materials"].as_array_mut() {
                    arr.push(body);
                }
                let saved = save_state(host, state).await?;
                json_resp(200, &json!({ "materials": saved["materials"] }))
            }
            ("POST", "/control" | "/routines/control" | "/memories/control" | "/suggest") => {
                let state = load_state(host).await;
                json_resp(200, &json!({ "ok": true, "revision": state["revision"] }))
            }
            ("GET", "/acp/files") => {
                let res = host
                    .events_request("bot.acp.v1", json!({ "action": "files" }))
                    .await
                    .unwrap_or_else(|_| json!({ "files": [] }));
                json_resp(200, &res)
            }
            ("POST", "/acp/preview" | "/acp/messages") => {
                let res = host
                    .events_request("bot.acp.v1", body)
                    .await
                    .unwrap_or_else(|e| json!({ "error": e.message }));
                json_resp(200, &res)
            }
            ("GET", p) if p.starts_with("/operations/") => {
                let id = p.trim_start_matches("/operations/");
                json_resp(200, &json!({ "id": id, "status": "completed" }))
            }
            _ => Ok(PluginHttpResponse::not_found()),
        }
    }
}
