//! Isolated HTTP routes for `agistack.agent-runtime` under
//! `/api/v1/p/agistack.agent-runtime/*`.

use std::sync::Arc;

use agistack_contracts::{
    format_turn_end_reason, CreateSessionRequest, ForkSessionRequest, PendingApprovalDto,
    PermissionPresetDto, PresetSummaryDto, RenameSessionRequest, ResolveApprovalRequest,
    SendMessageRequest, SendMessageResponse, SessionSnapshotDto, SessionSummaryDto, SteerRequest,
    UpdateSessionMetaRequest,
};
use agistack_core::agent::session::{SessionHeader, SessionMetaUpdate};
use agistack_harness::{PermissionPreset, PresetCatalog};
use agistack_plugin_sdk::native::{
    route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi,
};
use serde_json::json;
use uuid::Uuid;

use super::auth::{
    authorize_http_existing, ensure_or_authorize_http, map_tenant_write_http_error,
    normalize_tenant_id, paginate_session_events_range_response, session_missing_or_reclaimed_http,
    validate_http_workspace_root_opt, validate_session_id,
};
use super::{parse_approval_decision, AgentRuntimePlugin};

// Resolve only the recorded reference of an authorized session. The picker
// directory intentionally omits enabled presets used for internal workflows.
fn session_summary(header: SessionHeader, presets: &PresetCatalog) -> SessionSummaryDto {
    let agent_preset_available = header
        .agent_preset
        .as_deref()
        .map(|id| presets.get(id).is_some_and(|preset| preset.enabled));
    SessionSummaryDto {
        session_id: header.session_id,
        tenant_id: Some(header.tenant_id),
        format_version: Some(header.format_version),
        inherited_event_count: Some(header.inherited_event_count),
        title: header.title,
        parent_session_id: header.parent_session_id,
        agent_preset: header.agent_preset,
        agent_preset_available,
        workspace_root: header.workspace_root,
        workspace_binding: header.workspace_binding.map(Into::into),
        pinned: header.pinned,
        archived: header.archived,
        created_at_ms: header.created_at_ms,
        updated_at_ms: header.updated_at_ms,
    }
}

impl AgentRuntimePlugin {
    pub(super) fn register_http_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        self.operations.register_query(host)?;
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
                            .discoverable()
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
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        PluginHttpResponse::ok_json(&PermissionPresetDto {
                            preset: rt.permission_preset().as_str().to_string(),
                            can_change: Some(req.principal.is_platform_superadmin()),
                        })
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
                        let body: PermissionPresetDto = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let Some(parsed) = PermissionPreset::parse(&body.preset) else {
                            return PluginHttpResponse::error(
                                400,
                                format!("invalid preset '{}'", body.preset),
                            );
                        };
                        rt.set_permission_preset(parsed);
                        PluginHttpResponse::ok_json(&PermissionPresetDto {
                            preset: parsed.as_str().to_string(),
                            can_change: None,
                        })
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
                            Ok(mut headers) => {
                                let admin = req.principal.is_platform_superadmin();
                                let caller = normalize_tenant_id(&req.principal.tenant_id);
                                headers.retain(|h| {
                                    h.visibility.is_public()
                                        && (admin || normalize_tenant_id(&h.tenant_id) == caller)
                                });
                                let scoped: Vec<_> = headers
                                    .into_iter()
                                    .map(|h| session_summary(h, rt.presets()))
                                    .collect();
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
            let api = host.clone();
            host.routes_register(
                "POST",
                "/sessions",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let api = api.clone();
                    async move {
                        let body: CreateSessionRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let title = body
                            .title
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let preset_id = body
                            .preset_id
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let workspace_root = match validate_http_workspace_root_opt(
                            body.workspace_root.as_deref(),
                            &rt,
                            is_cloud,
                            &req.principal,
                        )
                        .await
                        {
                            Ok(valid) => valid,
                            Err(resp) => return resp,
                        };
                        let session_id = match body.session_id.as_deref() {
                            Some(raw) => match validate_session_id(raw) {
                                Ok(valid) => valid.to_string(),
                                Err(e) => return e.into_http_response(),
                            },
                            None => {
                                format!("sess-{}", &Uuid::new_v4().simple().to_string()[..12])
                            }
                        };
                        let owner_tenant = normalize_tenant_id(&req.principal.tenant_id);
                        let result = if let Some(selection) = body.workspace_binding {
                            let binding = match super::workspace::resolve_binding(
                                &api,
                                &req.principal,
                                selection,
                                workspace_root.as_deref(),
                            )
                            .await
                            {
                                Ok(binding) => binding,
                                Err(resp) => return resp,
                            };
                            rt.create_bound_session_if_absent(
                                &session_id,
                                &owner_tenant,
                                title,
                                preset_id,
                                binding,
                            )
                            .await
                        } else {
                            rt.create_session_header_if_absent_for_tenant(
                                &session_id,
                                &owner_tenant,
                                title,
                                preset_id,
                                workspace_root,
                            )
                            .await
                        };
                        match result {
                            Ok(true) => {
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
            host.routes_register(
                "GET",
                "/sessions/{id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) = authorize_http_existing(&rt, sid, &req.principal).await {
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
            host.routes_register(
                "DELETE",
                "/sessions/{id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = match validate_session_id(req.param("id").unwrap_or("")) {
                            Ok(s) => s,
                            Err(e) => return e.into_http_response(),
                        };
                        let owner_tenant = match rt.read_session_header(sid).await {
                            Ok(Some(h)) if !h.visibility.is_public() => {
                                return PluginHttpResponse::error(404, "session not found")
                            }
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
                            Ok(deleted) => PluginHttpResponse::ok_json(
                                &json!({ "id": sid, "deleted": deleted }),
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
                "PUT",
                "/sessions/{id}/title",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body: RenameSessionRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        match rt
                            .rename_session_for_tenant(sid, &owner_tenant, &body.title)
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
            host.routes_register(
                "PUT",
                "/sessions/{id}/meta",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match ensure_or_authorize_http(&rt, sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body: UpdateSessionMetaRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let workspace_root = match validate_http_workspace_root_opt(
                            body.workspace_root.as_deref(),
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
                                .title
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                            workspace_root,
                            pinned: body.pinned,
                            archived: body.archived,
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
            host.routes_register(
                "GET",
                "/sessions/{id}/events",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) = authorize_http_existing(&rt, sid, &req.principal).await {
                            return resp;
                        }
                        paginate_session_events_range_response(
                            &rt,
                            sid,
                            req.query_param("before_seq"),
                            req.query_param("limit"),
                        )
                        .await
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/sessions/{id}/lineage",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, sid, &req.principal).await {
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
            host.routes_register(
                "GET",
                "/sessions/{id}/export",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) = authorize_http_existing(&rt, sid, &req.principal).await {
                            return resp;
                        }
                        let fmt = req.query_param("format").unwrap_or("md");
                        match rt.export_session(sid, fmt).await {
                            Ok((ctype, content)) => {
                                PluginHttpResponse::bytes(200, ctype, content.into_bytes())
                            }
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let scoped = host.clone();
            self.operations.register_write(
                host,
                "send_message",
                "/sessions/{id}/messages",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let scoped = scoped.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("").to_string();
                        let owner_tenant =
                            match ensure_or_authorize_http(&rt, &sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body: SendMessageRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        match super::execution_router::bail_dispatch(
                            &scoped,
                            &req.principal,
                            &sid,
                            &owner_tenant,
                            &body.message,
                            body.preset_id.as_deref(),
                            &body.attachment_ids,
                        )
                        .await
                        {
                            Ok(Some(delegated)) => return PluginHttpResponse::ok_json(&delegated),
                            Err(e) => return PluginHttpResponse::error(502, e.to_string()),
                            Ok(None) => {}
                        }
                        match rt
                            .send_message_with_attachments_for_tenant(
                                &sid,
                                &owner_tenant,
                                &body.message,
                                body.preset_id.as_deref(),
                                &body.attachment_ids,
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
            let scoped = host.clone();
            self.operations.register_write(
                host,
                "steer",
                "/sessions/{id}/steer",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let scoped = scoped.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let body: SteerRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        match super::execution_router::bail_control(
                            &scoped,
                            &req.principal,
                            "steer",
                            sid,
                            &owner_tenant,
                            Some(&body.message),
                        )
                        .await
                        {
                            Ok(Some(delegated)) => return PluginHttpResponse::ok_json(&delegated),
                            Err(e) => return PluginHttpResponse::error(502, e.to_string()),
                            Ok(None) => {}
                        }
                        match rt
                            .steer_message_for_tenant(sid, &owner_tenant, &body.message)
                            .await
                        {
                            Ok(()) => PluginHttpResponse::ok_json(&json!({ "ok": true })),
                            Err(e) => map_tenant_write_http_error(&e, 500),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            let scoped = host.clone();
            self.operations.register_write(
                host,
                "cancel",
                "/sessions/{id}/cancel",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let scoped = scoped.clone();
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        match super::execution_router::bail_control(
                            &scoped,
                            &req.principal,
                            "cancel",
                            sid,
                            &owner_tenant,
                            None,
                        )
                        .await
                        {
                            Ok(Some(delegated)) => return PluginHttpResponse::ok_json(&delegated),
                            Err(e) => return PluginHttpResponse::error(502, e.to_string()),
                            Ok(None) => {}
                        }
                        let cancelled = rt.cancel_session_for_tenant(sid, &owner_tenant).await;
                        PluginHttpResponse::ok_json(&json!({ "cancelled": cancelled }))
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "POST",
                "/sessions/{id}/fork",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let parent = req.param("id").unwrap_or("");
                        let parent_owner =
                            match authorize_http_existing(&rt, parent, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let fork_req: ForkSessionRequest = match req.json_body_or_default() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let child = match fork_req.child_session_id.as_deref() {
                            Some(s) => match validate_session_id(s) {
                                Ok(valid) => valid.to_string(),
                                Err(e) => return e.into_http_response(),
                            },
                            None => {
                                format!("fork-{}", &Uuid::new_v4().simple().to_string()[..10])
                            }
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
                            Ok(_) => PluginHttpResponse::ok_json(&json!({ "session_id": child })),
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
            host.routes_register(
                "GET",
                "/sessions/{id}/approvals",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) = authorize_http_existing(&rt, sid, &req.principal).await {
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
            self.operations.register_write(
                host,
                "resolve_approval",
                "/sessions/{id}/approvals/{call_id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match authorize_http_existing(&rt, sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let call_id = req.param("call_id").unwrap_or("");
                        let body: ResolveApprovalRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let Some(decision) =
                            parse_approval_decision(&body.decision, body.text.as_deref())
                        else {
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

#[cfg(test)]
#[path = "routes_tests.rs"]
mod tests;
