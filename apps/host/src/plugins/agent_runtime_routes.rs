//! Isolated HTTP routes for `agistack.agent-runtime` under
//! `/api/v1/p/agistack.agent-runtime/*`.

use std::sync::Arc;

use agistack_api::contracts::{
    format_turn_end_reason, PendingApprovalDto, PresetSummaryDto, SendMessageResponse,
    SessionSnapshotDto,
};
use agistack_core::agent::session::SessionMetaUpdate;
use agistack_harness::PermissionPreset;
use agistack_runtime::{route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};
use uuid::Uuid;

use super::agent_runtime::{parse_approval_decision, AgentRuntimePlugin};
use super::agent_runtime_auth::{
    authorize_http_existing, ensure_or_authorize_http, map_tenant_write_http_error,
    normalize_tenant_id, paginate_session_events_response, session_missing_or_reclaimed_http,
    validate_http_workspace_root_field, validate_session_id,
};

impl AgentRuntimePlugin {
    pub(super) fn register_http_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let is_cloud = host.runtime_profile().eq_ignore_ascii_case("cloud");
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/presets",
                route_handler(move |_| {
                    let rt = Arc::clone(&h);
                    async move {
                        let list: Vec<PresetSummaryDto> = rt
                            .presets()
                            .list()
                            .into_iter()
                            .map(|p| PresetSummaryDto {
                                id: p.id.clone(),
                                name: p.name.clone(),
                                display_name: p.display_name.clone(),
                                model: p.model.clone(),
                                max_iterations: p.max_iterations,
                                can_spawn: p.can_spawn,
                                allowed_tools: p.allowed_tools.clone(),
                            })
                            .collect();
                        PluginHttpResponse::ok_json(&list)
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/permissions",
                route_handler(move |_| {
                    let rt = Arc::clone(&h);
                    async move {
                        PluginHttpResponse::ok_json(&json!({
                            "preset": rt.permission_preset().as_str()
                        }))
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "PUT",
                "/permissions",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        if !req.principal.is_platform_superadmin() {
                            return PluginHttpResponse::error(
                                403,
                                "forbidden: platform superadmin required to change global permission preset",
                            );
                        }
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let raw = body.get("preset").and_then(Value::as_str).unwrap_or("");
                        let Some(parsed) = PermissionPreset::parse(raw) else {
                            return PluginHttpResponse::error(
                                400,
                                format!("invalid preset '{raw}'"),
                            );
                        };
                        rt.set_permission_preset(parsed);
                        PluginHttpResponse::ok_json(&json!({ "preset": parsed.as_str() }))
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/sessions",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        match rt.list_session_headers().await {
                            Ok(headers) => {
                                let scoped: Vec<_> = if req.principal.is_platform_superadmin() {
                                    headers
                                } else {
                                    let caller_tenant =
                                        normalize_tenant_id(&req.principal.tenant_id);
                                    headers
                                        .into_iter()
                                        .filter(|hdr| {
                                            normalize_tenant_id(&hdr.tenant_id) == caller_tenant
                                        })
                                        .collect()
                                };
                                PluginHttpResponse::ok_json(&scoped)
                            }
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "POST",
                "/sessions",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let body = req.json_value().unwrap_or_else(|_| json!({}));
                        let title = body
                            .get("title")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let preset_id = body
                            .get("preset_id")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let workspace_root = match validate_http_workspace_root_field(
                            &body,
                            &rt,
                            is_cloud,
                            &req.principal,
                        )
                        .await
                        {
                            Ok(valid) => valid,
                            Err(resp) => return resp,
                        };
                        let session_id = match body.get("session_id") {
                            Some(Value::String(raw)) => match validate_session_id(raw) {
                                Ok(valid) => valid.to_string(),
                                Err(e) => return e.into_http_response(),
                            },
                            Some(Value::Null) | None => {
                                format!("sess-{}", &Uuid::new_v4().simple().to_string()[..12])
                            }
                            Some(_) => {
                                return PluginHttpResponse::error(
                                    400,
                                    "session_id must be a string",
                                );
                            }
                        };
                        let owner_tenant = normalize_tenant_id(&req.principal.tenant_id);
                        match rt
                            .create_session_header_if_absent_for_tenant(
                                &session_id,
                                &owner_tenant,
                                title,
                                preset_id,
                                workspace_root,
                            )
                            .await
                        {
                            Ok(true) => {
                                if let Ok(mut guard) = tenants.write() {
                                    guard.insert(session_id.clone(), owner_tenant);
                                }
                                PluginHttpResponse::ok_json(&json!({ "session_id": session_id }))
                            }
                            Ok(false) => PluginHttpResponse::error(
                                409,
                                format!("session_id '{session_id}' already exists"),
                            ),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/sessions/search",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let q = req.query_param("q").unwrap_or("");
                        let limit = req
                            .query_param("limit")
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(20);
                        let res = if req.principal.is_platform_superadmin() {
                            rt.search_sessions(q, limit).await
                        } else {
                            let caller_tenant = normalize_tenant_id(&req.principal.tenant_id);
                            rt.search_sessions_for_tenant(q, &caller_tenant, limit)
                                .await
                        };
                        match res {
                            Ok(hits) => PluginHttpResponse::ok_json(&hits),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "GET",
                "/sessions/{id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) =
                            authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                        {
                            return resp;
                        }
                        match rt.snapshot(sid).await {
                            Ok(snap) => {
                                PluginHttpResponse::ok_json(&SessionSnapshotDto::from(&snap))
                            }
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "DELETE",
                "/sessions/{id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = match validate_session_id(req.param("id").unwrap_or("")) {
                            Ok(s) => s,
                            Err(e) => return e.into_http_response(),
                        };
                        let owner_tenant = match rt.read_session_header(sid).await {
                            Ok(Some(hdr)) => {
                                let owner = normalize_tenant_id(&hdr.tenant_id);
                                if !req.principal.is_platform_superadmin()
                                    && owner != normalize_tenant_id(&req.principal.tenant_id)
                                {
                                    return PluginHttpResponse::error(
                                        403,
                                        format!("cross-tenant access denied for session '{sid}'"),
                                    );
                                }
                                owner
                            }
                            Ok(None) => {
                                return PluginHttpResponse::ok_json(
                                    &json!({ "id": sid, "deleted": false }),
                                );
                            }
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                        };
                        match rt.delete_session_for_tenant(sid, &owner_tenant).await {
                            Ok(deleted) => {
                                if deleted {
                                    if let Ok(mut guard) = tenants.write() {
                                        if guard.get(sid).map(String::as_str)
                                            == Some(owner_tenant.as_str())
                                        {
                                            guard.remove(sid);
                                        }
                                    }
                                }
                                PluginHttpResponse::ok_json(
                                    &json!({ "id": sid, "deleted": deleted }),
                                )
                            }
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "PUT",
                "/sessions/{id}/title",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let title = body.get("title").and_then(Value::as_str).unwrap_or("");
                        match rt
                            .rename_session_for_tenant(sid, &owner_tenant, title)
                            .await
                        {
                            Ok(true) => PluginHttpResponse::ok_json(&json!({ "updated": true })),
                            Ok(false) => {
                                session_missing_or_reclaimed_http(&rt, sid, &owner_tenant).await
                            }
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "PUT",
                "/sessions/{id}/meta",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant = match ensure_or_authorize_http(
                            &rt,
                            &tenants,
                            sid,
                            &req.principal,
                        )
                        .await
                        {
                            Ok(owner) => owner,
                            Err(resp) => return resp,
                        };
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let workspace_root = match validate_http_workspace_root_field(
                            &body,
                            &rt,
                            is_cloud,
                            &req.principal,
                        )
                        .await
                        {
                            Ok(valid) => valid,
                            Err(resp) => return resp,
                        };
                        let update = SessionMetaUpdate {
                            title: body
                                .get("title")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                            workspace_root,
                            pinned: body.get("pinned").and_then(Value::as_bool),
                            archived: body.get("archived").and_then(Value::as_bool),
                        };
                        match rt
                            .update_session_meta_for_tenant(sid, &owner_tenant, &update)
                            .await
                        {
                            Ok(true) => PluginHttpResponse::ok_json(&json!({ "updated": true })),
                            Ok(false) => {
                                session_missing_or_reclaimed_http(&rt, sid, &owner_tenant).await
                            }
                            Err(e) => map_tenant_write_http_error(&e, 400),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "GET",
                "/sessions/{id}/events",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) =
                            authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                        {
                            return resp;
                        }
                        match rt.load_session(sid).await {
                            Ok(log) => paginate_session_events_response(
                                log.events(),
                                req.query_param("before_seq"),
                                req.query_param("limit"),
                            ),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "GET",
                "/sessions/{id}/lineage",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        match rt.session_lineage_for_tenant(sid, &owner_tenant).await {
                            Ok(lin) => PluginHttpResponse::ok_json(&lin),
                            Err(e) => map_tenant_write_http_error(&e, 500),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "GET",
                "/sessions/{id}/export",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) =
                            authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                        {
                            return resp;
                        }
                        let fmt = req.query_param("format").unwrap_or("md");
                        match rt.export_session(sid, fmt).await {
                            Ok((ctype, content)) => PluginHttpResponse {
                                status: 200,
                                headers: [("content-type".to_string(), ctype)]
                                    .into_iter()
                                    .collect(),
                                body: content.into_bytes(),
                            },
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "POST",
                "/sessions/{id}/messages",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("").to_string();
                        let owner_tenant =
                            match ensure_or_authorize_http(&rt, &tenants, &sid, &req.principal)
                                .await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let msg = body.get("message").and_then(Value::as_str).unwrap_or("");
                        let preset = body.get("preset_id").and_then(Value::as_str);
                        let attachments: Vec<String> = body
                            .get("attachment_ids")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_string)
                                    .collect()
                            })
                            .unwrap_or_default();
                        match rt
                            .send_message_with_attachments_for_tenant(
                                &sid,
                                &owner_tenant,
                                msg,
                                preset,
                                &attachments,
                            )
                            .await
                        {
                            Ok(res) => PluginHttpResponse::ok_json(&SendMessageResponse {
                                session_id: sid,
                                turn: res.turn,
                                steps_executed: res.steps_executed,
                                reason: format_turn_end_reason(res.reason),
                                final_text: res.final_text,
                            }),
                            Err(e) => map_tenant_write_http_error(&e, 500),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "POST",
                "/sessions/{id}/steer",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let msg = body.get("message").and_then(Value::as_str).unwrap_or("");
                        match rt.steer_message_for_tenant(sid, &owner_tenant, msg).await {
                            Ok(()) => PluginHttpResponse::ok_json(&json!({ "ok": true })),
                            Err(e) => map_tenant_write_http_error(&e, 500),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "POST",
                "/sessions/{id}/cancel",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let cancelled = rt.cancel_session_for_tenant(sid, &owner_tenant).await;
                        PluginHttpResponse::ok_json(&json!({ "cancelled": cancelled }))
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "POST",
                "/sessions/{id}/fork",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let parent = req.param("id").unwrap_or("");
                        let parent_owner =
                            match authorize_http_existing(&rt, &tenants, parent, &req.principal)
                                .await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let child = match req.json_value() {
                            Ok(v) => match v.get("child_session_id") {
                                Some(Value::String(s)) => match validate_session_id(s) {
                                    Ok(valid) => valid.to_string(),
                                    Err(e) => return e.into_http_response(),
                                },
                                Some(Value::Null) | None => {
                                    format!("fork-{}", &Uuid::new_v4().simple().to_string()[..10])
                                }
                                Some(_) => {
                                    return PluginHttpResponse::error(
                                        400,
                                        "child_session_id must be a string",
                                    );
                                }
                            },
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        match rt.read_session_header(&child).await {
                            Ok(Some(_)) => {
                                return PluginHttpResponse::error(
                                    409,
                                    format!("session_id '{child}' already exists"),
                                );
                            }
                            Ok(None) => {}
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                        }
                        match rt
                            .fork_session_for_tenant(parent, &child, &parent_owner)
                            .await
                        {
                            Ok(_) => {
                                if let Ok(mut guard) = tenants.write() {
                                    guard.insert(child.clone(), parent_owner);
                                }
                                PluginHttpResponse::ok_json(&json!({ "session_id": child }))
                            }
                            Err(e) => {
                                let msg = e.to_string();
                                if msg.contains("tenant ownership changed")
                                    || msg.contains("reassigned")
                                    || msg.contains("no longer exists")
                                    || msg.contains("was deleted")
                                    || msg.contains("cannot fork missing parent session")
                                {
                                    map_tenant_write_http_error(&e, 404)
                                } else if msg.contains("cannot fork an empty session")
                                    || msg.contains("cannot fork inside an open turn boundary")
                                    || msg.contains("no longer has")
                                {
                                    PluginHttpResponse::error(409, msg)
                                } else if msg.contains("UNIQUE constraint failed")
                                    || msg.contains("already exists")
                                    || rt
                                        .read_session_header(&child)
                                        .await
                                        .ok()
                                        .flatten()
                                        .is_some()
                                {
                                    PluginHttpResponse::error(
                                        409,
                                        format!("session_id '{child}' already exists"),
                                    )
                                } else {
                                    map_tenant_write_http_error(&e, 500)
                                }
                            }
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "GET",
                "/sessions/{id}/approvals",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) =
                            authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                        {
                            return resp;
                        }
                        let list: Vec<PendingApprovalDto> = rt
                            .list_pending_approvals(sid)
                            .into_iter()
                            .map(|p| PendingApprovalDto {
                                call_id: p.call_id,
                                session_id: p.session_id,
                                tool_name: p.tool_name,
                                kind: p.kind,
                                reason: p.reason,
                                raw_arguments: p.raw_arguments,
                                options: p.options,
                                created_at_ms: p.created_at_ms,
                            })
                            .collect();
                        PluginHttpResponse::ok_json(&list)
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let tenants = Arc::clone(&self.session_tenants);
            host.routes_register(
                "POST",
                "/sessions/{id}/approvals/{call_id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, &tenants, sid, &req.principal).await
                            {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let call_id = req.param("call_id").unwrap_or("");
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let dec_raw = body.get("decision").and_then(Value::as_str).unwrap_or("");
                        let text = body.get("text").and_then(Value::as_str);
                        let Some(decision) = parse_approval_decision(dec_raw, text) else {
                            return PluginHttpResponse::error(400, "invalid approval decision");
                        };
                        match rt
                            .resolve_approval_for_tenant(sid, &owner_tenant, call_id, decision)
                            .await
                        {
                            Ok(res) => PluginHttpResponse::ok_json(&SendMessageResponse {
                                session_id: sid.to_string(),
                                turn: res.turn,
                                steps_executed: res.steps_executed,
                                reason: format_turn_end_reason(res.reason),
                                final_text: res.final_text,
                            }),
                            Err(e) => map_tenant_write_http_error(&e, 400),
                        }
                    }
                }),
            )?;
        }
        self.register_attachment_routes(host)?;
        Ok(())
    }
}
