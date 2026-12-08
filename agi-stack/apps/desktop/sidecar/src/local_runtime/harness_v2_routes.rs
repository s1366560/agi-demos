//! HTTP routes exposing the Desktop Sidecar V2 Agent Harness projections and
//! turn execution (`GET .../projection`, `POST .../v2-turn`).

use std::sync::Arc;

use agistack_core::agent::session::EpochHeader;
use agistack_core::agent::CostBudget;
use agistack_core::ports::{LlmPort, ToolHost};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;

use super::{local_run_upload_command, LocalRuntimeState, LocalToolHost};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct V2TurnRequest {
    pub message: String,
    #[serde(default)]
    pub tenant_id: Option<String>,
    #[serde(default)]
    pub max_rounds: Option<u64>,
}

pub(super) fn router() -> Router<Arc<LocalRuntimeState>> {
    Router::new()
        .route(
            "/api/v1/agent/conversations/:conversation_id/projection",
            get(get_projection),
        )
        .route(
            "/api/v1/agent/conversations/:conversation_id/v2-turn",
            post(run_v2_turn),
        )
}

fn validate_conversation_id(id: &str) -> Result<(), (StatusCode, Json<serde_json::Value>)> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_conversation_id" })),
        ));
    }
    Ok(())
}

async fn get_projection(
    State(state): State<Arc<LocalRuntimeState>>,
    Path(conversation_id): Path<String>,
) -> impl IntoResponse {
    if let Err(err) = validate_conversation_id(&conversation_id) {
        return err.into_response();
    }
    let harness = state.harness_v2();
    match harness.load_projection(&conversation_id).await {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

async fn run_v2_turn(
    State(state): State<Arc<LocalRuntimeState>>,
    Path(conversation_id): Path<String>,
    Json(payload): Json<V2TurnRequest>,
) -> impl IntoResponse {
    if let Err(err) = validate_conversation_id(&conversation_id) {
        return err.into_response();
    }
    if payload.message.trim().is_empty() || payload.message.len() > 128 * 1024 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "invalid_message" })),
        )
            .into_response();
    }

    let workspace_root = match state.workspace_root.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "workspace_lock_poisoned" })),
            )
                .into_response();
        }
    };
    let tools: Arc<dyn ToolHost> = match LocalToolHost::new(&workspace_root) {
        Ok(host) => Arc::new(host),
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": error.to_string() })),
            )
                .into_response();
        }
    };

    let tenant = payload.tenant_id.as_deref().unwrap_or("local");
    let llm = resolve_v2_llm(&state, tenant);
    let header = EpochHeader {
        provider: "sidecar-v2".to_string(),
        model: "local-active".to_string(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: tools.list_tools(),
    };
    let budget = CostBudget::rounds(payload.max_rounds.unwrap_or(12).clamp(1, 32));
    let harness = state.harness_v2();
    match harness
        .run_turn(
            &conversation_id,
            &payload.message,
            llm,
            tools,
            header,
            budget,
        )
        .await
    {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": error.to_string() })),
        )
            .into_response(),
    }
}

fn resolve_v2_llm(state: &LocalRuntimeState, tenant: &str) -> Arc<dyn LlmPort> {
    #[cfg(test)]
    if let Ok(guard) = state.test_llm_override.lock() {
        if let Some(override_llm) = guard.as_ref() {
            return Arc::clone(override_llm);
        }
    }
    local_run_upload_command::llm_for_tenant(state, tenant)
}
