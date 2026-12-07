//! My-Work queue projection and hierarchy pagination HTTP routes.

use super::*;

pub(super) fn my_work_group(status: DesktopRunStatus) -> Option<&'static str> {
    match status {
        DesktopRunStatus::NeedsApproval => Some("needs_approval"),
        DesktopRunStatus::ReadyReview => Some("ready_review"),
        DesktopRunStatus::Queued | DesktopRunStatus::Running => Some("running"),
        DesktopRunStatus::NeedsInput
        | DesktopRunStatus::Paused
        | DesktopRunStatus::Failed
        | DesktopRunStatus::Disconnected
        | DesktopRunStatus::Interrupted => Some("needs_input"),
        DesktopRunStatus::Completed | DesktopRunStatus::Cancelled => None,
    }
}

pub(super) fn my_work_required_action(status: DesktopRunStatus) -> &'static str {
    match status {
        DesktopRunStatus::NeedsApproval => "review_approval",
        DesktopRunStatus::ReadyReview => "review_result",
        DesktopRunStatus::Queued | DesktopRunStatus::Running => "observe",
        DesktopRunStatus::NeedsInput => "provide_input",
        DesktopRunStatus::Paused => "resume",
        DesktopRunStatus::Disconnected => "reattach",
        DesktopRunStatus::Interrupted | DesktopRunStatus::Failed => "inspect_failure",
        DesktopRunStatus::Completed | DesktopRunStatus::Cancelled => "none",
    }
}

pub(super) fn my_work_capability_mode(
    capability_mode: ConversationCapabilityMode,
) -> Option<ConversationCapabilityMode> {
    match capability_mode {
        ConversationCapabilityMode::Work | ConversationCapabilityMode::Code => {
            Some(capability_mode)
        }
        ConversationCapabilityMode::Unavailable => None,
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum DesktopMyWorkAuthorityKind {
    DesktopRun,
}

#[derive(Debug, Serialize)]
pub(super) struct DesktopMyWorkItem {
    pub(super) id: String,
    pub(super) authority_kind: DesktopMyWorkAuthorityKind,
    pub(super) authority_id: String,
    pub(super) attempt_number: Option<u64>,
    pub(super) run_id: String,
    pub(super) conversation_id: String,
    pub(super) workspace_id: Option<String>,
    pub(super) project_id: String,
    pub(super) title: String,
    pub(super) capability_mode: Option<ConversationCapabilityMode>,
    pub(super) group: &'static str,
    pub(super) status: DesktopRunStatus,
    pub(super) required_action: &'static str,
    pub(super) revision: u64,
    pub(super) permission_profile: DesktopPermissionProfile,
    pub(super) environment: Option<DesktopExecutionEnvironment>,
    pub(super) error: Option<String>,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    pub(super) last_heartbeat_at: Option<String>,
    pub(super) workspace_name: Option<String>,
    pub(super) summary: Option<String>,
    pub(super) phase: Option<String>,
    pub(super) progress: Option<u64>,
}

pub(super) async fn list_project_my_work(
    State(state): State<Arc<LocalRuntimeState>>,
    Path(project_id): Path<String>,
) -> LocalJsonResult {
    let runs = state
        .session_store
        .list_project_attention_runs(&project_id)
        .map_err(local_store_error)?;
    let mut items = Vec::with_capacity(runs.len());
    for run in runs {
        let Some(group) = my_work_group(run.status) else {
            continue;
        };
        let conversation = state
            .session_store
            .conversation(&run.conversation_id)
            .map_err(local_store_error)?
            .ok_or_else(|| {
                (
                    StatusCode::CONFLICT,
                    Json(json!({ "detail": "run conversation is unavailable" })),
                )
            })?;
        if conversation.project_id != project_id {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({ "detail": "run conversation project mismatch" })),
            ));
        }
        let workspace_name = None;
        let plan = state
            .session_store
            .plan_version_for_projection(&run.plan_version_id)
            .map_err(local_store_error)?;
        let (summary, phase, progress) = my_work_plan_projection(plan.as_ref());
        items.push(DesktopMyWorkItem {
            id: run.id.clone(),
            authority_kind: DesktopMyWorkAuthorityKind::DesktopRun,
            authority_id: run.id.clone(),
            attempt_number: None,
            run_id: run.id,
            conversation_id: run.conversation_id,
            workspace_id: conversation.workspace_id,
            project_id: run.project_id,
            title: conversation.title,
            capability_mode: my_work_capability_mode(conversation.capability_mode),
            group,
            status: run.status,
            required_action: my_work_required_action(run.status),
            revision: run.revision,
            permission_profile: run.permission_profile,
            environment: run.environment,
            error: run.error,
            created_at: run.created_at,
            updated_at: run.updated_at,
            last_heartbeat_at: run.last_heartbeat_at,
            workspace_name,
            summary,
            phase,
            progress,
        });
    }

    Ok(Json(json!({
        "project_id": project_id,
        "items": items,
        "total": items.len(),
    })))
}

pub(super) fn my_work_plan_projection(
    plan: Option<&authority_store::DesktopPlanVersion>,
) -> (Option<String>, Option<String>, Option<u64>) {
    let Some(plan) = plan else {
        return (None, None, None);
    };
    let completed = plan
        .tasks
        .iter()
        .filter(|task| task.get("status").and_then(Value::as_str) == Some("completed"))
        .count();
    let progress =
        (!plan.tasks.is_empty()).then_some(((completed as u64) * 100) / (plan.tasks.len() as u64));
    let current = plan
        .tasks
        .iter()
        .find(|task| task.get("status").and_then(Value::as_str) == Some("in_progress"))
        .or_else(|| {
            plan.tasks
                .iter()
                .find(|task| task.get("status").and_then(Value::as_str) == Some("pending"))
        })
        .or_else(|| plan.tasks.last());
    let structured_text = |task: &Value, field: &str| {
        task.get(field)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string)
    };
    let phase = current.and_then(|task| {
        structured_text(task, "title").or_else(|| structured_text(task, "content"))
    });
    let summary = current.and_then(|task| {
        structured_text(task, "result_summary")
            .or_else(|| structured_text(task, "description"))
            .or_else(|| structured_text(task, "title"))
            .or_else(|| structured_text(task, "content"))
    });
    (summary, phase, progress)
}

pub(super) const HIERARCHY_MAX_PAGE_SIZE: usize = 500;

#[derive(Debug, Default, Deserialize)]
pub(super) struct HierarchyListQuery {
    pub(super) limit: Option<usize>,
    pub(super) offset: Option<usize>,
}

pub(super) fn hierarchy_page_bounds(
    query: &HierarchyListQuery,
    default_limit: usize,
) -> Result<(usize, usize, usize), (StatusCode, Json<Value>)> {
    let limit = query.limit.unwrap_or(default_limit);
    let offset = query.offset.unwrap_or_default();
    if !(1..=HIERARCHY_MAX_PAGE_SIZE).contains(&limit) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "invalid hierarchy pagination" })),
        ));
    }
    let end = offset.checked_add(limit).ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "invalid hierarchy pagination" })),
        )
    })?;
    Ok((limit, offset, end))
}

pub(super) async fn list_tasks(
    State(_state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(workspace_id): Path<String>,
) -> LocalJsonResult {
    let _ = (authenticated, workspace_id);
    Err(workspace_core_bridge::unavailable(
        "Workspace Core authority is unavailable",
    ))
}

pub(super) async fn plan_snapshot(
    State(_state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(workspace_id): Path<String>,
) -> LocalJsonResult {
    let _ = (authenticated, workspace_id);
    Err(workspace_core_bridge::unavailable(
        "Workspace Core authority is unavailable",
    ))
}
