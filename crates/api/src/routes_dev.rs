//! Phase 2 & Phase 3 local-first developer workbench HTTP routes:
//! Plan Mode, Todos, Skills, Workspace Git Diff/Revert, Deliverables,
//! Local Content-Addressed Attachments (zero S3/MinIO), FTS5 Session Search,
//! Lineage & Export, Unified `agistack-execd` Mounts, Git Worktrees, PTY
//! Terminal lifecycle, and Declarative Workflows.

use agistack_harness::{
    build_execd_mcp_config, ExecdMountSpec, ExecdTransportMode, ExecutionMode, WorkflowDefinition,
    WorkflowStep,
};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::contracts::{format_turn_end_reason, McpServerSummaryDto, SendMessageResponse};
use crate::contracts_dev::{
    ApprovePlanRequest, AttachmentMetaDto, ConnectExecdRequest, CreateTerminalRequest,
    CreateWorktreeRequest, DeliverableDto, ExecutionModeDto, PlanDocumentDto,
    RegisterWorkflowRequest, RevertFileRequest, RunWorkflowRequest, SessionLineageDto,
    SessionSearchHitDto, SkillSummaryDto, TerminalSessionDto, TodoItemDto, ToggleSkillRequest,
    UploadAttachmentRequest, WorkflowRunDto, WorkflowSummaryDto, WorkspaceChangeDto, WorktreeDto,
};
use crate::routes_workspace::workspace_api_routes;
use crate::state::ApiState;

const MAX_ATTACHMENT_BYTES: usize = 25 * 1024 * 1024;

pub fn dev_api_routes() -> Router<ApiState> {
    Router::new()
        .route("/sessions/search", get(search_sessions))
        .route(
            "/sessions/{id}/mode",
            get(get_session_mode).put(set_session_mode),
        )
        .route("/sessions/{id}/plan", get(get_session_plan))
        .route("/sessions/{id}/plan/approve", post(approve_session_plan))
        .route("/sessions/{id}/todos", get(list_session_todos))
        .route(
            "/sessions/{id}/deliverables",
            get(list_session_deliverables),
        )
        .route("/sessions/{id}/attachments", get(list_session_attachments))
        .route("/sessions/{id}/lineage", get(get_session_lineage))
        .route("/sessions/{id}/export", get(export_session_transcript))
        .route("/attachments", post(upload_attachment))
        .route("/attachments/{id}", get(download_attachment))
        .route("/skills", get(list_skills))
        .route("/skills/{name}", put(toggle_skill))
        .route("/workspace/changes", get(list_workspace_changes))
        .route("/workspace/revert", post(revert_workspace_file))
        .route("/workspaces/connect-execd", post(connect_execd_workspace))
        .route(
            "/workspaces/worktrees",
            get(list_worktrees).post(create_worktree),
        )
        .route("/terminals", get(list_terminals).post(create_terminal))
        .route("/terminals/{id}", delete(close_terminal))
        .route("/workflows", get(list_workflows).post(register_workflow))
        .route("/workflows/{id}/run", post(run_workflow))
        .merge(workspace_api_routes())
        .merge(crate::routes_stage5::stage5_api_routes())
}

async fn get_session_mode(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Json<ExecutionModeDto> {
    Json(ExecutionModeDto::from(
        state.harness.plans().mode(&session_id),
    ))
}

async fn set_session_mode(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
    Json(req): Json<ExecutionModeDto>,
) -> Result<Json<ExecutionModeDto>, (StatusCode, Json<Value>)> {
    let parsed = ExecutionMode::parse(&req.mode).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("invalid mode '{}', expected 'execute' or 'plan'", req.mode) })),
        )
    })?;
    state.harness.plans().set_mode(&session_id, parsed);
    Ok(Json(ExecutionModeDto::from(parsed)))
}

async fn get_session_plan(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Json<Option<PlanDocumentDto>> {
    Json(
        state
            .harness
            .plans()
            .get_plan(&session_id)
            .map(PlanDocumentDto::from),
    )
}

async fn approve_session_plan(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
    Json(req): Json<ApprovePlanRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let (doc, turn) = state
        .harness
        .approve_plan_and_resume(&session_id, req.approve, req.feedback.as_deref())
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    let turn_dto = SendMessageResponse {
        session_id,
        turn: turn.turn,
        steps_executed: turn.steps_executed,
        reason: format_turn_end_reason(turn.reason),
        final_text: turn.final_text,
    };
    Ok(Json(json!({
        "plan": PlanDocumentDto::from(doc),
        "turn": turn_dto,
    })))
}

async fn list_session_todos(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Json<Vec<TodoItemDto>> {
    let items = state
        .harness
        .todos()
        .list(&session_id)
        .into_iter()
        .map(TodoItemDto::from)
        .collect();
    Json(items)
}

async fn list_session_deliverables(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Json<Vec<DeliverableDto>> {
    let items = state
        .harness
        .deliverables()
        .list(&session_id)
        .into_iter()
        .map(DeliverableDto::from)
        .collect();
    Json(items)
}

async fn upload_attachment(
    State(state): State<ApiState>,
    Json(req): Json<UploadAttachmentRequest>,
) -> Result<Json<AttachmentMetaDto>, (StatusCode, Json<Value>)> {
    let store = state.harness.attachments().ok_or_else(|| {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "local attachment store not configured" })),
        )
    })?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(req.data_base64.trim())
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid base64 attachment data: {e}") })),
            )
        })?;
    if bytes.len() > MAX_ATTACHMENT_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "attachment exceeds 25 MiB local limit" })),
        ));
    }
    let meta = store
        .save_bytes(&req.session_id, &req.filename, &req.mime_type, &bytes)
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(AttachmentMetaDto::from(meta)))
}

async fn download_attachment(State(state): State<ApiState>, Path(id): Path<String>) -> Response {
    let Some(store) = state.harness.attachments() else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "local attachment store not configured" })),
        )
            .into_response();
    };
    match store.read_bytes(&id) {
        Ok(Some((meta, bytes))) => {
            let mut resp = Response::new(axum::body::Body::from(bytes));
            if let Ok(ct) = HeaderValue::from_str(&meta.mime_type) {
                resp.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            let safe_name = meta.filename.replace(['"', '\r', '\n', '\\'], "_");
            if let Ok(cd) = HeaderValue::from_str(&format!("inline; filename=\"{safe_name}\"")) {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
            }
            resp
        }
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "attachment not found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_session_attachments(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Result<Json<Vec<AttachmentMetaDto>>, (StatusCode, Json<Value>)> {
    let Some(store) = state.harness.attachments() else {
        return Ok(Json(Vec::new()));
    };
    let rows = store.list_for_session(&session_id).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(
        rows.into_iter().map(AttachmentMetaDto::from).collect(),
    ))
}

#[derive(Deserialize)]
struct SearchSessionsQuery {
    q: String,
    #[serde(default)]
    limit: Option<usize>,
}

async fn search_sessions(
    State(state): State<ApiState>,
    Query(query): Query<SearchSessionsQuery>,
) -> Result<Json<Vec<SessionSearchHitDto>>, (StatusCode, Json<Value>)> {
    let hits = state
        .harness
        .search_sessions(&query.q, query.limit.unwrap_or(20))
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(
        hits.into_iter().map(SessionSearchHitDto::from).collect(),
    ))
}

async fn get_session_lineage(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
) -> Result<Json<SessionLineageDto>, (StatusCode, Json<Value>)> {
    let lineage = state
        .harness
        .session_lineage(&session_id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(SessionLineageDto::from(lineage)))
}

#[derive(Deserialize)]
struct ExportSessionQuery {
    #[serde(default)]
    format: Option<String>,
}

async fn export_session_transcript(
    State(state): State<ApiState>,
    Path(session_id): Path<String>,
    Query(query): Query<ExportSessionQuery>,
) -> Response {
    let fmt = query.format.as_deref().unwrap_or("md");
    match state.harness.export_session(&session_id, fmt).await {
        Ok((content_type, body)) => {
            let mut resp = Response::new(axum::body::Body::from(body));
            if let Ok(ct) = HeaderValue::from_str(&content_type) {
                resp.headers_mut().insert(header::CONTENT_TYPE, ct);
            }
            let ext = if fmt.eq_ignore_ascii_case("jsonl") {
                "jsonl"
            } else {
                "md"
            };
            let safe_id = session_id.replace(['"', '\r', '\n', '/', '\\'], "_");
            if let Ok(cd) =
                HeaderValue::from_str(&format!("attachment; filename=\"{safe_id}.{ext}\""))
            {
                resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
            }
            resp
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn list_skills(State(state): State<ApiState>) -> Json<Vec<SkillSummaryDto>> {
    Json(
        state
            .harness
            .skills()
            .list()
            .into_iter()
            .map(SkillSummaryDto::from)
            .collect(),
    )
}

async fn toggle_skill(
    State(state): State<ApiState>,
    Path(name): Path<String>,
    Json(req): Json<ToggleSkillRequest>,
) -> Result<Json<SkillSummaryDto>, (StatusCode, Json<Value>)> {
    state
        .harness
        .skills()
        .set_enabled(&name, req.enabled)
        .map(SkillSummaryDto::from)
        .map(Json)
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": format!("unknown skill '{name}'") })),
            )
        })
}

async fn list_workspace_changes(
    State(state): State<ApiState>,
) -> Result<Json<Vec<WorkspaceChangeDto>>, (StatusCode, Json<Value>)> {
    let Some(svc) = &state.workspace_changes else {
        return Ok(Json(Vec::new()));
    };
    let rows = svc.list_changes().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(
        rows.into_iter().map(WorkspaceChangeDto::from).collect(),
    ))
}

async fn revert_workspace_file(
    State(state): State<ApiState>,
    Json(req): Json<RevertFileRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let svc = state.workspace_changes.as_ref().ok_or_else(|| {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "workspace changes service not configured" })),
        )
    })?;
    let reverted = svc.revert_file(&req.path).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(json!({ "path": req.path, "reverted": reverted })))
}

async fn connect_execd_workspace(
    State(state): State<ApiState>,
    Json(req): Json<ConnectExecdRequest>,
) -> Result<Json<McpServerSummaryDto>, (StatusCode, Json<Value>)> {
    let mcp = state.mcp.as_ref().ok_or_else(|| {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "MCP manager not configured" })),
        )
    })?;
    let mode = ExecdTransportMode::parse(&req.mode).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("invalid mode '{}', expected local|docker|ssh", req.mode) })),
        )
    })?;
    let cfg = build_execd_mcp_config(&ExecdMountSpec {
        name: req.name,
        mode,
        target: req.target,
        workspace_root: req.workspace_root,
        binary_path: req.binary_path,
        call_timeout_ms: req.call_timeout_ms.unwrap_or(30_000),
    })
    .map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
    })?;

    let server_name = cfg.name.clone();
    let call_timeout_ms = cfg.call_timeout_ms;
    let transport = format!("execd:{}", req.mode.trim().to_ascii_lowercase());
    let tools = mcp.connect_server(cfg).await.map_err(|e| {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(McpServerSummaryDto {
        name: server_name,
        transport,
        enabled: true,
        tool_count: tools.len(),
        call_timeout_ms,
    }))
}

async fn list_worktrees(
    State(state): State<ApiState>,
) -> Result<Json<Vec<WorktreeDto>>, (StatusCode, Json<Value>)> {
    let Some(svc) = &state.worktrees else {
        return Ok(Json(Vec::new()));
    };
    let rows = svc.list().map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(rows.into_iter().map(WorktreeDto::from).collect()))
}

async fn create_worktree(
    State(state): State<ApiState>,
    Json(req): Json<CreateWorktreeRequest>,
) -> Result<Json<WorktreeDto>, (StatusCode, Json<Value>)> {
    let svc = state.worktrees.as_ref().ok_or_else(|| {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "worktree service not configured" })),
        )
    })?;
    let wt = svc.create(&req.branch, &req.dir_name).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(WorktreeDto::from(wt)))
}

async fn list_terminals(State(state): State<ApiState>) -> Json<Vec<TerminalSessionDto>> {
    let Some(mgr) = &state.terminals else {
        return Json(Vec::new());
    };
    Json(
        mgr.list()
            .into_iter()
            .map(TerminalSessionDto::from)
            .collect(),
    )
}

async fn create_terminal(
    State(state): State<ApiState>,
    Json(req): Json<CreateTerminalRequest>,
) -> Result<Json<TerminalSessionDto>, (StatusCode, Json<Value>)> {
    let mgr = state.terminals.as_ref().ok_or_else(|| {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "terminal manager not configured" })),
        )
    })?;
    let info = mgr
        .spawn(
            req.cwd.as_deref(),
            req.cols.unwrap_or(100),
            req.rows.unwrap_or(28),
        )
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(TerminalSessionDto::from(info)))
}

async fn close_terminal(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let mgr = state.terminals.as_ref().ok_or_else(|| {
        (
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({ "error": "terminal manager not configured" })),
        )
    })?;
    Ok(Json(json!({ "terminal_id": id, "closed": mgr.close(&id) })))
}

async fn list_workflows(State(state): State<ApiState>) -> Json<Vec<WorkflowSummaryDto>> {
    Json(
        state
            .harness
            .workflows()
            .list()
            .into_iter()
            .map(WorkflowSummaryDto::from)
            .collect(),
    )
}

async fn register_workflow(
    State(state): State<ApiState>,
    Json(req): Json<RegisterWorkflowRequest>,
) -> Result<Json<WorkflowSummaryDto>, (StatusCode, Json<Value>)> {
    if req.id.trim().is_empty() || req.name.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "workflow id and name are required" })),
        ));
    }
    let mut parsed_steps = Vec::with_capacity(req.steps.len());
    for raw in req.steps {
        let step: WorkflowStep = serde_json::from_value(raw).map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": format!("invalid workflow step: {e}") })),
            )
        })?;
        parsed_steps.push(step);
    }
    let def = state.harness.workflows().register(WorkflowDefinition {
        id: req.id.trim().to_string(),
        name: req.name.trim().to_string(),
        description: req.description,
        steps: parsed_steps,
    });
    Ok(Json(WorkflowSummaryDto::from(def)))
}

async fn run_workflow(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(req): Json<RunWorkflowRequest>,
) -> Result<Json<WorkflowRunDto>, (StatusCode, Json<Value>)> {
    let res = state
        .harness
        .run_workflow(&id, &req.session_id)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(WorkflowRunDto::from(res)))
}
