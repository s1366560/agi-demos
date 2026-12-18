//! Tenant-fenced EventBus Request/Reply handlers (`plan.mode.get`, `plan.mode.set`,
//! `plan.get`) for `agistack.plan-todo`.

use std::collections::BTreeSet;
use std::sync::Arc;

use agistack_agent_runtime_contracts::{
    normalize_tenant_id, request_session_owner, validate_session_id,
};
use agistack_plan_todo_contracts::{
    TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET, TOPIC_PLAN_UPDATED,
};
use agistack_plugin_sdk::native::{
    EventEnvelope, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::{json, Value};

use crate::service::scoped::runtime_error;
use crate::{ExecutionMode, PlanService, PLUGIN_ID};

fn non_superadmin_event_principal(env: &EventEnvelope) -> PrincipalContext {
    PrincipalContext {
        tenant_id: normalize_tenant_id(&env.tenant_id),
        user_id: env.user_id.clone(),
        email: String::new(),
        role: "member".to_string(),
        permissions: BTreeSet::from(["agistack.agent-runtime:read".to_string()]),
        auth_method: "event_bus".to_string(),
    }
}

/// An administrator may write another tenant's document. That authorization
/// never extends the current execution or its client-visible event stream.
pub(crate) async fn notify_owner(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    owner: &str,
    topic: &str,
    payload: Value,
) -> RuntimeResult<()> {
    if caller.tenant_id == owner && owner != "*" {
        host.events_publish(caller, topic, payload).await?;
    }
    Ok(())
}

pub(crate) async fn authorize_event_session(
    host: &ScopedHostApi,
    env: &EventEnvelope,
    sid: &str,
    plans: &PlanService,
) -> RuntimeResult<String> {
    let caller = if env.caller_superadmin {
        if plans.documents.is_none() {
            return Ok(normalize_tenant_id(&env.tenant_id));
        }
        env.to_principal()
    } else {
        non_superadmin_event_principal(env)
    };
    request_session_owner(host, &caller, sid).await
}

fn extract_validated_sid(env: &EventEnvelope) -> RuntimeResult<String> {
    let raw = env
        .payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    validate_session_id(raw)
        .map(str::to_string)
        .map_err(|e| e.into_runtime_error())
}

pub(super) fn register_plan_event_handlers(
    host: &ScopedHostApi,
    plans: &PlanService,
) -> RuntimeResult<()> {
    {
        let plans_c = plans.clone();
        let host_c = host.clone();
        host.events_handle(
            TOPIC_PLAN_MODE_GET,
            Arc::new(move |env| {
                let plans_c = plans_c.clone();
                let h = host_c.clone();
                Box::pin(async move {
                    let sid = extract_validated_sid(&env)?;
                    let owner = authorize_event_session(&h, &env, &sid, &plans_c).await?;
                    Ok(json!({
                        "session_id": sid,
                        "mode": plans_c.read_mode(&sid, &owner).await.map_err(runtime_error)?.as_str(),
                    }))
                })
            }),
        )?;
    }
    {
        let plans_c = plans.clone();
        let host_c = host.clone();
        host.events_handle(
            TOPIC_PLAN_MODE_SET,
            Arc::new(move |env| {
                let plans_c = plans_c.clone();
                let h = host_c.clone();
                Box::pin(async move {
                    let sid = extract_validated_sid(&env)?;
                    let mode_raw = env
                        .payload
                        .get("mode")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let Some(parsed) = ExecutionMode::parse(mode_raw) else {
                        return Err(RuntimeError::Other(format!(
                            "invalid mode '{mode_raw}' (expected execute or plan)"
                        )));
                    };
                    let owner = authorize_event_session(&h, &env, &sid, &plans_c).await?;
                    let updated = if env.caller_superadmin && plans_c.documents.is_none() {
                        plans_c.set_mode(&sid, parsed)
                    } else {
                        plans_c
                            .change_mode(&sid, &owner, parsed)
                            .await
                            .map_err(runtime_error)?
                    };
                    if !updated {
                        if env.caller_superadmin || plans_c.documents.is_some() {
                            return Err(RuntimeError::Other(
                                "resolve the pending plan first".into(),
                            ));
                        }
                        return Err(RuntimeError::PermissionDenied {
                            plugin: PLUGIN_ID.to_string(),
                            capability: "session:tenant_isolation".to_string(),
                            reason: format!("session '{sid}' tenant ownership changed or missing"),
                        });
                    }
                    let caller = if env.caller_superadmin {
                        env.to_principal()
                    } else {
                        non_superadmin_event_principal(&env)
                    };
                    notify_owner(
                        &h,
                        &caller,
                        &owner,
                        TOPIC_PLAN_UPDATED,
                        json!({ "session_id": sid, "mode": parsed.as_str() }),
                    )
                    .await?;
                    Ok(json!({
                        "session_id": sid,
                        "mode": parsed.as_str(),
                    }))
                })
            }),
        )?;
    }
    {
        let plans_c = plans.clone();
        let host_c = host.clone();
        host.events_handle(
            TOPIC_PLAN_GET,
            Arc::new(move |env| {
                let plans_c = plans_c.clone();
                let h = host_c.clone();
                Box::pin(async move {
                    let sid = extract_validated_sid(&env)?;
                    let owner = authorize_event_session(&h, &env, &sid, &plans_c).await?;
                    Ok(json!({
                        "session_id": sid,
                        "plan": plans_c.read_plan(&sid, &owner).await.map_err(runtime_error)?,
                    }))
                })
            }),
        )?;
    }
    Ok(())
}
