//! Persistent multi-tenant session ownership authorization helpers for
//! `agistack.agent-runtime`.

use std::sync::Arc;

use agistack_contracts::{SessionEventDto, UploadAttachmentRequest};
use agistack_core::agent::session::SessionEventEnvelope;
use agistack_harness::HarnessRuntime;
use agistack_runtime::{
    route_handler, PluginHttpResponse, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use base64::Engine;
use serde_json::Value;

use super::agent_runtime::{AgentRuntimePlugin, AGENT_RUNTIME_PLUGIN_ID};

pub(super) fn normalize_tenant_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

const MAX_SESSION_ID_LEN: usize = 128;

pub(super) fn validate_session_id(raw: &str) -> Result<&str, SessionAuthError> {
    if raw.is_empty() {
        return Err(SessionAuthError::BadRequest(
            "session_id must not be empty".to_string(),
        ));
    }
    if raw.len() > MAX_SESSION_ID_LEN {
        return Err(SessionAuthError::BadRequest(
            "session_id must not exceed 128 bytes".to_string(),
        ));
    }
    if raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(SessionAuthError::BadRequest(
            "session_id must not contain control characters or whitespace".to_string(),
        ));
    }
    if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
        return Err(SessionAuthError::BadRequest(
            "session_id must not contain '/', '\\', or '..'".to_string(),
        ));
    }
    if raw
        .as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"tenant:"))
    {
        return Err(SessionAuthError::BadRequest(
            "session_id must not start with reserved prefix 'tenant:'".to_string(),
        ));
    }
    Ok(raw)
}

pub(super) enum SessionAuthError {
    BadRequest(String),
    NotFound(String),
    Forbidden(String),
    Internal(String),
}

impl SessionAuthError {
    pub(super) fn into_http_response(self) -> PluginHttpResponse {
        match self {
            Self::BadRequest(msg) => PluginHttpResponse::error(400, msg),
            Self::NotFound(msg) => PluginHttpResponse::error(404, msg),
            Self::Forbidden(msg) => PluginHttpResponse::error(403, msg),
            Self::Internal(msg) => PluginHttpResponse::error(500, msg),
        }
    }

    pub(super) fn into_runtime_error(self) -> RuntimeError {
        match self {
            Self::Forbidden(reason) => RuntimeError::PermissionDenied {
                plugin: AGENT_RUNTIME_PLUGIN_ID.to_string(),
                capability: "session:tenant_isolation".to_string(),
                reason,
            },
            Self::BadRequest(msg) | Self::NotFound(msg) | Self::Internal(msg) => {
                RuntimeError::Other(msg)
            }
        }
    }
}

pub(super) fn check_visibility(
    header: &agistack_core::agent::session::SessionHeader,
    caller: Option<&agistack_runtime::EventEnvelope>,
) -> Result<(), SessionAuthError> {
    use agistack_core::agent::session::SessionVisibility;
    match (&header.visibility, caller) {
        (SessionVisibility::Tenant, None) => Ok(()),
        (SessionVisibility::PluginPrivate { plugin_id, user_id }, Some(env))
            if plugin_id == &env.source_plugin
                && user_id == &env.user_id
                && header.tenant_id == env.tenant_id =>
        {
            Ok(())
        }
        _ => Err(SessionAuthError::NotFound("session not found".into())),
    }
}

/// Authorize caller access to an existing persisted session.
pub(super) async fn authorize_existing_session(
    rt: &HarnessRuntime,
    session_id: &str,
    caller_tenant: &str,
    caller_is_superadmin: bool,
    caller: Option<&agistack_runtime::EventEnvelope>,
) -> Result<String, SessionAuthError> {
    let sid = validate_session_id(session_id)?;
    let header = rt
        .read_session_header(sid)
        .await
        .map_err(|e| SessionAuthError::Internal(e.to_string()))?;
    let Some(h) = header else {
        return Err(SessionAuthError::NotFound(format!(
            "session '{sid}' not found"
        )));
    };
    check_visibility(&h, caller)?;
    let owner = normalize_tenant_id(&h.tenant_id);
    if caller_is_superadmin || owner == normalize_tenant_id(caller_tenant) {
        Ok(owner)
    } else {
        Err(SessionAuthError::Forbidden(format!(
            "cross-tenant access denied for session '{sid}'"
        )))
    }
}

/// Authorize access to a session or lazily create its persisted header owned by
/// `caller_tenant` when absent. Uses atomic `create_session_header_if_absent_for_tenant`
/// so concurrent races never overwrite existing metadata and always fail closed.
pub(super) async fn ensure_or_authorize_session(
    rt: &HarnessRuntime,
    session_id: &str,
    caller_tenant: &str,
    caller_is_superadmin: bool,
    caller: Option<&agistack_runtime::EventEnvelope>,
) -> Result<String, SessionAuthError> {
    let sid = validate_session_id(session_id)?;
    let desired = normalize_tenant_id(caller_tenant);
    if let Some(h) = rt
        .read_session_header(sid)
        .await
        .map_err(|e| SessionAuthError::Internal(e.to_string()))?
    {
        check_visibility(&h, caller)?;
        let owner = normalize_tenant_id(&h.tenant_id);
        return if caller_is_superadmin || owner == desired {
            Ok(owner)
        } else {
            Err(SessionAuthError::Forbidden(format!(
                "cross-tenant access denied for session '{sid}'"
            )))
        };
    }

    if caller.is_some() {
        return Err(SessionAuthError::NotFound("session not found".into()));
    }
    let created = rt
        .create_session_header_if_absent_for_tenant(sid, &desired, None, None, None)
        .await
        .map_err(|e| SessionAuthError::Internal(e.to_string()))?;

    if created {
        return Ok(desired);
    }

    let persisted = rt
        .read_session_header(sid)
        .await
        .map_err(|e| SessionAuthError::Internal(e.to_string()))?;
    let Some(h) = persisted else {
        return Err(SessionAuthError::NotFound(format!(
            "session '{sid}' not found"
        )));
    };
    check_visibility(&h, caller)?;
    let owner = normalize_tenant_id(&h.tenant_id);
    if caller_is_superadmin || owner == desired {
        Ok(owner)
    } else {
        Err(SessionAuthError::Forbidden(format!(
            "cross-tenant access denied for session '{sid}'"
        )))
    }
}

pub(super) async fn authorize_http_existing(
    rt: &HarnessRuntime,
    session_id: &str,
    principal: &PrincipalContext,
) -> Result<String, PluginHttpResponse> {
    validate_session_id(session_id).map_err(SessionAuthError::into_http_response)?;
    authorize_existing_session(
        rt,
        session_id,
        &principal.tenant_id,
        principal.is_platform_superadmin(),
        None,
    )
    .await
    .map_err(SessionAuthError::into_http_response)
}

pub(super) async fn ensure_or_authorize_http(
    rt: &HarnessRuntime,
    session_id: &str,
    principal: &PrincipalContext,
) -> Result<String, PluginHttpResponse> {
    validate_session_id(session_id).map_err(SessionAuthError::into_http_response)?;
    ensure_or_authorize_session(
        rt,
        session_id,
        &principal.tenant_id,
        principal.is_platform_superadmin(),
        None,
    )
    .await
    .map_err(SessionAuthError::into_http_response)
}

pub(super) async fn session_missing_or_reclaimed_http(
    rt: &HarnessRuntime,
    session_id: &str,
    expected_tenant: &str,
) -> PluginHttpResponse {
    match rt.read_session_header(session_id).await {
        Ok(Some(hdr)) if normalize_tenant_id(&hdr.tenant_id) != expected_tenant => {
            PluginHttpResponse::error(
                403,
                format!("cross-tenant access denied for session '{session_id}'"),
            )
        }
        Ok(None) => PluginHttpResponse::error(404, format!("session '{session_id}' not found")),
        Ok(Some(_)) => PluginHttpResponse::error(
            409,
            format!("session '{session_id}' was concurrently modified"),
        ),
        Err(e) => PluginHttpResponse::error(500, e.to_string()),
    }
}

pub(super) fn map_tenant_write_http_error(
    err: &agistack_core::ports::CoreError,
    default_status: u16,
) -> PluginHttpResponse {
    let msg = err.to_string();
    if msg.contains("tenant ownership changed") || msg.contains("reassigned") {
        PluginHttpResponse::error(403, msg)
    } else if msg.contains("no longer exists")
        || msg.contains("was deleted")
        || msg.contains("cannot fork missing parent session")
    {
        PluginHttpResponse::error(404, msg)
    } else if msg.contains("currently leased by another writer")
        || msg.contains("lease fence rejected")
        || msg.contains("lease expired")
    {
        PluginHttpResponse::error(409, msg)
    } else {
        PluginHttpResponse::error(default_status, msg)
    }
}

pub(super) fn map_tenant_write_runtime_error(
    err: &agistack_core::ports::CoreError,
) -> RuntimeError {
    let msg = err.to_string();
    if msg.contains("tenant ownership changed") || msg.contains("reassigned") {
        RuntimeError::PermissionDenied {
            plugin: AGENT_RUNTIME_PLUGIN_ID.to_string(),
            capability: "session:tenant_isolation".to_string(),
            reason: msg,
        }
    } else {
        RuntimeError::Other(msg)
    }
}

/// Cross-plugin helper authorizing an existing session via `TOPIC_AGENT_CMD_AUTHORIZE`
/// (`create_if_missing: false`), mapping `PermissionDenied` -> 403, missing -> 404,
/// invalid `session_id` -> 400, and unavailable runtime -> 503.
pub(super) async fn authorize_session_via_bus(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    session_id: &str,
) -> Result<String, PluginHttpResponse> {
    let sid = validate_session_id(session_id).map_err(SessionAuthError::into_http_response)?;
    match host
        .events_request(
            principal,
            agistack_harness::event_contracts::TOPIC_AGENT_CMD_AUTHORIZE,
            serde_json::json!({ "session_id": sid, "create_if_missing": false }),
        )
        .await
    {
        Ok(val) => Ok(val
            .get("tenant_id")
            .and_then(Value::as_str)
            .map(normalize_tenant_id)
            .unwrap_or_else(|| normalize_tenant_id(&principal.tenant_id))),
        Err(RuntimeError::PermissionDenied { reason, .. }) => {
            Err(PluginHttpResponse::error(403, reason))
        }
        Err(RuntimeError::Other(msg)) if msg.contains("not found") => {
            Err(PluginHttpResponse::error(404, msg))
        }
        Err(RuntimeError::Other(msg)) if msg.contains("session_id must not") => {
            Err(PluginHttpResponse::error(400, msg))
        }
        Err(err) => Err(PluginHttpResponse::error(503, err.to_string())),
    }
}

impl AgentRuntimePlugin {
    pub(super) fn register_attachment_routes(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        {
            let h = Arc::clone(&self.harness);
            host.routes_register(
                "GET",
                "/sessions/{id}/attachments",
                route_handler(move |req| {
                    let rt = Arc::clone(&h);
                    async move {
                        let sid = req.param("id").unwrap_or("");
                        if let Err(resp) = authorize_http_existing(&rt, sid, &req.principal).await {
                            return resp;
                        }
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
                        let sid = req.param("id").unwrap_or("");
                        let owner_tenant =
                            match ensure_or_authorize_http(&rt, sid, &req.principal).await {
                                Ok(owner) => owner,
                                Err(resp) => return resp,
                            };
                        let Some(store) = rt.attachments() else {
                            return PluginHttpResponse::error(503, "attachment store unavailable");
                        };
                        let body: UploadAttachmentRequest = match req.json_body() {
                            Ok(v) => v,
                            Err(e) => return PluginHttpResponse::error(400, e),
                        };
                        let bytes = match base64::engine::general_purpose::STANDARD
                            .decode(&body.data_base64)
                        {
                            Ok(b) => b,
                            Err(e) => {
                                return PluginHttpResponse::error(
                                    400,
                                    format!("invalid base64: {e}"),
                                )
                            }
                        };
                        let _turn_guard = rt.session_turn_lock(sid).await;
                        match rt.read_session_header(sid).await {
                            Ok(Some(hdr))
                                if normalize_tenant_id(&hdr.tenant_id) == owner_tenant => {}
                            Ok(Some(_)) => {
                                return PluginHttpResponse::error(
                                    403,
                                    format!("cross-tenant access denied for session '{sid}'"),
                                );
                            }
                            Ok(None) => {
                                return PluginHttpResponse::error(
                                    404,
                                    format!("session '{sid}' not found"),
                                );
                            }
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                        }
                        match store.save_bytes(sid, &body.filename, &body.mime_type, &bytes) {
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
                        let meta = match store.get_meta(id) {
                            Ok(Some(m)) => m,
                            Ok(None) => {
                                return PluginHttpResponse::error(404, "attachment not found")
                            }
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                        };
                        match rt.read_session_header(&meta.session_id).await {
                            Ok(Some(h)) if !h.visibility.is_public() => {
                                return PluginHttpResponse::error(404, "attachment not found")
                            }
                            Ok(Some(h))
                                if normalize_tenant_id(&h.tenant_id)
                                    == normalize_tenant_id(&req.principal.tenant_id) => {}
                            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
                            _ if req.principal.is_platform_superadmin() => {}
                            _ => return PluginHttpResponse::error(403, "attachment unavailable"),
                        }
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
                                    body: agistack_runtime::PluginHttpBody::Bytes(bytes),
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

fn parse_pagination_params(
    before_seq_raw: Option<&str>,
    limit_raw: Option<&str>,
) -> Result<(Option<u64>, Option<usize>), PluginHttpResponse> {
    let before_seq = match before_seq_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match raw.parse::<u64>() {
            Ok(v) => Some(v),
            Err(_) => {
                return Err(PluginHttpResponse::error(
                    400,
                    "invalid before_seq query parameter",
                ));
            }
        },
        None => None,
    };
    let limit = match limit_raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => match raw.parse::<usize>() {
            Ok(v) if v > 0 => Some(v),
            _ => {
                return Err(PluginHttpResponse::error(
                    400,
                    "invalid limit query parameter",
                ));
            }
        },
        None => None,
    };
    Ok((before_seq, limit))
}

fn build_paginated_events_response(
    events: &[SessionEventEnvelope],
    has_more: bool,
) -> PluginHttpResponse {
    let dtos: Vec<SessionEventDto> = events.iter().map(SessionEventDto::from).collect();
    let mut resp = PluginHttpResponse::ok_json(&dtos)
        .with_header("x-has-more", if has_more { "true" } else { "false" });
    if let Some(oldest) = dtos.first() {
        resp = resp.with_header("x-oldest-seq", oldest.seq.to_string());
    }
    resp
}

/// O(page) cursor pagination backed by `HarnessRuntime::snapshot()` +
/// `HarnessRuntime::load_events_range(sid, start, Some(end))` — never loads full
/// session history when `limit` is provided.
pub(super) async fn paginate_session_events_range_response(
    rt: &HarnessRuntime,
    session_id: &str,
    before_seq_raw: Option<&str>,
    limit_raw: Option<&str>,
) -> PluginHttpResponse {
    let (before_seq, limit) = match parse_pagination_params(before_seq_raw, limit_raw) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    let total_events = match rt.snapshot(session_id).await {
        Ok(snap) => snap.event_count as u64,
        Err(e) => return PluginHttpResponse::error(500, e.to_string()),
    };
    let end_excl = before_seq.map_or(total_events, |b| b.min(total_events));
    if end_excl == 0 {
        return build_paginated_events_response(&[], false);
    }
    let (start_seq, has_more) = match limit {
        Some(lim) => {
            let start = end_excl.saturating_sub(lim as u64);
            (start, start > 0)
        }
        None => (0, false),
    };
    match rt
        .load_events_range(session_id, start_seq, Some(end_excl))
        .await
    {
        Ok(page) => build_paginated_events_response(&page, has_more),
        Err(e) => PluginHttpResponse::error(500, e.to_string()),
    }
}

/// Slice `events` using optional `?before_seq=<u64>&limit=<usize>` cursor pagination
/// and attach `x-has-more` (`"true"`/`"false"`) and `x-oldest-seq` headers.
#[cfg(test)]
pub(super) fn paginate_session_events_response(
    events: &[SessionEventEnvelope],
    before_seq_raw: Option<&str>,
    limit_raw: Option<&str>,
) -> PluginHttpResponse {
    let (before_seq, limit) = match parse_pagination_params(before_seq_raw, limit_raw) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    let filtered: Vec<&SessionEventEnvelope> = match before_seq {
        Some(bound) => events.iter().filter(|e| e.seq < bound).collect(),
        None => events.iter().collect(),
    };
    let (page, has_more) = match limit {
        Some(lim) if filtered.len() > lim => (&filtered[filtered.len() - lim..], true),
        _ => (filtered.as_slice(), false),
    };
    let owned: Vec<SessionEventEnvelope> = page.iter().map(|e| (*e).clone()).collect();
    build_paginated_events_response(&owned, has_more)
}

pub(super) async fn validate_http_workspace_root_opt(
    raw_opt: Option<&str>,
    rt: &HarnessRuntime,
    is_cloud: bool,
    principal: &PrincipalContext,
) -> Result<Option<String>, PluginHttpResponse> {
    let Some(raw) = raw_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return Ok(None);
    };
    let default_ws = rt.default_workspace_root();
    let is_superadmin = principal.is_platform_superadmin();
    match tokio::task::spawn_blocking(move || {
        super::dev_workspace_auth::validate_session_workspace_root_http(
            &raw,
            default_ws.as_deref(),
            is_cloud,
            is_superadmin,
        )
    })
    .await
    {
        Ok(Ok(valid)) => Ok(Some(valid)),
        Ok(Err((status, msg))) => Err(PluginHttpResponse::error(status, msg)),
        Err(e) => Err(PluginHttpResponse::error(
            500,
            format!("workspace validation task failed: {e}"),
        )),
    }
}

#[cfg(test)]
mod pagination_tests {
    use super::*;
    use agistack_core::agent::session::{SessionEventPayload, SessionLog};

    #[test]
    fn paginate_session_events_sets_cursor_headers_and_validates_query_params() {
        let mut log = SessionLog::new("s-page");
        for i in 1..=5u32 {
            log.append(
                SessionEventPayload::TurnStart { turn: i },
                u64::from(i) * 10,
                None,
                vec![],
                "",
                false,
            )
            .unwrap();
        }
        // seqs are 0, 1, 2, 3, 4
        let page1 = paginate_session_events_response(log.events(), None, Some("2"));
        assert_eq!(page1.status, 200);
        assert_eq!(
            page1.headers.get("x-has-more").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            page1.headers.get("x-oldest-seq").map(String::as_str),
            Some("3")
        );

        let page2 = paginate_session_events_response(log.events(), Some("3"), Some("2"));
        assert_eq!(page2.status, 200);
        assert_eq!(
            page2.headers.get("x-has-more").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            page2.headers.get("x-oldest-seq").map(String::as_str),
            Some("1")
        );

        let page3 = paginate_session_events_response(log.events(), Some("1"), Some("5"));
        assert_eq!(page3.status, 200);
        assert_eq!(
            page3.headers.get("x-has-more").map(String::as_str),
            Some("false")
        );
        assert_eq!(
            page3.headers.get("x-oldest-seq").map(String::as_str),
            Some("0")
        );

        let empty = paginate_session_events_response(&[], Some("1"), Some("5"));
        assert_eq!(empty.status, 200);
        assert_eq!(
            empty.headers.get("x-has-more").map(String::as_str),
            Some("false")
        );
        assert!(!empty.headers.contains_key("x-oldest-seq"));

        assert_eq!(
            paginate_session_events_response(log.events(), Some("bad"), None).status,
            400
        );
        assert_eq!(
            paginate_session_events_response(log.events(), None, Some("0")).status,
            400
        );
    }
}
