//! Stage 4 workspace, session metadata/CRUD, hot-reload, workflow runs, and live LLM probe routes.

use std::time::Instant;

use agistack_harness::list_workspace_files;
use agistack_llm::{probe_provider_models, LlmProviderConfig};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::contracts_dev::{
    ProjectRuleDto, RenameSessionRequest, SessionSummaryDto, TestLlmRequest, TestLlmResponse,
    WorkflowRunDto, WorkspaceFileEntryDto, WorkspaceReloadResponse,
};
use crate::state::ApiState;

pub fn workspace_api_routes() -> Router<ApiState> {
    Router::new()
        .route("/sessions/meta", get(list_session_summaries))
        .route(
            "/sessions/{id}",
            patch(rename_session).delete(delete_session),
        )
        .route("/workspace/files", get(search_workspace_files))
        .route("/workspace/rules", get(list_project_rules))
        .route("/workspace/reload", post(reload_workspace_extensions))
        .route("/workflows/runs", get(list_workflow_runs))
        .route("/llm/test", post(test_llm_connection))
}

async fn list_workflow_runs(State(state): State<ApiState>) -> Json<Vec<WorkflowRunDto>> {
    Json(
        state
            .harness
            .workflows()
            .list_runs(30)
            .into_iter()
            .map(WorkflowRunDto::from)
            .collect(),
    )
}

async fn list_session_summaries(
    State(state): State<ApiState>,
) -> Result<Json<Vec<SessionSummaryDto>>, (StatusCode, Json<Value>)> {
    let rows = state.harness.list_session_headers().await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(
        rows.into_iter().map(SessionSummaryDto::from).collect(),
    ))
}

async fn rename_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(req): Json<RenameSessionRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let updated = state
        .harness
        .rename_session(&id, &req.title)
        .await
        .map_err(|e| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": e.to_string() })),
            )
        })?;
    Ok(Json(json!({
        "session_id": id,
        "title": req.title.trim(),
        "updated": updated,
    })))
}

async fn delete_session(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    let deleted = state.harness.delete_session(&id).await.map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(json!({ "session_id": id, "deleted": deleted })))
}

#[derive(Deserialize)]
struct WorkspaceFilesQuery {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

async fn search_workspace_files(
    State(state): State<ApiState>,
    Query(query): Query<WorkspaceFilesQuery>,
) -> Json<Vec<WorkspaceFileEntryDto>> {
    let Some(svc) = &state.workspace_changes else {
        return Json(Vec::new());
    };
    let ws = svc.workspace_root();
    let rows = list_workspace_files(
        &ws,
        query.q.as_deref().unwrap_or(""),
        query.limit.unwrap_or(50),
    );
    Json(rows.into_iter().map(WorkspaceFileEntryDto::from).collect())
}

async fn list_project_rules(State(state): State<ApiState>) -> Json<Vec<ProjectRuleDto>> {
    Json(
        state
            .harness
            .project_rules()
            .list()
            .into_iter()
            .map(ProjectRuleDto::from)
            .collect(),
    )
}

async fn reload_workspace_extensions(
    State(state): State<ApiState>,
) -> Json<WorkspaceReloadResponse> {
    let summary = state.harness.reload_workspace_extensions();
    Json(WorkspaceReloadResponse {
        skills_count: summary.skills_count,
        workflows_count: summary.workflows_count,
        rules_count: summary.rules_count,
    })
}

async fn test_llm_connection(
    State(state): State<ApiState>,
    Json(req): Json<TestLlmRequest>,
) -> Json<TestLlmResponse> {
    let started = Instant::now();
    let provider = req.provider.trim().to_ascii_lowercase();
    let model = req
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();

    if provider == "local" {
        return Json(TestLlmResponse {
            ok: true,
            provider,
            model: "echo".into(),
            latency_ms: started.elapsed().as_millis() as u64,
            message: "Local offline echo model is ready.".into(),
            available_models: vec!["echo".into()],
        });
    }

    let vault_key_primary = format!("provider:{provider}:api_key");
    let vault_key_legacy = format!("llm.{provider}.api_key");
    let key = req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "[REDACTED]")
        .map(str::to_string)
        .or_else(|| {
            state
                .vault
                .as_deref()
                .and_then(|v| {
                    v.get(&vault_key_primary)
                        .ok()
                        .flatten()
                        .or_else(|| v.get(&vault_key_legacy).ok().flatten())
                })
                .filter(|k| !k.trim().is_empty())
        })
        .or_else(|| match provider.as_str() {
            "openai" => std::env::var("OPENAI_API_KEY").ok(),
            "anthropic" => std::env::var("ANTHROPIC_API_KEY").ok(),
            "deepseek" => std::env::var("DEEPSEEK_API_KEY").ok(),
            "gemini" => std::env::var("GEMINI_API_KEY").ok(),
            "openai_compatible" => std::env::var("OPENAI_COMPATIBLE_API_KEY").ok(),
            _ => None,
        })
        .unwrap_or_default();

    let cfg = match provider.as_str() {
        "ollama" => LlmProviderConfig::ollama(req.base_url.as_deref(), &model),
        "openai_compatible" => {
            let Some(base) = req
                .base_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Json(TestLlmResponse {
                    ok: false,
                    provider,
                    model,
                    latency_ms: started.elapsed().as_millis() as u64,
                    message: "openai_compatible requires a non-empty base_url".into(),
                    available_models: vec![],
                });
            };
            LlmProviderConfig::openai_compatible(base, key, &model)
        }
        "openai" => LlmProviderConfig::openai(key, &model).with_base_url(req.base_url.as_deref()),
        "anthropic" => {
            LlmProviderConfig::anthropic(key, &model).with_base_url(req.base_url.as_deref())
        }
        "deepseek" => {
            LlmProviderConfig::deepseek(key, &model).with_base_url(req.base_url.as_deref())
        }
        "gemini" => LlmProviderConfig::gemini(key, &model).with_base_url(req.base_url.as_deref()),
        other => {
            return Json(TestLlmResponse {
                ok: false,
                provider: other.to_string(),
                model,
                latency_ms: started.elapsed().as_millis() as u64,
                message: format!("unsupported provider '{other}'"),
                available_models: vec![],
            });
        }
    };

    match probe_provider_models(&cfg).await {
        Ok(models) => Json(TestLlmResponse {
            ok: true,
            provider,
            model,
            latency_ms: started.elapsed().as_millis() as u64,
            message: format!("Connected ({} models discovered).", models.len()),
            available_models: models,
        }),
        Err(err) => Json(TestLlmResponse {
            ok: false,
            provider,
            model,
            latency_ms: started.elapsed().as_millis() as u64,
            message: err.to_string(),
            available_models: vec![],
        }),
    }
}
