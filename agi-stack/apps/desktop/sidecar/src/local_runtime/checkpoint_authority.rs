//! Checkpoint ownership, HITL authority validation, CORS, and workspace error helpers.

use super::*;

pub(super) fn desktop_run_outcome(state: &SessionState) -> (DesktopRunStatus, Option<String>) {
    match state.status {
        SessionStatus::Running => (
            DesktopRunStatus::Failed,
            Some("agent run returned while still running".to_string()),
        ),
        SessionStatus::AwaitingInput => {
            let status = match state.pending_hitl.as_ref().map(|request| request.kind) {
                Some(HitlKind::Permission) => DesktopRunStatus::NeedsApproval,
                _ => DesktopRunStatus::NeedsInput,
            };
            (status, None)
        }
        SessionStatus::Paused => (DesktopRunStatus::Paused, None),
        SessionStatus::Finished => (DesktopRunStatus::ReadyReview, None),
        SessionStatus::Failed => {
            let error = state
                .transcript
                .iter()
                .rev()
                .find(|entry| entry.role == Role::Answer)
                .map(|entry| entry.content.clone())
                .or_else(|| state.answer.clone())
                .unwrap_or_else(|| "agent session failed".to_string());
            (DesktopRunStatus::Failed, Some(error))
        }
        SessionStatus::Cancelled => (DesktopRunStatus::Cancelled, None),
    }
}

pub(super) fn checkpoint_matches_run(checkpoint: &SessionState, run: &DesktopRun) -> bool {
    checkpoint.session_id == run.conversation_id
        && checkpoint.goal == run.request_message
        && checkpoint.project_id.as_deref() == Some(run.project_id.as_str())
}

pub(super) fn has_checkpoint_terminalization_recovery_error(run: &DesktopRun) -> bool {
    run.error
        .as_deref()
        .is_some_and(|error| error.starts_with(CHECKPOINT_TERMINALIZATION_RECOVERY_ERROR_PREFIX))
}

pub(super) fn hitl_kind_name(kind: HitlKind) -> &'static str {
    match kind {
        HitlKind::Clarification => "clarification",
        HitlKind::Decision => "decision",
        HitlKind::EnvVar => "env_var",
        HitlKind::Permission => "permission",
        HitlKind::A2uiAction => "a2ui_action",
    }
}

pub(super) fn hitl_timeline_type(kind: HitlKind) -> &'static str {
    match kind {
        HitlKind::Clarification => "clarification_asked",
        HitlKind::Decision => "decision_asked",
        HitlKind::EnvVar => "env_var_requested",
        HitlKind::Permission => "permission_asked",
        HitlKind::A2uiAction => "a2ui_action_asked",
    }
}

pub(super) fn validate_pending_hitl_authority(
    request: &agistack_core::agent::types::HitlRequest,
) -> Result<(), String> {
    let Some(authority) = request.a2ui_action.as_deref() else {
        return if request.kind == HitlKind::A2uiAction {
            Err("A2UI HITL request is missing persisted action authority".to_string())
        } else {
            Ok(())
        };
    };
    if request.kind != HitlKind::A2uiAction {
        return Err("non-A2UI HITL request contains A2UI action authority".to_string());
    }
    if !authority.is_structurally_valid() {
        return Err("A2UI HITL request has invalid action authority".to_string());
    }
    Ok(())
}

pub(super) fn bounded_identifier(value: &str) -> bool {
    !value.is_empty() && value == value.trim() && value.len() <= 512
}

pub(super) fn local_cors_origins(renderer_origin: Option<&str>) -> Vec<HeaderValue> {
    let mut origins = vec![
        HeaderValue::from_static("agistack://app"),
        HeaderValue::from_static("http://localhost:5173"),
        HeaderValue::from_static("http://127.0.0.1:5173"),
    ];
    let Some(renderer_origin) = renderer_origin.filter(|value| !value.is_empty()) else {
        return origins;
    };
    let Some(origin) = Url::parse(renderer_origin).ok().and_then(|url| {
        let normalized = url.origin().ascii_serialization();
        (url.scheme() == "http"
            && local_provider_host(&url)
            && url.port().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none()
            && renderer_origin == normalized)
            .then_some(normalized)
    }) else {
        return origins;
    };
    let Ok(origin) = HeaderValue::from_str(&origin) else {
        return origins;
    };
    if !origins.contains(&origin) {
        origins.push(origin);
    }
    origins
}

pub(super) fn local_cors_layer() -> CorsLayer {
    let renderer_origin = std::env::var("AGISTACK_DESKTOP_RENDERER_ORIGIN").ok();
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(local_cors_origins(
            renderer_origin.as_deref(),
        )))
        .allow_methods([
            Method::DELETE,
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
        ])
        .allow_headers([
            AUTHORIZATION,
            CONTENT_TYPE,
            HeaderName::from_static("idempotency-key"),
            HeaderName::from_static("x-agistack-launch"),
            HeaderName::from_static("x-expected-revision"),
        ])
}

pub(super) type LocalJsonResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

pub(super) fn local_store_error(error: String) -> (StatusCode, Json<Value>) {
    eprintln!("desktop session store error: {error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "detail": "desktop session store unavailable" })),
    )
}

pub(super) fn local_bad_request(detail: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "detail": detail })))
}

pub(super) fn ensure_checkpoint_run_ownership(
    state: &LocalRuntimeState,
    run: &DesktopRun,
) -> Result<(), (StatusCode, Json<Value>)> {
    let authority = state
        .session_store
        .checkpoint_authority(&run.conversation_id)
        .map_err(local_store_error)?;
    if authority
        .as_ref()
        .is_some_and(|authority| !authority.matches_run(run))
    {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "detail": CHECKPOINT_CONTROL_AUTHORITY_ERROR })),
        ));
    }
    Ok(())
}

pub(super) async fn ensure_checkpoint_control_authority(
    state: &LocalRuntimeState,
    run: &DesktopRun,
) -> Result<(), (StatusCode, Json<Value>)> {
    ensure_checkpoint_run_ownership(state, run)?;
    if state
        .load_authoritative_checkpoint_for_run(run)
        .await
        .map_err(local_store_error)?
        .is_some()
    {
        return Ok(());
    }
    Err((
        StatusCode::CONFLICT,
        Json(json!({ "detail": CHECKPOINT_CONTROL_AUTHORITY_ERROR })),
    ))
}

pub(super) fn active_workspace_scope_error() -> (StatusCode, Json<Value>) {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "detail": "resource is outside the active workspace context" })),
    )
}

pub(super) fn ensure_active_project(
    authenticated: &AuthenticatedContext,
    project_id: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    if project_id == authenticated.workspace.project_id {
        Ok(())
    } else {
        Err(active_workspace_scope_error())
    }
}

pub(super) fn scoped_conversation(
    state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    conversation_id: &str,
) -> Result<LocalConversation, (StatusCode, Json<Value>)> {
    let conversation = state
        .session_store
        .conversation(conversation_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "conversation not found" })),
            )
        })?;
    ensure_active_project(authenticated, &conversation.project_id)?;
    if conversation.tenant_id != authenticated.workspace.tenant_id {
        return Err(active_workspace_scope_error());
    }
    Ok(conversation)
}

pub(super) fn ensure_active_workspace(
    state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    workspace_id: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    ensure_workspace_scope(
        state,
        authenticated,
        &authenticated.workspace.tenant_id,
        &authenticated.workspace.project_id,
        workspace_id,
    )
}

pub(super) fn ensure_workspace_scope(
    _state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    tenant_id: &str,
    project_id: &str,
    workspace_id: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    if tenant_id != authenticated.workspace.tenant_id {
        return Err(active_workspace_scope_error());
    }
    ensure_active_project(authenticated, project_id)?;

    let _ = workspace_id;
    Err(workspace_core_bridge::unavailable(
        "Workspace Core authority is unavailable",
    ))
}

pub(super) fn execution_environment_error(error: String) -> (StatusCode, Json<Value>) {
    (
        StatusCode::CONFLICT,
        Json(json!({
            "detail": error,
            "recovery_action": "fork",
        })),
    )
}

pub(super) fn authority_error(error: DesktopAuthorityError) -> (StatusCode, Json<Value>) {
    let status = match error {
        DesktopAuthorityError::ConversationNotFound => StatusCode::NOT_FOUND,
        DesktopAuthorityError::ProjectMismatch
        | DesktopAuthorityError::PlanNotReady
        | DesktopAuthorityError::PlanVersionMismatch
        | DesktopAuthorityError::PlanVersionConflict { .. }
        | DesktopAuthorityError::IdempotencyConflict => StatusCode::CONFLICT,
        DesktopAuthorityError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({ "detail": error.to_string() })))
}

pub(super) fn auth_context_error(error: AuthContextError) -> (StatusCode, Json<Value>) {
    let status = match error {
        AuthContextError::MembershipRequired => StatusCode::FORBIDDEN,
        AuthContextError::ProjectUnavailable => StatusCode::NOT_FOUND,
        AuthContextError::RevisionConflict { .. } | AuthContextError::IdempotencyConflict => {
            StatusCode::CONFLICT
        }
        AuthContextError::Storage(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, Json(json!({ "detail": error.to_string() })))
}

pub(super) fn resource_registry_error(error: ResourceRegistryError) -> (StatusCode, Json<Value>) {
    let detail = error.to_string();
    match error {
        ResourceRegistryError::NotFound => {
            (StatusCode::NOT_FOUND, Json(json!({ "detail": detail })))
        }
        ResourceRegistryError::AlreadyExists => (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "managed_resource_already_exists",
                "detail": detail,
            })),
        ),
        ResourceRegistryError::IdempotencyConflict => (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "managed_resource_idempotency_conflict",
                "detail": detail,
            })),
        ),
        ResourceRegistryError::Immutable { .. } => (
            StatusCode::CONFLICT,
            Json(json!({
                "code": "immutable_resource",
                "detail": detail,
            })),
        ),
        ResourceRegistryError::RevisionConflict { .. } => {
            (StatusCode::CONFLICT, Json(json!({ "detail": detail })))
        }
        ResourceRegistryError::InvalidMutation(_) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "code": "invalid_managed_resource_mutation",
                "detail": detail,
            })),
        ),
        ResourceRegistryError::Storage(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "detail": detail })),
        ),
    }
}
