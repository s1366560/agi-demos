//! Session routes authorize the caller with the agent before reading or editing.
use agistack_agent_runtime_contracts::{authorize_session_via_bus, TOPIC_AGENT_CMD_SEND};
use agistack_plan_todo_contracts::{
    ApprovePlanRequest, ExecutionModeDto, TOPIC_PLAN_APPROVED, TOPIC_PLAN_UPDATED,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpRequest, PluginHttpResponse, RuntimeError, RuntimeResult,
    ScopedHostApi,
};
use serde_json::json;

use crate::events::notify_owner;
use crate::service::scoped::http_error;
use crate::{ExecutionMode, PlanTodoPlugin, SettlePlanOutcome};

impl PlanTodoPlugin {
    pub(crate) fn register_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let plans = self.plans.clone();
            let host_c = host.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/mode",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner = match authorize_session_via_bus(&h, &req.principal, sid).await {
                            Ok(owner) => owner,
                            Err(resp) => return resp,
                        };
                        match plans_c.read_mode(sid, &owner).await {
                            Ok(mode) => {
                                PluginHttpResponse::ok_json(&json!({ "mode": mode.as_str() }))
                            }
                            Err(e) => http_error(e),
                        }
                    }
                }),
            )?;
        }
        {
            let plans = self.plans.clone();
            let host_c = host.clone();
            host.routes_register(
                "PUT",
                "/sessions/{id}/mode",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("").to_string();
                        let owner_tenant =
                            match authorize_session_via_bus(&h, &req.principal, &sid).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body: ExecutionModeDto = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let Some(parsed) = ExecutionMode::parse(&body.mode) else {
                            return PluginHttpResponse::error(
                                400,
                                format!(
                                    "invalid mode '{}', expected 'execute' or 'plan'",
                                    body.mode
                                ),
                            );
                        };
                        match plans_c.change_mode(&sid, &owner_tenant, parsed).await {
                            Ok(true) => {}
                            Ok(false) if plans_c.documents.is_some() => {
                                return PluginHttpResponse::error(
                                    409,
                                    "resolve the pending plan first",
                                );
                            }
                            Ok(false) => {
                                return match authorize_session_via_bus(&h, &req.principal, &sid)
                                    .await
                                {
                                    Err(resp) => resp,
                                    Ok(_) => PluginHttpResponse::error(
                                        409,
                                        format!("session '{sid}' was concurrently modified"),
                                    ),
                                };
                            }
                            Err(e) => return http_error(e),
                        }
                        let _ = notify_owner(
                            &h,
                            &req.principal,
                            &owner_tenant,
                            TOPIC_PLAN_UPDATED,
                            json!({ "session_id": sid, "mode": parsed.as_str() }),
                        )
                        .await;
                        PluginHttpResponse::ok_json(&json!({ "mode": parsed.as_str() }))
                    }
                }),
            )?;
        }
        {
            let plans = self.plans.clone();
            let host_c = host.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/plan",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner = match authorize_session_via_bus(&h, &req.principal, sid).await {
                            Ok(owner) => owner,
                            Err(resp) => return resp,
                        };
                        if req.query_param("legacy") == Some("1") {
                            if owner != req.principal.tenant_id {
                                return PluginHttpResponse::error(
                                    403,
                                    "legacy export requires matching tenant",
                                );
                            }
                            return legacy_export(&h, &req, sid, false).await;
                        }
                        match plans_c.read_plan(sid, &owner).await {
                            Ok(data) => PluginHttpResponse::ok_json(&data),
                            Err(e) => http_error(e),
                        }
                    }
                }),
            )?;
        }
        {
            let plans = self.plans.clone();
            let host_c = host.clone();
            host.routes_register(
                "POST",
                "/sessions/{id}/plan/approve",
                route_handler(move |req| {
                    let plans_c = plans.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("").to_string();
                        let owner_tenant = match authorize_session_via_bus(&h, &req.principal, &sid)
                            .await
                        {
                            Ok(owner) => owner,
                            Err(resp) => return resp,
                        };
                        let body: ApprovePlanRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let approve = body.approve;
                        let feedback = body.feedback.as_deref();
                        let doc = match plans_c.settle(&sid, &owner_tenant, body.version, approve).await
                        {
                            Ok(SettlePlanOutcome::Settled(d)) => d,
                            Ok(SettlePlanOutcome::StalePlan) => return PluginHttpResponse::error(409,"plan changed or already settled"),
                            Ok(SettlePlanOutcome::NoSubmittedPlan) => {
                                if let Err(resp) =
                                    authorize_session_via_bus(&h, &req.principal, &sid).await
                                {
                                    return resp;
                                }
                                return PluginHttpResponse::error(
                                    400,
                                    format!("no submitted plan for session '{sid}'"),
                                );
                            }
                            Ok(SettlePlanOutcome::SessionOwnershipMismatch) => {
                                return match authorize_session_via_bus(&h, &req.principal, &sid)
                                    .await
                                {
                                    Err(resp) => resp,
                                    Ok(_) => PluginHttpResponse::error(
                                        409,
                                        format!("session '{sid}' was concurrently modified"),
                                    ),
                                };
                            }
                            Err(e) => return http_error(e),
                        };
                        let resume_prompt = if approve {
                            format!(
                                "Plan approved. Proceed with executing the plan '{}'.",
                                doc.title
                            )
                        } else {
                            format!(
                                "Plan was rejected with feedback: {}. Revise the plan and resubmit.",
                                feedback.unwrap_or("please revise")
                            )
                        };
                        let turn = match h
                            .events_request(
                                &req.principal,
                                TOPIC_AGENT_CMD_SEND,
                                json!({
                                    "session_id": sid,
                                    "message": resume_prompt,
                                    "require_existing": true,
                                }),
                            )
                            .await
                        {
                            Ok(val) => val,
                            Err(RuntimeError::PermissionDenied { reason, .. }) => {
                                return PluginHttpResponse::error(403, reason);
                            }
                            Err(RuntimeError::Other(msg))
                                if msg.contains("not found")
                                    || msg.contains("was deleted")
                                    || msg.contains("no longer exists") =>
                            {
                                return PluginHttpResponse::error(404, msg);
                            }
                            Err(e) => json!({ "error": e.to_string() }),
                        };
                        let _ = notify_owner(
                                &h,
                                &req.principal,
                                &owner_tenant,
                                TOPIC_PLAN_APPROVED,
                                json!({ "session_id": sid, "approved": approve, "plan": doc }),
                            )
                            .await;
                        PluginHttpResponse::ok_json(&json!({ "plan": doc, "turn": turn }))
                    }
                }),
            )?;
        }
        {
            let todos = self.todos.clone();
            let host_c = host.clone();
            host.routes_register(
                "GET",
                "/sessions/{id}/todos",
                route_handler(move |req| {
                    let todos_c = todos.clone();
                    let h = host_c.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner = match authorize_session_via_bus(&h, &req.principal, sid).await {
                            Ok(owner) => owner,
                            Err(resp) => return resp,
                        };
                        if req.query_param("legacy") == Some("1") {
                            if owner != req.principal.tenant_id {
                                return PluginHttpResponse::error(
                                    403,
                                    "legacy export requires matching tenant",
                                );
                            }
                            return legacy_export(&h, &req, sid, true).await;
                        }
                        match todos_c.read_items(sid, &owner).await {
                            Ok(data) => PluginHttpResponse::ok_json(&data),
                            Err(e) => http_error(e),
                        }
                    }
                }),
            )?;
        }

        Ok(())
    }
}

// The old KV model had tenant-wide visibility. Never treat a reused session
// identifier as proof that a normal user may inspect the previous contents.
async fn legacy_export(
    host: &ScopedHostApi,
    req: &PluginHttpRequest,
    sid: &str,
    todos: bool,
) -> PluginHttpResponse {
    let principal = &req.principal;
    if !principal.is_platform_superadmin() {
        return PluginHttpResponse::error(403, "legacy export requires platform administrator");
    }
    let key = if todos {
        format!("todos:{sid}")
    } else {
        format!("plan:{sid}")
    };
    let raw = match host.storage_get(&principal.tenant_id, &key).await {
        Ok(Some(raw)) => raw,
        Ok(None) => return PluginHttpResponse::error(404, "legacy record not found"),
        Err(_) => return PluginHttpResponse::error(503, "legacy storage unavailable"),
    };
    let result = if todos {
        serde_json::from_value::<Vec<crate::TodoItem>>(raw)
            .ok()
            .map(|items| PluginHttpResponse::ok_json(&items))
    } else {
        serde_json::from_value::<crate::PersistedPlanState>(raw)
            .ok()
            .filter(|row| {
                row.session_id == sid && row.plan.as_ref().is_none_or(|doc| doc.session_id == sid)
            })
            .map(|row| PluginHttpResponse::ok_json(&row))
    };
    result
        .unwrap_or_else(|| PluginHttpResponse::error(503, "invalid legacy record"))
        .with_header("Cache-Control", "no-store")
}
