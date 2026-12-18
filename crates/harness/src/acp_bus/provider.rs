//! Keep command selection and wire responses on the same scoped Agent.
use super::*;
use agistack_runtime::{event_bus::RequestSnapshot, RuntimeError, RuntimeResult, ScopePath};

const AGENT: &str = "capability:agent-runtime";

pub(super) struct Agent {
    pub(super) owner: String,
    pub(super) scope: ScopePath,
    principal: PrincipalContext,
    requests: RequestSnapshot,
    session: String,
}

fn unavailable() -> RuntimeError {
    RuntimeError::Other(format!(
        "missing authorized {AGENT} provider for {TOPIC_AGENT_CMD_SEND}"
    ))
}

pub fn ensure_agent_runtime_active(kernel: &HostKernel) -> Result<(), String> {
    let requests = kernel
        .events()
        .request_snapshot(&PrincipalContext::local_desktop());
    requests
        .provider_for(TOPIC_AGENT_CMD_SEND, AGENT)
        .map(|_| ())
        .ok_or_else(|| unavailable().to_string())
}

pub(super) async fn request(
    bus: &HostEventBus,
    principal: &PrincipalContext,
    topic: &str,
    payload: Value,
) -> RuntimeResult<Value> {
    let session = payload["session_id"].as_str().ok_or_else(unavailable)?;
    Agent::bind(bus, principal, session)?
        .request(topic, payload)
        .await
}

impl Agent {
    pub(super) fn bind(
        bus: &HostEventBus,
        principal: &PrincipalContext,
        session: &str,
    ) -> RuntimeResult<Self> {
        let scope = ScopePath::for_session(&principal.tenant_id, session);
        let requests = bus.request_snapshot_in(&scope, principal);
        let (owner, scope) = requests
            .provider_at(TOPIC_AGENT_CMD_SEND, AGENT)
            .ok_or_else(unavailable)?;
        Ok(Self {
            owner,
            scope,
            principal: principal.clone(),
            session: session.to_owned(),
            requests,
        })
    }

    pub(super) fn accepts(&self, env: &EventEnvelope) -> bool {
        env.topic.starts_with("wire.")
            && env.source_plugin == self.owner
            && env.tenant_id == self.principal.tenant_id
            && env.payload["session_id"] == self.session
            && self
                .requests
                .provider_for(TOPIC_AGENT_CMD_SEND, AGENT)
                .as_ref()
                == Some(&self.owner)
    }

    pub(super) async fn request(&self, topic: &str, payload: Value) -> RuntimeResult<Value> {
        if payload["session_id"] != self.session
            || self.requests.provider_for(topic, AGENT).as_ref() != Some(&self.owner)
        {
            return Err(unavailable());
        }
        let env = EventEnvelope::new(topic, ACP_SOURCE_ID, &self.principal, payload);
        self.requests.request_to(&self.owner, env).await
    }

    pub(super) async fn pending(&self) -> Vec<PendingApproval> {
        self.request(
            TOPIC_AGENT_CMD_APPROVALS_LIST,
            json!({"session_id":self.session}),
        )
        .await
        .ok()
        .and_then(|resp| resp.get("approvals").cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
    }
}
