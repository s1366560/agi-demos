//! Authenticated HTTP endpoints for Cloud Server V2 Agent Harness.
//!
//! - `GET /api/v1/agent/conversations/:conversation_id/projection?project_id=...`
//! - `POST /api/v1/agent/conversations/:conversation_id/v2-turn`

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use agistack_core::agent::projections::SessionProjectionsSnapshot;

use crate::auth::Identity;
use crate::harness_v2::{AuthorizedHarnessScope, ServerHarnessV2};
use crate::AppState;

pub(crate) fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/agent/conversations/:conversation_id/projection",
            get(get_conversation_projection),
        )
        .route(
            "/api/v1/agent/conversations/:conversation_id/v2-turn",
            post(run_conversation_v2_turn),
        )
}

#[derive(Debug, Deserialize)]
struct ProjectionQuery {
    project_id: String,
}

#[derive(Debug, Deserialize)]
struct RunV2TurnRequest {
    project_id: String,
    prompt: String,
    #[serde(default)]
    message_id: Option<String>,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Debug, Serialize)]
struct RunV2TurnResponse {
    turn: u32,
    steps_executed: u32,
    reason: agistack_core::TurnEndReason,
    final_text: Option<String>,
    ws_events_emitted: usize,
    projection: SessionProjectionsSnapshot,
}

struct HarnessHttpError {
    status: StatusCode,
    detail: String,
}

impl HarnessHttpError {
    fn bad_request(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            detail: detail.into(),
        }
    }

    fn forbidden(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            detail: detail.into(),
        }
    }

    fn internal(detail: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            detail: detail.into(),
        }
    }
}

impl IntoResponse for HarnessHttpError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

async fn resolve_authorized_scope(
    app: &AppState,
    identity: &Identity,
    project_id: &str,
) -> Result<AuthorizedHarnessScope, HarnessHttpError> {
    let project_id = project_id.trim();
    if project_id.is_empty() {
        return Err(HarnessHttpError::bad_request("project_id is required"));
    }
    let tenant_id = app
        .auth
        .authorize_project_event_subscription(&identity.user_id, project_id, None)
        .await
        .map_err(|e| HarnessHttpError::internal(e.to_string()))?
        .ok_or_else(|| HarnessHttpError::forbidden("Access denied"))?;
    AuthorizedHarnessScope::new(tenant_id, project_id, &identity.user_id)
        .map_err(|e| HarnessHttpError::bad_request(e.to_string()))
}

async fn get_conversation_projection(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path(conversation_id): Path<String>,
    Query(query): Query<ProjectionQuery>,
) -> Result<Json<SessionProjectionsSnapshot>, HarnessHttpError> {
    if conversation_id.trim().is_empty() {
        return Err(HarnessHttpError::bad_request("conversation_id is required"));
    }
    let scope = resolve_authorized_scope(&app, &identity, &query.project_id).await?;
    let snapshot = app
        .harness_v2
        .load_projection(&scope, &conversation_id)
        .await
        .map_err(|e| HarnessHttpError::internal(e.to_string()))?;
    Ok(Json(snapshot))
}

async fn run_conversation_v2_turn(
    State(app): State<AppState>,
    Extension(identity): Extension<Identity>,
    Path(conversation_id): Path<String>,
    Json(body): Json<RunV2TurnRequest>,
) -> Result<Json<RunV2TurnResponse>, HarnessHttpError> {
    if conversation_id.trim().is_empty() {
        return Err(HarnessHttpError::bad_request("conversation_id is required"));
    }
    if body.prompt.trim().is_empty() {
        return Err(HarnessHttpError::bad_request("prompt is required"));
    }
    let scope = resolve_authorized_scope(&app, &identity, &body.project_id).await?;
    app.feature_operations
        .admit_project(
            &identity.user_id,
            &scope.tenant_id,
            &scope.project_id,
            &["tenant-agent-workspace"],
        )
        .await
        .map_err(|_| {
            HarnessHttpError::forbidden("This feature is unavailable in the current scope")
        })?;

    let (result, ws_events_emitted) = ServerHarnessV2::run_turn_and_publish_ws(
        &app,
        &scope,
        &conversation_id,
        body.message_id.as_deref(),
        &body.prompt,
        body.model.as_deref(),
    )
    .await
    .map_err(HarnessHttpError::internal)?;

    Ok(Json(RunV2TurnResponse {
        turn: result.turn,
        steps_executed: result.steps_executed,
        reason: result.reason,
        final_text: result.final_text,
        ws_events_emitted,
        projection: result.projection,
    }))
}
