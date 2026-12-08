//! Stage 5 (v0.7) HTTP routes: Runtime Capabilities, Multi-Workspace Switch,
//! Agent-First Memory Distillation, Audit Ledger, and KV-Cache Telemetry Summary.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::contracts_stage5::{
    AuditEntryDto, CapabilitiesStatusDto, DistillSessionResponse, SwitchWorkspaceRequest,
    SwitchWorkspaceResponse, TelemetrySummaryDto, WorkspaceInfoDto,
};
use crate::state::{ApiState, HostCapabilitiesSnapshot, WorkspaceInfoSnapshot};

pub fn stage5_api_routes() -> Router<ApiState> {
    Router::new()
        .route("/capabilities", get(get_capabilities))
        .route("/workspace/info", get(get_workspace_info))
        .route("/workspace/switch", post(switch_workspace))
        .route("/sessions/{id}/distill", post(distill_session))
        .route("/audit", get(list_audit_entries))
        .route("/telemetry/summary", get(get_telemetry_summary))
}

async fn get_capabilities(State(state): State<ApiState>) -> Json<CapabilitiesStatusDto> {
    if let Some(ctrl) = &state.host_control {
        return Json(CapabilitiesStatusDto::from(ctrl.capabilities().await));
    }
    Json(CapabilitiesStatusDto::from(HostCapabilitiesSnapshot {
        sandbox_backend: "local".into(),
        dynamic_providers: state.harness.list_dynamic_tool_providers(),
        ..HostCapabilitiesSnapshot::default()
    }))
}

async fn get_workspace_info(State(state): State<ApiState>) -> Json<WorkspaceInfoDto> {
    if let Some(ctrl) = &state.host_control {
        return Json(WorkspaceInfoDto::from(ctrl.workspace_info()));
    }
    let current_root = state
        .workspace_changes
        .as_ref()
        .map(|s| s.workspace_root().to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".into());
    Json(WorkspaceInfoDto::from(WorkspaceInfoSnapshot {
        recent_workspaces: vec![current_root.clone()],
        current_root,
    }))
}

async fn switch_workspace(
    State(state): State<ApiState>,
    Json(req): Json<SwitchWorkspaceRequest>,
) -> Result<Json<SwitchWorkspaceResponse>, (StatusCode, Json<Value>)> {
    let target = req.path.trim();
    if target.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "workspace path must not be empty" })),
        ));
    }
    if let Some(ctrl) = &state.host_control {
        let out = ctrl
            .switch_workspace(target)
            .await
            .map_err(|err| (StatusCode::BAD_REQUEST, Json(json!({ "error": err }))))?;
        return Ok(Json(SwitchWorkspaceResponse::from(out)));
    }
    let path = std::path::PathBuf::from(target);
    if !path.is_dir() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("workspace directory does not exist: {target}") })),
        ));
    }
    let canon = path.canonicalize().unwrap_or(path);
    if let Some(svc) = &state.workspace_changes {
        svc.set_workspace_root(&canon);
    }
    if let Some(wt) = &state.worktrees {
        wt.set_workspace_root(&canon);
    }
    if let Some(tm) = &state.terminals {
        tm.set_workspace_root(&canon);
    }
    let summary = state.harness.switch_workspace(&canon);
    let root_str = canon.to_string_lossy().into_owned();
    Ok(Json(SwitchWorkspaceResponse {
        recent_workspaces: vec![root_str.clone()],
        current_root: root_str,
        skills_count: summary.skills_count,
        workflows_count: summary.workflows_count,
        rules_count: summary.rules_count,
        lsp_active: false,
        lsp_language: None,
    }))
}

async fn distill_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<DistillSessionResponse>, (StatusCode, Json<Value>)> {
    let out = state
        .harness
        .distill_session_memory(&id)
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(DistillSessionResponse::from(out)))
}

#[derive(Deserialize)]
struct AuditQuery {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_audit_entries(
    State(state): State<ApiState>,
    Query(query): Query<AuditQuery>,
) -> Json<Vec<AuditEntryDto>> {
    let kind = query
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let sid = query
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let rows = state
        .harness
        .audit()
        .list(kind, sid, query.limit.unwrap_or(100));
    Json(rows.into_iter().map(AuditEntryDto::from).collect())
}

async fn get_telemetry_summary(
    State(state): State<ApiState>,
) -> Result<Json<TelemetrySummaryDto>, (StatusCode, Json<Value>)> {
    let summary = state.harness.telemetry_summary().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(TelemetrySummaryDto::from(summary)))
}
