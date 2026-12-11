//! Isolated HTTP routes for `agistack.agent-runtime` under
//! `/api/v1/p/agistack.agent-runtime/*`.

use std::sync::Arc;

use agistack_api::contracts::{
    format_turn_end_reason, PendingApprovalDto, PresetSummaryDto, SendMessageResponse,
    SessionEventDto, SessionSnapshotDto,
};
use agistack_core::agent::session::SessionMetaUpdate;
use agistack_harness::PermissionPreset;
use agistack_runtime::{route_handler, PluginHttpResponse, RuntimeResult, ScopedHostApi};
use base64::Engine;
use serde_json::{json, Value};
use uuid::Uuid;

use super::agent_runtime::{parse_approval_decision, AgentRuntimePlugin};

impl AgentRuntimePlugin {
    pub(super) fn register_http_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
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
                route_handler(move |_| {
                    let rt = Arc::clone(&h);
                    async move {
                        match rt.list_session_headers().await {
                            Ok(headers) => PluginHttpResponse::ok_json(&headers),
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
                        let workspace_root = body
                            .get("workspace_root")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        let session_id =
                            format!("sess-{}", &Uuid::new_v4().simple().to_string()[..12]);
                        if let Ok(mut guard) = tenants.write() {
                            guard.insert(session_id.clone(), req.principal.tenant_id.clone());
                        }
                        let _ = rt
                            .create_session_header(&session_id, title, preset_id, workspace_root)
                            .await;
                        PluginHttpResponse::ok_json(&json!({ "session_id": session_id }))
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
                        match rt.search_sessions(q, limit).await {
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
                        let sid = req.param("id").unwrap_or("default");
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
                        let sid = req.param("id").unwrap_or("");
                        match rt.delete_session(sid).await {
                            Ok(deleted) => {
                                if let Ok(mut guard) = tenants.write() {
                                    guard.remove(sid);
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
            host.routes_register(
                "PUT",
                "/sessions/{id}/title",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let title = body.get("title").and_then(Value::as_str).unwrap_or("");
                        match rt.rename_session(sid, title).await {
                            Ok(ok) => PluginHttpResponse::ok_json(&json!({ "updated": ok })),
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
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let update = SessionMetaUpdate {
                            title: body
                                .get("title")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                            workspace_root: body
                                .get("workspace_root")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string),
                            pinned: body.get("pinned").and_then(Value::as_bool),
                            archived: body.get("archived").and_then(Value::as_bool),
                        };
                        match rt.update_session_meta(sid, &update).await {
                            Ok(ok) => PluginHttpResponse::ok_json(&json!({ "updated": ok })),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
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
                        let sid = req.param("id").unwrap_or("default");
                        match rt.load_session(sid).await {
                            Ok(log) => {
                                let dtos: Vec<SessionEventDto> =
                                    log.events().iter().map(SessionEventDto::from).collect();
                                PluginHttpResponse::ok_json(&dtos)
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
                "GET",
                "/sessions/{id}/lineage",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        match rt.session_lineage(sid).await {
                            Ok(lin) => PluginHttpResponse::ok_json(&lin),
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
                "/sessions/{id}/export",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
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
                        let sid = req.param("id").unwrap_or("default").to_string();
                        if let Ok(mut guard) = tenants.write() {
                            guard.insert(sid.clone(), req.principal.tenant_id.clone());
                        }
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
                            .send_message_with_attachments(&sid, msg, preset, &attachments)
                            .await
                        {
                            Ok(res) => PluginHttpResponse::ok_json(&SendMessageResponse {
                                session_id: sid,
                                turn: res.turn,
                                steps_executed: res.steps_executed,
                                reason: format_turn_end_reason(res.reason),
                                final_text: res.final_text,
                            }),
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
                "/sessions/{id}/steer",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    let tenants = Arc::clone(&tenants);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        if let Ok(mut guard) = tenants.write() {
                            guard.insert(sid.to_string(), req.principal.tenant_id.clone());
                        }
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let msg = body.get("message").and_then(Value::as_str).unwrap_or("");
                        match rt.steer_message(sid, msg).await {
                            Ok(()) => PluginHttpResponse::ok_json(&json!({ "ok": true })),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "POST",
                "/sessions/{id}/cancel",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        let cancelled = rt.cancel_session(sid).await;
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
                        let parent = req.param("id").unwrap_or("default");
                        let child = req
                            .json_value()
                            .ok()
                            .and_then(|v| {
                                v.get("child_session_id")
                                    .and_then(Value::as_str)
                                    .map(str::to_string)
                            })
                            .unwrap_or_else(|| {
                                format!("fork-{}", &Uuid::new_v4().simple().to_string()[..10])
                            });
                        if let Ok(mut guard) = tenants.write() {
                            guard.insert(child.clone(), req.principal.tenant_id.clone());
                        }
                        match rt.fork_session(parent, &child).await {
                            Ok(_) => PluginHttpResponse::ok_json(&json!({ "session_id": child })),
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
                "/sessions/{id}/approvals",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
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
                        let sid = req.param("id").unwrap_or("default");
                        if let Ok(mut guard) = tenants.write() {
                            guard.insert(sid.to_string(), req.principal.tenant_id.clone());
                        }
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
                        match rt.resolve_approval(sid, call_id, decision).await {
                            Ok(res) => PluginHttpResponse::ok_json(&SendMessageResponse {
                                session_id: sid.to_string(),
                                turn: res.turn,
                                steps_executed: res.steps_executed,
                                reason: format_turn_end_reason(res.reason),
                                final_text: res.final_text,
                            }),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/sessions/{id}/attachments",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        let Some(store) = rt.attachments() else {
                            return PluginHttpResponse::ok_json(&Vec::<Value>::new());
                        };
                        match store.list_for_session(sid) {
                            Ok(list) => PluginHttpResponse::ok_json(&list),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "POST",
                "/sessions/{id}/attachments",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("default");
                        let Some(store) = rt.attachments() else {
                            return PluginHttpResponse::error(503, "attachment store unavailable");
                        };
                        let body = match req.json_value() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let filename = body
                            .get("filename")
                            .and_then(Value::as_str)
                            .unwrap_or("attachment.bin");
                        let mime_type = body
                            .get("mime_type")
                            .and_then(Value::as_str)
                            .unwrap_or("application/octet-stream");
                        let b64 = body
                            .get("data_base64")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let bytes = match base64::engine::general_purpose::STANDARD.decode(b64) {
                            Ok(b) => b,
                            Err(e) => {
                                return PluginHttpResponse::error(
                                    400,
                                    format!("invalid base64: {e}"),
                                )
                            }
                        };
                        match store.save_bytes(sid, filename, mime_type, &bytes) {
                            Ok(meta) => PluginHttpResponse::ok_json(&meta),
                            Err(e) => PluginHttpResponse::error(400, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/attachments/{id}",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let id = req.param("id").unwrap_or("");
                        let Some(store) = rt.attachments() else {
                            return PluginHttpResponse::error(404, "not found");
                        };
                        match store.read_bytes(id) {
                            Ok(Some((meta, bytes))) => {
                                let safe_name: String = meta
                                    .filename
                                    .chars()
                                    .filter(|c| !matches!(c, '"' | '\\' | '\r' | '\n'))
                                    .collect();
                                let inline_safe = matches!(
                                    meta.mime_type.as_str(),
                                    "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                                );
                                let disposition = if inline_safe {
                                    format!("inline; filename=\"{safe_name}\"")
                                } else {
                                    format!("attachment; filename=\"{safe_name}\"")
                                };
                                PluginHttpResponse {
                                    status: 200,
                                    headers: [
                                        ("content-type".to_string(), meta.mime_type),
                                        (
                                            "x-content-type-options".to_string(),
                                            "nosniff".to_string(),
                                        ),
                                        ("content-disposition".to_string(), disposition),
                                        (
                                            "content-security-policy".to_string(),
                                            "sandbox; default-src 'none'".to_string(),
                                        ),
                                    ]
                                    .into_iter()
                                    .collect(),
                                    body: bytes,
                                }
                            }
                            Ok(None) => PluginHttpResponse::error(404, "attachment not found"),
                            Err(e) => PluginHttpResponse::error(500, e.to_string()),
                        }
                    }
                }),
            )?;
        }
        Ok(())
    }
}
