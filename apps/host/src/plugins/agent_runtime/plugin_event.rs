//! Append only a verified publisher's own custom session event.
use super::{events, AgentRuntimePlugin};
use crate::plugins::agent_runtime_auth::authorize_existing_session;
use agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_PLUGIN_EVENT;
use agistack_runtime::{RuntimeError, RuntimeResult, ScopedHostApi};
use serde_json::json;
use std::sync::Arc;

impl AgentRuntimePlugin {
    pub(crate) fn register_plugin_event(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let harness = self.harness.clone();
        let api = host.clone();
        events::register(
            host,
            TOPIC_AGENT_CMD_PLUGIN_EVENT,
            Arc::new(move |env| {
                let rt = harness.clone();
                let api = api.clone();
                Box::pin(async move {
                    api.check_principal_permission(
                        &env.to_principal(),
                        "agistack.agent-runtime:write",
                    )?;
                    let sid = env.payload["session_id"].as_str().unwrap_or_default();
                    authorize_existing_session(&rt, sid, &env.tenant_id, false, None)
                        .await
                        .map_err(|e| e.into_runtime_error())?;
                    let seq = rt
                        .append_plugin_event(&env)
                        .await
                        .map_err(|e| RuntimeError::Other(e.to_string()))?;
                    Ok(json!({"session_id":sid,"seq":seq}))
                })
            }),
        )
    }
}
