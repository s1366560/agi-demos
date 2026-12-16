//! Portable `wasm32-unknown-unknown` guest for `agistack.agent-runtime`.
//! Delegates live `HarnessRuntime` session actors, streaming turns, HITL
//! approvals, subagents, and attachments to the thin Host seam `host.agent.op`.

use agistack_plugin_sdk::{
    agistack_plugin, async_trait, AgiStackPlugin, EventEnvelope, GuestHostApi, PluginError,
    PluginHttpRequest, PluginHttpResponse, PluginManifestV2,
};
use serde_json::{json, Value};

const TOPIC_HOST_AGENT_OP: &str = "host.agent.op";

fn json_resp(status: u16, val: &Value) -> Result<PluginHttpResponse, PluginError> {
    Ok(PluginHttpResponse {
        status,
        headers: [("content-type".into(), "application/json".into())].into(),
        body: serde_json::to_vec(val).map_err(|e| PluginError::new("encoding", e.to_string()))?,
    })
}

fn map_err(err: PluginError) -> Result<PluginHttpResponse, PluginError> {
    let status = if err.code.contains("permission") || err.message.contains("denied") {
        403
    } else if err.message.contains("conflict") {
        409
    } else if err.message.contains("not found") {
        404
    } else {
        400
    };
    json_resp(status, &json!({ "error": err.message }))
}

#[agistack_plugin(AgentRuntimeGuestFactory)]
#[derive(Default)]
pub struct AgentRuntimeGuest;

#[async_trait(?Send)]
impl AgiStackPlugin for AgentRuntimeGuest {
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
        let body: Value = if req.body.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(&req.body)
                .map_err(|e| PluginError::new("bad_request", format!("invalid JSON: {e}")))?
        };
        let payload = json!({
            "action": "route",
            "method": req.method,
            "path": req.relative_path,
            "query": req.query,
            "body": body,
        });
        match host.events_request(TOPIC_HOST_AGENT_OP, payload).await {
            Ok(v) => {
                if req.method == "DELETE" && req.relative_path.starts_with("/sessions/") {
                    let _ = host
                        .events_publish("agent.session.deleted", v.clone())
                        .await;
                }
                json_resp(200, &v)
            }
            Err(e) => map_err(e),
        }
    }

    async fn handle_event(
        &self,
        env: EventEnvelope,
        host: &GuestHostApi,
    ) -> Result<Value, PluginError> {
        host.events_request(
            TOPIC_HOST_AGENT_OP,
            json!({
                "action": "event",
                "topic": env.topic,
                "payload": env.payload,
            }),
        )
        .await
    }
}
