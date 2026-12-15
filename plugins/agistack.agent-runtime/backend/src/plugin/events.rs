//! Authenticate plugin-private commands before dispatching to the same
//! tenant-fenced handlers used by public Agent sessions.
use super::*;
use agistack_plugin_sdk::native::{EventRequestHandler, RuntimeError};

pub(crate) const TARGETS: &str = "agent.command.targets";
pub(crate) const OPEN_PRIVATE: &str = "agent.command.open_private";
pub(crate) const STEER_PRIVATE: &str = "agent.command.steer_private";

pub(crate) fn private_caller(
    env: &agistack_plugin_sdk::native::EventEnvelope,
) -> Option<&agistack_plugin_sdk::native::EventEnvelope> {
    (env.payload.get("private") == Some(&Value::Bool(true))).then_some(env)
}

pub(crate) fn register(
    host: &ScopedHostApi,
    topic: &str,
    next: EventRequestHandler,
) -> RuntimeResult<()> {
    host.events_handle(topic, checked(host, next))
}

pub(crate) fn checked(host: &ScopedHostApi, next: EventRequestHandler) -> EventRequestHandler {
    let scoped = host.clone();
    Arc::new(move |env| {
        let next = Arc::clone(&next);
        let scoped = scoped.clone();
        Box::pin(async move {
            if env.payload.get("principal").is_some() {
                return Err(RuntimeError::Other(
                    "payload identity is not accepted".into(),
                ));
            }
            if env.topic == OPEN_PRIVATE || private_caller(&env).is_some() {
                let trusted = !env.source_plugin.trim().is_empty()
                    && !env.tenant_id.trim().is_empty()
                    && !env.user_id.trim().is_empty()
                    && matches!(
                        env.topic.as_str(),
                        OPEN_PRIVATE
                            | STEER_PRIVATE
                            | TOPIC_AGENT_CMD_SEND
                            | TOPIC_AGENT_CMD_CANCEL
                            | TOPIC_AGENT_CMD_STEER
                            | TOPIC_AGENT_CMD_APPROVAL
                            | TOPIC_AGENT_SESSION_EVENTS
                    );
                if !trusted {
                    return Err(RuntimeError::Other("private session".into()));
                }
                scoped.check_principal_permission(
                    &env.to_principal(),
                    "agistack.agent-runtime:write",
                )?;
            }
            next(env).await
        })
    })
}

impl AgentRuntimePlugin {
    pub(crate) fn register_targets(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.register_live_input(host)?;
        let rt = self.harness.clone();
        register(
            host,
            OPEN_PRIVATE,
            Arc::new(move |env| {
                let rt = rt.clone();
                Box::pin(async move {
                    let sid = super::auth::validate_session_id(
                        env.payload["session_id"].as_str().unwrap_or(""),
                    )
                    .map_err(|e| e.into_runtime_error())?;
                    rt.open_private_session(sid, &env.tenant_id, &env.source_plugin, &env.user_id)
                        .await
                        .map_err(|e| RuntimeError::Other(e.to_string()))?;
                    Ok(json!({"opened":true,"session_id":sid}))
                })
            }),
        )?;
        let harness = Arc::clone(&self.harness);
        register(
            host,
            TARGETS,
            Arc::new(move |_| {
                let rt = Arc::clone(&harness);
                Box::pin(async move {
                    let mut targets = vec![String::from("agent:default")];
                    for preset in rt.presets().list() {
                        if preset.id != "default" {
                            targets.push(format!("agent:{}", preset.id));
                        }
                    }
                    Ok(json!({"targets":targets}))
                })
            }),
        )
    }
}
