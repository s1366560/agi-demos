//! Session routes authorize the caller with the agent before reading or editing.
use agistack_agent_runtime_contracts::{authorize_session_via_bus, TOPIC_AGENT_CMD_SEND};
use agistack_plan_todo_contracts::{
    ApprovePlanRequest, ExecutionModeDto, TOPIC_PLAN_APPROVED, TOPIC_PLAN_UPDATED,
};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::json;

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
                        if let Err(resp) = authorize_session_via_bus(&h, &req.principal, sid).await
                        {
                            return resp;
                        }
                        PluginHttpResponse::ok_json(&json!({ "mode": plans_c.mode(sid).as_str() }))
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
                        match plans_c.set_mode_for_tenant(&sid, &owner_tenant, parsed) {
                            Ok(true) => {}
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
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                        }
                        let _ = h
                            .events_publish(
                                &req.principal,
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
                        if let Err(resp) = authorize_session_via_bus(&h, &req.principal, sid).await
                        {
                            return resp;
                        }
                        PluginHttpResponse::ok_json(&plans_c.get_plan(sid))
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
                        let body: ApprovePlanRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let approve = body.approve;
                        let feedback = body.feedback.as_deref();
                        let doc = match plans_c.settle_plan_for_tenant(&sid, &owner_tenant, approve)
                        {
                            Ok(SettlePlanOutcome::Settled(d)) => d,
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
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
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
                        let _ = h
                            .events_publish(
                                &req.principal,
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
                        if let Err(resp) = authorize_session_via_bus(&h, &req.principal, sid).await
                        {
                            return resp;
                        }
                        PluginHttpResponse::ok_json(&todos_c.list(sid))
                    }
                }),
            )?;
        }

        Ok(())
    }
}
