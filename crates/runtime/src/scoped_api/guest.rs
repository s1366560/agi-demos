//! Uniform tool discovery, tool output and event delivery for the native and
//! standalone SDK adapters. All registration and calls use live scoped grants.
use crate::{EventEnvelope, PrincipalContext, RuntimeResult, ScopedHostApi};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub enum GuestEventKind {
    Subscribe,
    Request,
    Intercept,
}

#[async_trait]
pub trait GuestCallbacks: Send + Sync {
    async fn tool(
        &self,
        name: &str,
        args: Value,
        principal: PrincipalContext,
    ) -> RuntimeResult<Value>;
    async fn event(&self, kind: GuestEventKind, env: EventEnvelope) -> RuntimeResult<Value>;
}

/// Session delegation is a single, non-transitive hop to the management
/// endpoints. Other calls reconstruct a normal, unprivileged event caller.
pub const MANAGEMENT_DELEGATION: &str = "session:delegate:management";

pub fn guest_principal(host: &ScopedHostApi, env: &EventEnvelope) -> PrincipalContext {
    let mut principal = env.to_principal();
    if !env.caller_superadmin
        && host.runtime_profile() != "cloud"
        && env.caller_auth_method == "session_tool"
        && env.tenant_id == "default"
        && env
            .user_id
            .strip_prefix("session:")
            .is_some_and(|s| !s.is_empty())
        && env.topic.starts_with("tools.invoke.")
        && host
            .manifest()
            .permissions
            .required
            .iter()
            .any(|p| p == MANAGEMENT_DELEGATION)
        && host
            .require_capability(&env.tenant_id, MANAGEMENT_DELEGATION)
            .is_ok()
    {
        principal.auth_method = "session_delegate".into();
    }
    principal
}

pub fn bind_guest(host: &ScopedHostApi, guest: Arc<dyn GuestCallbacks>) -> RuntimeResult<()> {
    let manifest = host.manifest();
    if !manifest.runtime.tools.is_empty() {
        let tool_specs = host.manifest().runtime.tools.clone();
        let pid = host.plugin_id().to_owned();
        host.events_intercept(
            "tools.catalog",
            50,
            Arc::new(move |mut env, next| {
                let specs = tool_specs.clone();
                let owner = pid.clone();
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    for t in &specs {
                        let (read_only, mutating, elevated) = t.effective_risk_flags();
                        tools.push(json!({
                            "plugin_id": owner,
                            "name": t.name,
                            "description": format!("[plugin:{owner}] {}", t.description),
                            "input_schema": t.input_schema,
                            "read_only": read_only,
                            "mutating": mutating,
                            "elevated": elevated,
                        }));
                    }
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        for tool in &manifest.runtime.tools {
            let name = tool.name.clone();
            let handler = guest.clone();
            host.events_handle(
                format!("tools.invoke.{name}"),
                Arc::new(move |env| {
                    let handler = handler.clone();
                    let name = name.clone();
                    Box::pin(async move {
                        let principal = env.to_principal();
                        let args = env.payload.get("arguments").cloned().unwrap_or(env.payload);
                        let output = match handler.tool(&name, args, principal).await? {
                            Value::String(text) => text,
                            value => value.to_string(),
                        };
                        Ok(json!({"output": output}))
                    })
                }),
            )?;
        }
    }
    for spec in &manifest.events.subscribes {
        let handler = guest.clone();
        host.events_subscribe(
            &spec.topic,
            "*",
            Arc::new(move |env| {
                let handler = handler.clone();
                Box::pin(async move {
                    let _ = handler.event(GuestEventKind::Subscribe, env).await;
                })
            }),
        )?;
    }
    for spec in &manifest.events.handles {
        if spec
            .topic
            .strip_prefix("tools.invoke.")
            .is_some_and(|name| manifest.runtime.tools.iter().any(|tool| tool.name == name))
        {
            continue;
        }
        if host
            .require_capability(
                host.scope().tenant_id().unwrap_or("*"),
                &format!("event:handle:{}", spec.topic),
            )
            .is_err()
        {
            continue;
        }
        let handler = guest.clone();
        host.events_handle(
            &spec.topic,
            Arc::new(move |env| {
                let handler = handler.clone();
                Box::pin(async move { handler.event(GuestEventKind::Request, env).await })
            }),
        )?;
    }
    for spec in &manifest.events.intercepts {
        if spec.topic == "tools.catalog" && !manifest.runtime.tools.is_empty() {
            continue;
        }
        let handler = guest.clone();
        host.events_intercept(
            &spec.topic,
            spec.priority,
            Arc::new(move |mut env, next| {
                let handler = handler.clone();
                Box::pin(async move {
                    let res = handler
                        .event(GuestEventKind::Intercept, env.clone())
                        .await?;
                    if res.is_null() {
                        return next(env).await;
                    }
                    if let Some(obj) = res.as_object() {
                        if obj
                            .get("short_circuit")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            return Ok(obj
                                .get("result")
                                .or_else(|| obj.get("payload"))
                                .cloned()
                                .unwrap_or(Value::Null));
                        }
                        if let Some(next_payload) = obj.get("payload") {
                            env.payload = next_payload.clone();
                            return next(env).await;
                        }
                    }
                    env.payload = res;
                    next(env).await
                })
            }),
        )?;
    }

    Ok(())
}
