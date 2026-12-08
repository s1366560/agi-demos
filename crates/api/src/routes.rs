//! Unified REST/RPC HTTP routes for cloud, desktop, and headless hosts.

use std::collections::BTreeMap;
use std::time::Instant;

use agistack_core::model::Memory;
use agistack_harness::PermissionPreset;
use agistack_mcp::{McpServerConfig, McpTransportConfig};
use agistack_runtime::SchedulePort;
use agistack_vault_auth::{mint_api_key, sign_session_token, AuthClaims, TenantRole};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tower_http::cors::{Any, CorsLayer};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

use crate::contracts::{
    format_turn_end_reason, AddMcpServerRequest, AuthLoginRequest, AuthLoginResponse,
    CreateMemoryRequest, CreateSessionRequest, CreateSessionResponse, ForkSessionRequest,
    GraphEdgeDto, GraphNodeDto, GraphSliceDto, HealthResponse, McpServerSummaryDto, MemoryItemDto,
    MintApiKeyRequest, MintApiKeyResponse, PendingApprovalDto, PermissionPresetDto,
    PresetSummaryDto, ResolveApprovalRequest, ScheduleDto, SendMessageRequest, SendMessageResponse,
    SessionEventDto, SessionSnapshotDto, SettingsNamespaceDto, SteerRequest,
};
use crate::routes_dev::dev_api_routes;
use crate::state::ApiState;
use crate::terminal_ws::terminal_ws_handler;
use crate::ws::{parse_approval_decision, ws_handler};

pub fn build_router(state: ApiState, static_web_dir: Option<std::path::PathBuf>) -> Router {
    let api_routes = Router::new()
        .route("/profile", get(get_profile))
        .route("/auth/login", post(auth_login))
        .route("/auth/api-keys", post(create_api_key))
        .route("/presets", get(list_presets))
        .route(
            "/permissions",
            get(get_permission_preset).put(set_permission_preset),
        )
        .route("/sessions", get(list_sessions).post(create_session))
        .route("/sessions/{id}/snapshot", get(get_session_snapshot))
        .route("/sessions/{id}/events", get(get_session_events))
        .route("/sessions/{id}/messages", post(send_message))
        .route("/sessions/{id}/steer", post(steer_session))
        .route("/sessions/{id}/cancel", post(cancel_session))
        .route("/sessions/{id}/fork", post(fork_session))
        .route("/sessions/{id}/approvals", get(list_session_approvals))
        .route(
            "/sessions/{id}/approvals/{call_id}",
            post(resolve_session_approval),
        )
        .route("/memories", get(list_memories).post(create_memory))
        .route("/memories/{id}", delete(delete_memory))
        .route("/graph", get(get_graph_slice))
        .route("/schedules", get(list_schedules).post(create_schedule))
        .route("/schedules/{id}", delete(cancel_schedule))
        .route("/mcp/servers", get(list_mcp_servers).post(add_mcp_server))
        .route("/mcp/servers/{name}", delete(delete_mcp_server))
        .route("/mcp/servers/{name}/reload", post(reload_mcp_server))
        .route("/settings", get(list_settings))
        .route("/settings/{namespace}", put(update_settings))
        .route(
            "/telemetry/sessions/{id}/export",
            get(export_session_telemetry),
        )
        .merge(dev_api_routes())
        .layer(middleware::from_fn_with_state(state.clone(), ipc_guard));

    let mut router = Router::new()
        .route("/health", get(health))
        .route("/api/v1/ws", get(ws_handler))
        .route("/api/v1/terminals/{id}/ws", get(terminal_ws_handler))
        .nest("/api/v1", api_routes)
        .layer(middleware::from_fn(trace_layer))
        .layer(
            CorsLayer::new()
                .allow_origin(Any)
                .allow_methods(Any)
                .allow_headers(Any),
        )
        .with_state(state);

    if let Some(dir) = static_web_dir {
        let index = dir.join("index.html");
        router =
            router.fallback_service(ServeDir::new(dir).not_found_service(ServeFile::new(index)));
    }

    router
}

async fn trace_layer(request: axum::extract::Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let incoming_tp = request
        .headers()
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (traceparent, trace_id) = match incoming_tp {
        Some(tp) => {
            let tid = tp
                .split('-')
                .nth(1)
                .filter(|s| s.len() == 32)
                .map(str::to_string)
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
            (tp, tid)
        }
        None => {
            let tid = Uuid::new_v4().simple().to_string();
            let sid = &Uuid::new_v4().simple().to_string()[..16];
            (format!("00-{tid}-{sid}-01"), tid)
        }
    };

    let mut response = next.run(request).await;
    let latency_ms = started.elapsed().as_millis() as u64;
    tracing::debug!(
        target: "agistack.http.trace",
        trace_id = %trace_id,
        method = %method,
        path = %path,
        status = response.status().as_u16(),
        latency_ms = latency_ms,
        "http request settled"
    );

    if let Ok(val) = HeaderValue::from_str(&trace_id) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-trace-id"), val);
    }
    if let Ok(val) = HeaderValue::from_str(&traceparent) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("traceparent"), val);
    }
    response
}

async fn ipc_guard(
    State(state): State<ApiState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let auth_hdr = headers.get("authorization").and_then(|v| v.to_str().ok());
    let ipc_hdr = headers
        .get("x-agistack-ipc-secret")
        .and_then(|v| v.to_str().ok());
    let api_key_hdr = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let path = request.uri().path();
    if !state.authorize_request(auth_hdr, ipc_hdr, api_key_hdr, None, path) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "missing or invalid credentials" })),
        )
            .into_response();
    }
    next.run(request).await
}

async fn health(State(state): State<ApiState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".into(),
        profile: state.profile.clone(),
        version: env!("CARGO_PKG_VERSION").into(),
        active_seams: state
            .runtime
            .active_seams()
            .into_iter()
            .map(str::to_string)
            .collect(),
    })
}

async fn get_profile(State(state): State<ApiState>) -> Json<HealthResponse> {
    health(State(state)).await
}

async fn auth_login(
    State(state): State<ApiState>,
    Json(req): Json<AuthLoginRequest>,
) -> Result<Json<AuthLoginResponse>, (StatusCode, Json<Value>)> {
    if req.email.trim().is_empty() || req.password.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "email and password are required" })),
        ));
    }
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let claims = AuthClaims {
        user_id: format!("usr-{}", Uuid::new_v4()),
        tenant_id: "default".into(),
        email: req.email.trim().to_lowercase(),
        role: TenantRole::Owner,
        session_id: format!("auth-{}", Uuid::new_v4()),
        issued_at_secs: now_secs,
        expires_at_secs: now_secs + 86_400,
    };
    let token = sign_session_token(&claims, &state.jwt_secret).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(AuthLoginResponse {
        token,
        email: claims.email,
        tenant_id: claims.tenant_id,
        role: "owner".into(),
    }))
}

async fn create_api_key(
    State(state): State<ApiState>,
    Json(req): Json<MintApiKeyRequest>,
) -> Result<Json<MintApiKeyResponse>, (StatusCode, Json<Value>)> {
    let label = req.label.trim().to_string();
    if label.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "api key label is required" })),
        ));
    }
    let role = match req
        .role
        .as_deref()
        .unwrap_or("member")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "owner" => TenantRole::Owner,
        "admin" => TenantRole::Admin,
        "viewer" => TenantRole::Viewer,
        _ => TenantRole::Member,
    };
    let role_str = match role {
        TenantRole::Owner => "owner",
        TenantRole::Admin => "admin",
        TenantRole::Member => "member",
        TenantRole::Viewer => "viewer",
    };
    let minted = mint_api_key();
    let key_id = format!("key-{}", &Uuid::new_v4().to_string()[..12]);
    state.register_api_key(key_id.clone(), minted.key_hash, role);
    Ok(Json(MintApiKeyResponse {
        key_id,
        prefix: minted.key_prefix,
        plaintext_key: minted.plaintext_once,
        label,
        role: role_str.into(),
    }))
}

async fn list_presets(State(state): State<ApiState>) -> Json<Vec<PresetSummaryDto>> {
    Json(
        state
            .harness
            .presets()
            .list()
            .into_iter()
            .map(PresetSummaryDto::from)
            .collect(),
    )
}

async fn list_sessions(
    State(state): State<ApiState>,
) -> Result<Json<Vec<String>>, (StatusCode, Json<Value>)> {
    state
        .harness
        .list_sessions()
        .await
        .map(Json)
        .map_err(internal_err)
}

async fn create_session(Json(_req): Json<CreateSessionRequest>) -> Json<CreateSessionResponse> {
    Json(CreateSessionResponse {
        session_id: format!("sess-{}", Uuid::new_v4()),
    })
}

async fn get_session_snapshot(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<SessionSnapshotDto>, (StatusCode, Json<Value>)> {
    let snap = state.harness.snapshot(&id).await.map_err(internal_err)?;
    Ok(Json(SessionSnapshotDto::from(&snap)))
}

async fn get_session_events(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Vec<SessionEventDto>>, (StatusCode, Json<Value>)> {
    let log = state
        .harness
        .load_session(&id)
        .await
        .map_err(internal_err)?;
    Ok(Json(
        log.events().iter().map(SessionEventDto::from).collect(),
    ))
}

async fn send_message(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> Result<Json<SendMessageResponse>, (StatusCode, Json<Value>)> {
    let res = state
        .harness
        .send_message_with_attachments(
            &id,
            &req.message,
            req.preset_id.as_deref(),
            &req.attachment_ids,
        )
        .await
        .map_err(internal_err)?;
    Ok(Json(SendMessageResponse {
        session_id: id,
        turn: res.turn,
        steps_executed: res.steps_executed,
        reason: format_turn_end_reason(res.reason),
        final_text: res.final_text,
    }))
}

async fn steer_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(req): Json<SteerRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state
        .harness
        .steer_message(&id, &req.message)
        .await
        .map_err(internal_err)?;
    Ok(Json(json!({ "ok": true })))
}

async fn cancel_session(State(state): State<ApiState>, Path(id): Path<String>) -> Json<Value> {
    let cancelled = state.harness.cancel_session(&id).await;
    Json(json!({ "cancelled": cancelled }))
}

async fn fork_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(req): Json<ForkSessionRequest>,
) -> Result<Json<CreateSessionResponse>, (StatusCode, Json<Value>)> {
    let child_id = req
        .child_session_id
        .unwrap_or_else(|| format!("sess-{}", Uuid::new_v4()));
    let _ = state
        .harness
        .fork_session(&id, &child_id)
        .await
        .map_err(internal_err)?;
    Ok(Json(CreateSessionResponse {
        session_id: child_id,
    }))
}

#[derive(Deserialize)]
struct ProjectQuery {
    #[serde(default = "default_project_id")]
    project_id: String,
    #[serde(default)]
    q: Option<String>,
}

fn default_project_id() -> String {
    "default".to_string()
}

async fn list_memories(
    State(state): State<ApiState>,
    Query(query): Query<ProjectQuery>,
) -> Result<Json<Vec<MemoryItemDto>>, (StatusCode, Json<Value>)> {
    let Some(repo) = &state.memories else {
        return Ok(Json(Vec::new()));
    };
    let rows = match query.q.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(needle) => repo
            .search_by_project(&query.project_id, needle, 100)
            .await
            .map_err(internal_err)?,
        None => repo
            .list_by_project(&query.project_id, 100, 0)
            .await
            .map_err(internal_err)?,
    };
    Ok(Json(rows.into_iter().map(MemoryItemDto::from).collect()))
}

async fn create_memory(
    State(state): State<ApiState>,
    Json(req): Json<CreateMemoryRequest>,
) -> Result<Json<MemoryItemDto>, (StatusCode, Json<Value>)> {
    let repo = state.memories.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "memory store not configured" })),
        )
    })?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    let mem = Memory {
        id: format!("mem-{}", Uuid::new_v4()),
        project_id: req.project_id,
        title: req.title,
        content: req.content,
        author_id: "user".into(),
        content_type: "text".into(),
        tags: req.tags,
        entities: Vec::new(),
        version: 1,
        status: "active".into(),
        created_at_ms: now_ms,
        embedding: None,
    };
    let saved = repo.save(mem).await.map_err(internal_err)?;
    Ok(Json(MemoryItemDto::from(saved)))
}

async fn delete_memory(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let Some(repo) = &state.memories else {
        return Ok(Json(json!({ "deleted": false })));
    };
    let deleted = repo.delete(&id).await.map_err(internal_err)?;
    Ok(Json(json!({ "deleted": deleted })))
}

async fn get_graph_slice(
    State(state): State<ApiState>,
    Query(query): Query<ProjectQuery>,
) -> Result<Json<GraphSliceDto>, (StatusCode, Json<Value>)> {
    let Some(graph) = &state.graph else {
        return Ok(Json(GraphSliceDto {
            project_id: query.project_id,
            nodes: Vec::new(),
            edges: Vec::new(),
        }));
    };
    let (entities, rels) = graph
        .project_slice(&query.project_id)
        .await
        .map_err(internal_err)?;
    Ok(Json(GraphSliceDto {
        project_id: query.project_id,
        nodes: entities.into_iter().map(GraphNodeDto::from).collect(),
        edges: rels.into_iter().map(GraphEdgeDto::from).collect(),
    }))
}

#[derive(Deserialize)]
struct ScopeQuery {
    #[serde(default = "default_project_id")]
    scope_id: String,
}

async fn list_schedules(
    State(state): State<ApiState>,
    Query(query): Query<ScopeQuery>,
) -> Result<Json<Vec<ScheduleDto>>, (StatusCode, Json<Value>)> {
    let items = state
        .harness
        .schedules()
        .list_schedules(&query.scope_id)
        .await
        .map_err(internal_err)?;
    Ok(Json(items.into_iter().map(ScheduleDto::from).collect()))
}

async fn create_schedule(
    State(state): State<ApiState>,
    Query(query): Query<ScopeQuery>,
    Json(payload): Json<Value>,
) -> Result<Json<ScheduleDto>, (StatusCode, Json<Value>)> {
    let item = state
        .harness
        .schedules()
        .create_schedule(&query.scope_id, payload)
        .await
        .map_err(internal_err)?;
    Ok(Json(ScheduleDto::from(item)))
}

async fn cancel_schedule(
    State(state): State<ApiState>,
    Query(query): Query<ScopeQuery>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let ok = state
        .harness
        .schedules()
        .cancel_schedule(&query.scope_id, &id)
        .await
        .map_err(internal_err)?;
    Ok(Json(json!({ "cancelled": ok })))
}

async fn get_permission_preset(State(state): State<ApiState>) -> Json<PermissionPresetDto> {
    Json(PermissionPresetDto {
        preset: state.harness.permission_preset().as_str().to_string(),
    })
}

async fn set_permission_preset(
    State(state): State<ApiState>,
    Json(req): Json<PermissionPresetDto>,
) -> Result<Json<PermissionPresetDto>, (StatusCode, Json<Value>)> {
    let parsed = PermissionPreset::parse(&req.preset).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!(
                    "invalid permission preset '{}' (expected read_only|workspace_write|full_access)",
                    req.preset
                )
            })),
        )
    })?;
    state.harness.set_permission_preset(parsed);
    let _ = state
        .runtime
        .settings()
        .update("permissions", json!({ "preset": parsed.as_str() }));
    Ok(Json(PermissionPresetDto {
        preset: parsed.as_str().to_string(),
    }))
}

async fn list_session_approvals(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Json<Vec<PendingApprovalDto>> {
    let items = state
        .harness
        .list_pending_approvals(&id)
        .into_iter()
        .map(PendingApprovalDto::from)
        .collect();
    Json(items)
}

async fn resolve_session_approval(
    State(state): State<ApiState>,
    Path((id, call_id)): Path<(String, String)>,
    Json(req): Json<ResolveApprovalRequest>,
) -> Result<Json<SendMessageResponse>, (StatusCode, Json<Value>)> {
    let decision = parse_approval_decision(&req.decision, req.text)
        .map_err(|msg| (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))))?;
    let res = state
        .harness
        .resolve_approval(&id, &call_id, decision)
        .await
        .map_err(internal_err)?;
    Ok(Json(SendMessageResponse {
        session_id: id,
        turn: res.turn,
        steps_executed: res.steps_executed,
        reason: format_turn_end_reason(res.reason),
        final_text: res.final_text,
    }))
}

fn transport_label(transport: &McpTransportConfig) -> &'static str {
    match transport {
        McpTransportConfig::Stdio { .. } => "stdio",
        McpTransportConfig::StreamableHttp { .. } => "http",
        McpTransportConfig::WebSocket { .. } => "ws",
    }
}

async fn list_mcp_servers(State(state): State<ApiState>) -> Json<Vec<McpServerSummaryDto>> {
    let Some(mcp) = &state.mcp else {
        return Json(Vec::new());
    };
    let rows = mcp.server_summaries().await;
    Json(
        rows.into_iter()
            .map(|(c, tool_count)| McpServerSummaryDto {
                name: c.name,
                transport: transport_label(&c.transport).to_string(),
                enabled: c.enabled,
                call_timeout_ms: c.call_timeout_ms,
                tool_count,
            })
            .collect(),
    )
}

async fn add_mcp_server(
    State(state): State<ApiState>,
    Json(req): Json<AddMcpServerRequest>,
) -> Result<Json<McpServerSummaryDto>, (StatusCode, Json<Value>)> {
    let mcp = state.mcp.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "MCP manager not configured" })),
        )
    })?;
    let name = req.name.trim().to_string();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "MCP server name must be alphanumeric with - or _" })),
        ));
    }

    let transport = match req.transport.trim().to_ascii_lowercase().as_str() {
        "stdio" => {
            let command = req
                .command
                .filter(|c| !c.trim().is_empty())
                .ok_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "error": "command is required for stdio MCP transport" })),
                    )
                })?;
            McpTransportConfig::Stdio {
                command,
                args: req.args,
                env: BTreeMap::new(),
                cwd: None,
            }
        }
        "http" | "streamable_http" => {
            let url = req.url.filter(|u| !u.trim().is_empty()).ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "url is required for http MCP transport" })),
                )
            })?;
            McpTransportConfig::StreamableHttp {
                url,
                bearer_token: req.bearer_token,
                headers: BTreeMap::new(),
            }
        }
        "ws" | "websocket" => {
            let url = req.url.filter(|u| !u.trim().is_empty()).ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "error": "url is required for ws MCP transport" })),
                )
            })?;
            McpTransportConfig::WebSocket {
                url,
                bearer_token: req.bearer_token,
            }
        }
        other => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": format!("unsupported MCP transport '{other}' (expected stdio|http|ws)")
                })),
            ));
        }
    };

    let call_timeout_ms = req.call_timeout_ms.unwrap_or(30_000).clamp(1_000, 300_000);
    let label = transport_label(&transport).to_string();
    let cfg = McpServerConfig {
        name: name.clone(),
        transport,
        call_timeout_ms,
        enabled: true,
    };
    let tools = mcp.connect_server(cfg).await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    Ok(Json(McpServerSummaryDto {
        name,
        transport: label,
        enabled: true,
        call_timeout_ms,
        tool_count: tools.len(),
    }))
}

async fn delete_mcp_server(State(state): State<ApiState>, Path(name): Path<String>) -> Json<Value> {
    let removed = match &state.mcp {
        Some(mcp) => mcp.disconnect_server(&name).await,
        None => false,
    };
    Json(json!({ "removed": removed, "name": name }))
}

async fn reload_mcp_server(
    State(state): State<ApiState>,
    Path(name): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mcp = state.mcp.as_ref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "MCP manager not configured" })),
        )
    })?;
    let tools = mcp.reload_server(&name).await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(
        json!({ "reloaded": true, "name": name, "tool_count": tools.len() }),
    ))
}

async fn list_settings(State(state): State<ApiState>) -> Json<Vec<SettingsNamespaceDto>> {
    let reg = state.runtime.settings();
    let list = reg
        .schemas()
        .into_iter()
        .map(|spec| {
            let current = reg
                .get_redacted(&spec.namespace)
                .unwrap_or_else(|| spec.default_value.clone());
            SettingsNamespaceDto::from_spec(spec, current)
        })
        .collect();
    Json(list)
}

async fn update_settings(
    State(state): State<ApiState>,
    Path(namespace): Path<String>,
    Json(value): Json<Value>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    state
        .runtime
        .settings()
        .update(&namespace, value)
        .map_err(|e| (StatusCode::BAD_REQUEST, Json(json!({ "error": e }))))?;
    let redacted = state
        .runtime
        .settings()
        .get_redacted(&namespace)
        .unwrap_or(Value::Null);
    Ok(Json(redacted))
}

async fn export_session_telemetry(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let traceparent = headers
        .get("traceparent")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let log = state
        .harness
        .load_session(&id)
        .await
        .map_err(internal_err)?;
    let snap = state.harness.snapshot(&id).await.map_err(internal_err)?;
    Ok(Json(json!({
        "session_id": id,
        "traceparent": traceparent,
        "snapshot": SessionSnapshotDto::from(&snap),
        "events": log.events().iter().map(SessionEventDto::from).collect::<Vec<_>>(),
    })))
}

fn internal_err(err: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": err.to_string() })),
    )
}
