//! HTTP routes exposing the Desktop Sidecar V2 Agent Harness projections and
//! turn execution (`GET .../projection`, `POST .../v2-turn`).

use std::sync::Arc;

use agistack_core::agent::session::EpochHeader;
use agistack_core::agent::CostBudget;
use agistack_core::ports::LlmPort;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Extension, Json, Router,
};
use chrono::{DateTime, Utc};
use rusqlite::params;
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{
    active_workspace_scope_error, local_run_upload_command, scoped_conversation,
    ActivePlatformPluginGenerationLeaseV2, AuthenticatedContext, ConversationRunMode,
    LocalRuntimeState,
};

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

fn session_key(auth: &AuthenticatedContext, conversation_id: &str) -> String {
    // Stable across login sessions, distinct across accounts, tenants and projects.
    // The delimiter in the prefix is not valid in an old HTTP conversation ID,
    // so unowned legacy journals cannot be claimed by a scoped request.
    let mut hash = Sha256::new();
    for value in [
        auth.workspace.tenant_id.as_str(),
        auth.workspace.project_id.as_str(),
        auth.user.user_id.as_str(),
        conversation_id,
    ] {
        hash.update((value.len() as u64).to_be_bytes());
        hash.update(value.as_bytes());
    }
    format!("desktop-v2-scope:{:x}", hash.finalize())
}

fn access_is_current(
    state: &LocalRuntimeState,
    auth: &AuthenticatedContext,
    generation: Option<&ActivePlatformPluginGenerationLeaseV2>,
    write: bool,
) -> bool {
    if !active_session_and_role(state, auth, write)
        || super::local_feature_authority_v2::require_feature(
            state,
            auth,
            "builtin-desktop-feature-agent-workspace-tenant-agent-workspace",
        )
        .is_err()
    {
        return false;
    }
    match generation {
        Some(lease) => state
            .platform_plugin_authority_v2
            .with_current_generation(lease.descriptor(), || ())
            .is_some(),
        // Production Full routes are always mounted with required generation
        // admission. Direct handler fixtures have no activated package catalog.
        None => cfg!(test),
    }
}

fn active_session_and_role(
    state: &LocalRuntimeState,
    auth: &AuthenticatedContext,
    write: bool,
) -> bool {
    let Ok(updated_at) = DateTime::parse_from_rfc3339(&auth.workspace.updated_at) else {
        return false;
    };
    let Ok(conn) = state.session_store.connection() else {
        return false;
    };
    conn.query_row(
        "SELECT 1 FROM desktop_user_sessions s
         JOIN desktop_users u ON u.id=s.user_id AND u.status='active'
         JOIN desktop_workspace_contexts c ON c.user_id=u.id
         JOIN desktop_tenants t ON t.id=c.tenant_id AND t.status='active'
         JOIN desktop_projects p ON p.id=c.project_id AND p.tenant_id=t.id AND p.status='active'
         JOIN desktop_tenant_memberships m ON m.user_id=u.id AND m.tenant_id=t.id AND m.status='active'
         WHERE s.id=?1 AND u.id=?2 AND s.status='active' AND s.expires_at_ms>?3
           AND t.id=?4 AND p.id=?5 AND c.revision=?6 AND c.updated_at_ms=?7
           AND (m.role IN ('owner','admin','member','contributor') OR (?8=0 AND m.role='viewer'))",
        params![auth.session_id, auth.user.user_id, Utc::now().timestamp_millis(),
            auth.workspace.tenant_id, auth.workspace.project_id, auth.workspace.revision,
            updated_at.timestamp_millis(), write],
        |_| Ok(()),
    ).is_ok()
}

async fn get_projection(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(auth): Extension<AuthenticatedContext>,
    generation: Option<Extension<Arc<ActivePlatformPluginGenerationLeaseV2>>>,
    Path(conversation_id): Path<String>,
) -> impl IntoResponse {
    if let Err(err) = validate_conversation_id(&conversation_id) {
        return err.into_response();
    }
    let generation = generation.map(|Extension(lease)| lease);
    if !access_is_current(&state, &auth, generation.as_deref(), false) {
        return active_workspace_scope_error().into_response();
    }
    if let Err(err) = scoped_conversation(&state, &auth, &conversation_id) {
        return err.into_response();
    }
    let result = state
        .harness_v2()
        .load_projection(&session_key(&auth, &conversation_id))
        .await;
    if !access_is_current(&state, &auth, generation.as_deref(), false) {
        return active_workspace_scope_error().into_response();
    }
    match result {
        Ok(mut snapshot) => {
            snapshot.session_id = conversation_id;
            (StatusCode::OK, Json(snapshot)).into_response()
        }
        Err(_) => runtime_error("v2_projection_unavailable"),
    }
}

async fn run_v2_turn(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(auth): Extension<AuthenticatedContext>,
    generation: Option<Extension<Arc<ActivePlatformPluginGenerationLeaseV2>>>,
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

    let generation = generation.map(|Extension(lease)| lease);
    if payload
        .tenant_id
        .as_ref()
        .is_some_and(|tenant| tenant != &auth.workspace.tenant_id)
        || !access_is_current(&state, &auth, generation.as_deref(), true)
    {
        return active_workspace_scope_error().into_response();
    }
    let conversation = match scoped_conversation(&state, &auth, &conversation_id) {
        Ok(conversation) => conversation,
        Err(err) => return err.into_response(),
    };
    if conversation.current_mode == ConversationRunMode::Build {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "approved_run_required" })),
        )
            .into_response();
    }

    // The direct plan endpoint has no authoritative execution environment or
    // approved run. Do not expose the application-global filesystem or approval
    // bypasses here. Workspace tools remain on the authorized run surface.
    let llm = resolve_v2_llm(&state, &auth.workspace.tenant_id);
    let key = session_key(&auth, &conversation_id);
    let spill_scope = [
        auth.workspace.tenant_id.clone(),
        auth.workspace.project_id.clone(),
        auth.user.user_id.clone(),
    ];
    let header = EpochHeader {
        provider: "sidecar-v2".to_string(),
        model: "local-active".to_string(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let budget = CostBudget::rounds(payload.max_rounds.unwrap_or(12).clamp(1, 32));
    let current = {
        let state = Arc::clone(&state);
        let conversation_id = conversation_id.clone();
        move || {
            access_is_current(&state, &auth, generation.as_deref(), true)
                && scoped_conversation(&state, &auth, &conversation_id)
                    .is_ok_and(|item| item.current_mode == ConversationRunMode::Plan)
        }
    };
    let result = state
        .harness_v2()
        .run_scoped_turn(
            super::harness_v2::ScopedTurn {
                session_key: &key,
                spill_scope,
                current: &current,
            },
            &payload.message,
            llm,
            header,
            budget,
        )
        .await;
    if !current() {
        return active_workspace_scope_error().into_response();
    }
    match result {
        Ok(mut result) => {
            result.projection.session_id = conversation_id;
            (StatusCode::OK, Json(result)).into_response()
        }
        Err(_) => runtime_error("v2_turn_unavailable"),
    }
}

fn runtime_error(code: &str) -> axum::response::Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": code })),
    )
        .into_response()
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
