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

pub(crate) async fn authorize_event_session(
    host: &ScopedHostApi,
    env: &EventEnvelope,
    sid: &str,
) -> RuntimeResult<String> {
    let caller = non_superadmin_event_principal(env);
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
                    if !env.caller_superadmin {
                        let _ = authorize_event_session(&h, &env, &sid).await?;
                    }
                    Ok(json!({
                        "session_id": sid,
                        "mode": plans_c.mode(&sid).as_str(),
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
                    if env.caller_superadmin {
                        if !plans_c.set_mode(&sid, parsed) {
                            return Err(RuntimeError::Other(
                                "resolve the pending plan first".into(),
                            ));
                        }
                        let mut sys = PrincipalContext::system();
                        sys.tenant_id = normalize_tenant_id(&env.tenant_id);
                        h.events_publish(
                            &sys,
                            TOPIC_PLAN_UPDATED,
                            json!({ "session_id": sid, "mode": parsed.as_str() }),
                        )
                        .await?;
                    } else {
                        let owner_tenant = authorize_event_session(&h, &env, &sid).await?;
                        let updated = plans_c
                            .set_mode_for_tenant(&sid, &owner_tenant, parsed)
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        if !updated {
                            return Err(RuntimeError::PermissionDenied {
                                plugin: PLUGIN_ID.to_string(),
                                capability: "session:tenant_isolation".to_string(),
                                reason: format!(
                                    "session '{sid}' tenant ownership changed or missing"
                                ),
                            });
                        }
                        let mut p = non_superadmin_event_principal(&env);
                        p.tenant_id = owner_tenant;
                        h.events_publish(
                            &p,
                            TOPIC_PLAN_UPDATED,
                            json!({ "session_id": sid, "mode": parsed.as_str() }),
                        )
                        .await?;
                    }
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
                    if !env.caller_superadmin {
                        let _ = authorize_event_session(&h, &env, &sid).await?;
                    }
                    Ok(json!({
                        "session_id": sid,
                        "plan": plans_c.get_plan(&sid),
                    }))
                })
            }),
        )?;
    }
    Ok(())
}
