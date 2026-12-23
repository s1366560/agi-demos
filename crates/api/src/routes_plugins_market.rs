//! Plugin marketplace, updates, and trusted publisher HTTP handlers.

use agistack_plugins::{MarketSearchQuery, PluginUpdateReviewDto};
use agistack_runtime::{
    PrincipalContext, HOST_PERM_PERMISSIONS_MANAGE, HOST_PERM_PLUGINS_INSPECT,
    HOST_PERM_PLUGINS_MANAGE,
};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::contracts_plugins::{
    AddTrustedPublisherRequest, MarketIndexConfigDto, MarketIndexRefreshRequest,
    MarketIndexRefreshResultDto, MarketSearchResponseDto, MarketVersionDto,
    PluginBatchUpdateRequest, PluginReleaseDto, PluginTaskDto, PluginUpdateCandidateDto,
    PluginUpdatePreviewRequest, PluginUpdateRequestDto, TrustedPublisherDto,
};
use crate::routes_plugins::{bad_request, require_plugin_admin};
use crate::state::ApiState;

pub(super) async fn update_plugin(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
    body: Option<Json<PluginUpdateRequestDto>>,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let mut req = body.map(|Json(d)| d).unwrap_or_default();
    let migration = req.session_document_migration.take();
    let ui = req.ui_module_migration.take();
    let allow_notifications = req.allow_notifications.take();
    if migration.is_some()
        || ui.is_some()
        || allow_notifications.is_some()
        || req
            .approved_review
            .as_ref()
            .is_some_and(PluginUpdateReviewDto::requires_consent)
    {
        require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
    }
    let task = if let Some(mut review) = req.approved_review.take() {
        if let Some(allow) = allow_notifications {
            if review.allow_notifications.is_some() {
                return Err(bad_request("duplicate notification selection".into()));
            }
            review.allow_notifications = Some(allow);
        }
        if migration.is_some()
            || ui.is_some()
            || id != review.plugin_id
            || req.target_version.as_ref() != Some(&review.target_version)
            || req.expected_sha256.as_ref() != Some(&review.expected_sha256)
        {
            return Err(bad_request(
                "update does not match the reviewed release".into(),
            ));
        }
        state
            .plugin_manager
            .enqueue_confirmed_update(&id, req.into(), review)
    } else {
        state.plugin_manager.enqueue_update_with_notifications(
            &id,
            req.into(),
            migration,
            ui,
            allow_notifications,
        )
    }
    .map_err(bad_request)?;
    Ok(Json(task.into()))
}

#[derive(Deserialize)]
pub(super) struct UpdateCheckQuery {
    #[serde(default)]
    refresh: bool,
}

pub(super) async fn check_plugin_updates(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Query(query): Query<UpdateCheckQuery>,
) -> Result<Json<Vec<PluginUpdateCandidateDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let updates = state
        .plugin_manager
        .check_updates(query.refresh)
        .await
        .map_err(bad_request)?;
    Ok(Json(updates.into_iter().map(Into::into).collect()))
}

pub(super) async fn preview_plugin_updates(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PluginUpdatePreviewRequest>,
) -> Result<Json<Vec<PluginUpdateReviewDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    state
        .plugin_manager
        .preview_updates(req.plugin_ids)
        .await
        .map(Json)
        .map_err(bad_request)
}

pub(super) async fn apply_plugin_updates(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    body: Option<Json<PluginBatchUpdateRequest>>,
) -> Result<Json<Vec<PluginTaskDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let req = body.map(|Json(req)| req).unwrap_or_default();
    let tasks = if let Some(reviews) = req.reviewed_updates {
        if req.plugin_ids.is_some() {
            return Err(bad_request(
                "select plugin_ids or reviewed_updates, not both".into(),
            ));
        }
        if reviews.iter().any(PluginUpdateReviewDto::requires_consent) {
            require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
        }
        state
            .plugin_manager
            .enqueue_confirmed_updates(reviews)
            .await
    } else {
        state
            .plugin_manager
            .enqueue_batch_update(req.plugin_ids)
            .await
    }
    .map_err(bad_request)?;
    Ok(Json(tasks.into_iter().map(Into::into).collect()))
}

pub(super) async fn list_trusted_publishers(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<TrustedPublisherDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let list = state
        .plugin_manager
        .list_trusted_publishers()
        .map_err(bad_request)?;
    Ok(Json(list.into_iter().map(Into::into).collect()))
}

pub(super) async fn add_trusted_publisher(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<AddTrustedPublisherRequest>,
) -> Result<Json<TrustedPublisherDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let entry = state
        .plugin_manager
        .add_trusted_publisher(&req.public_key_ed25519, req.label)
        .map_err(bad_request)?;
    Ok(Json(entry.into()))
}

pub(super) async fn remove_trusted_publisher(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(key_id): Path<String>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let removed = state
        .plugin_manager
        .remove_trusted_publisher(&key_id)
        .map_err(bad_request)?;
    Ok(Json(json!({ "key_id": key_id, "removed": removed })))
}

pub(super) async fn list_market_indexes(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<MarketIndexConfigDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    Ok(Json(
        state
            .plugin_manager
            .list_indexes()
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

pub(super) async fn replace_market_indexes(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(next): Json<Vec<MarketIndexConfigDto>>,
) -> Result<Json<Vec<MarketIndexConfigDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let parsed: Result<Vec<_>, _> = next.into_iter().map(TryInto::try_into).collect();
    let saved = state
        .plugin_manager
        .replace_indexes(parsed.map_err(bad_request)?)
        .map_err(bad_request)?;
    Ok(Json(saved.into_iter().map(Into::into).collect()))
}

pub(super) async fn refresh_market_indexes(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    body: Option<Json<MarketIndexRefreshRequest>>,
) -> Result<Json<Vec<MarketIndexRefreshResultDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let index_id = body.and_then(|Json(req)| req.index_id);
    let results = state
        .plugin_manager
        .refresh_indexes(index_id.as_deref())
        .await;
    Ok(Json(results.into_iter().map(Into::into).collect()))
}

#[derive(Deserialize)]
pub(super) struct MarketSearchParams {
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    index_id: Option<String>,
    #[serde(default)]
    sort: Option<String>,
    #[serde(default)]
    installed_only: Option<bool>,
    #[serde(default)]
    updates_only: Option<bool>,
    #[serde(default)]
    refresh: Option<bool>,
    #[serde(default)]
    page: Option<usize>,
    #[serde(default)]
    page_size: Option<usize>,
}

pub(super) async fn search_market(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Query(p): Query<MarketSearchParams>,
) -> Result<Json<MarketSearchResponseDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let query = MarketSearchQuery {
        query: p.q,
        category: p.category,
        kind: p.kind,
        index_id: p.index_id,
        sort: p.sort,
        installed_only: p.installed_only.unwrap_or(false),
        updates_only: p.updates_only.unwrap_or(false),
        force_refresh: p.refresh.unwrap_or(false),
        page: p.page.unwrap_or(1),
        page_size: p.page_size.unwrap_or(24),
    };
    Ok(Json(
        state.plugin_manager.search_market(&query).await.into(),
    ))
}

pub(super) async fn list_market_versions(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<Vec<MarketVersionDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let versions = state
        .plugin_manager
        .market_versions(&id)
        .await
        .map_err(bad_request)?;
    Ok(Json(versions.into_iter().map(Into::into).collect()))
}

pub(super) async fn get_bootstrap_status(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<crate::contracts_plugins::BootstrapStateDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    Ok(Json(state.plugin_manager.bootstrap_state().into()))
}

pub(super) async fn retry_bootstrap(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<crate::contracts_plugins::BootstrapStateDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    Ok(Json(state.plugin_manager.start_bootstrap_retry().into()))
}

pub(super) async fn list_market_packs(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<crate::contracts_plugins::MarketPackSummaryDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let packs = state.plugin_manager.list_market_packs().await;
    Ok(Json(packs.into_iter().map(Into::into).collect()))
}

pub(super) async fn plan_market_install(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<crate::contracts_plugins::PluginInstallPlanRequest>,
) -> Result<Json<crate::contracts_plugins::InstallPlanDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let plan = state
        .plugin_manager
        .resolve_install_plan(&req.specs)
        .await
        .map_err(bad_request)?;
    Ok(Json(plan.into()))
}

pub(super) async fn install_plugin_batch(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<crate::contracts_plugins::PluginBatchInstallRequest>,
) -> Result<Json<crate::contracts_plugins::PluginBatchInstallResponseDto>, (StatusCode, Json<Value>)>
{
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let notification_grants = req.notification_grants.as_deref().unwrap_or_default();
    if !notification_grants.is_empty() {
        require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
    }
    let result = state
        .plugin_manager
        .enqueue_batch_install_with_notifications(
            &req.specs,
            req.accept_risk,
            req.accept_compat_exception,
            &req.plan_sha256,
            notification_grants,
        )
        .await
        .map_err(bad_request)?;
    Ok(Json(result.into()))
}

pub(super) async fn release(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(id): Path<String>,
) -> Result<Json<PluginReleaseDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    let release = state
        .plugin_manager
        .parallel_release(&id)
        .await
        .map_err(bad_request)?;
    Ok(Json(release.into()))
}

pub(super) async fn rollback_review(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path((id, revision)): Path<(String, u64)>,
) -> Result<Json<Option<PluginUpdateReviewDto>>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_INSPECT)?;
    state
        .plugin_manager
        .rollback_review(&id, revision)
        .map(Json)
        .map_err(bad_request)
}

// Legacy callers send either no bytes or an empty object. Ignore only JSON
// whitespace around the two braces, never a partial review or malformed JSON.
fn plain_rollback(body: &[u8]) -> bool {
    body.is_empty()
        || body
            .iter()
            .copied()
            .filter(|byte| !matches!(*byte, b' ' | b'\t' | b'\n' | b'\r'))
            .eq(*b"{}")
}

fn rollback_approval(body: &[u8]) -> Result<PluginUpdateReviewDto, (StatusCode, Json<Value>)> {
    // Serde can also decode a struct from a positional array. Require an
    // object and decode the original bytes to retain duplicate-field checks.
    let invalid = || bad_request("invalid rollback approval".into());
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(invalid());
    }
    serde_json::from_slice(body).map_err(|_| invalid())
}

pub(super) async fn rollback(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path((id, revision)): Path<(String, u64)>,
    body: axum::body::Bytes,
) -> Result<Json<PluginTaskDto>, (StatusCode, Json<Value>)> {
    require_plugin_admin(&state, &principal, HOST_PERM_PLUGINS_MANAGE)?;
    let task = if plain_rollback(&body) {
        state.plugin_manager.enqueue_rollback(&id, revision)
    } else {
        require_plugin_admin(&state, &principal, HOST_PERM_PERMISSIONS_MANAGE)?;
        let review = rollback_approval(&body)?;
        state
            .plugin_manager
            .enqueue_confirmed_rollback(&id, revision, review)
    }
    .map_err(bad_request)?;
    Ok(Json(task.into()))
}

#[cfg(test)]
mod rollback_body_tests {
    use super::*;

    fn review() -> PluginUpdateReviewDto {
        PluginUpdateReviewDto {
            permissions_optional: None,
            allow_notifications: None,
            notification_granted: None,
            plugin_id: "agistack.skills-rules".into(),
            current_version: "0.3.4".into(),
            target_version: "0.3.0".into(),
            previous_signer_key_id: "publisher".into(),
            signer_key_id: "publisher".into(),
            expected_sha256: "a".repeat(64),
            missing_permissions: vec!["event:handle:tools.invoke.load_skill".into()],
            review_token: "b".repeat(64),
        }
    }

    #[test]
    fn legacy_empty_body_and_empty_json_object_do_not_grant_permissions() {
        for body in ["", "{}", " \r\n { \t }\n"] {
            assert!(plain_rollback(body.as_bytes()), "{body:?}");
        }
    }

    #[test]
    fn accepts_the_review_object_intact() {
        let expected = review();
        let body = serde_json::to_vec(&expected).unwrap();
        assert!(!plain_rollback(&body));
        assert_eq!(rollback_approval(&body).unwrap(), expected);
    }

    #[test]
    fn rejects_malformed_and_ambiguous_inputs_without_plain_fallback() {
        let valid = serde_json::to_string(&review()).unwrap();
        let positional = json!([
            "agistack.skills-rules",
            "0.3.4",
            "0.3.0",
            "publisher",
            "publisher",
            "a".repeat(64),
            ["event:handle:tools.invoke.load_skill"],
            "b".repeat(64)
        ]);
        let duplicate = valid.replacen('{', r#"{"review_token":"other","#, 1);
        let extra = valid.replacen('{', r#"{"unknown":false,"#, 1);
        for body in [
            " ",
            "null",
            "[]",
            "false",
            "\"{}\"",
            "{",
            "{}{}",
            "{\u{000c}}",
            r#"{"approved_review":null}"#,
            r#"{"plugin_id":"agistack.skills-rules"}"#,
            &extra,
            &duplicate,
            &positional.to_string(),
        ] {
            assert!(!plain_rollback(body.as_bytes()), "{body:?}");
            assert_eq!(
                rollback_approval(body.as_bytes()).unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
        }
    }
}
