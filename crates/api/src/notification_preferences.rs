//! Private per-account switches. The server never accepts notification data
//! and never mutates a plugin's authorization on this route.
use agistack_runtime::PrincipalContext;
use axum::extract::{Extension, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::state::ApiState;

#[derive(Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct NotificationPreferenceDto {
    pub plugin_id: String,
    pub enabled: bool,
    pub revision: u32,
}

#[derive(Serialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct NotificationPreferencesDto {
    pub tenant_id: String,
    pub user_id: String,
    pub preferences: Vec<NotificationPreferenceDto>,
}

#[derive(Deserialize, TS)]
#[serde(deny_unknown_fields)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct UpdateNotificationPreferenceRequest {
    pub expected_tenant_id: String,
    pub expected_user_id: String,
    pub plugin_id: String,
    pub expected_revision: u32,
    pub enabled: bool,
}

pub(crate) async fn read(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<impl IntoResponse, StatusCode> {
    let rows = state
        .identity
        .notification_preferences(&state.profile, &principal.tenant_id, &principal.user_id)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let snapshot = NotificationPreferencesDto {
        tenant_id: principal.tenant_id,
        user_id: principal.user_id,
        preferences: rows
            .into_iter()
            .map(|row| NotificationPreferenceDto {
                plugin_id: row.plugin_id,
                enabled: row.enabled,
                revision: row.revision,
            })
            .collect(),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(snapshot)))
}

pub(crate) async fn update(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(change): Json<UpdateNotificationPreferenceRequest>,
) -> Result<impl IntoResponse, StatusCode> {
    // These are preconditions only. The authenticated principal always chooses
    // the database key, including on a reconnect from another account.
    if change.expected_tenant_id != principal.tenant_id
        || change.expected_user_id != principal.user_id
    {
        return Err(StatusCode::CONFLICT);
    }
    if !state
        .plugin_manager
        .notifications_granted(&change.plugin_id)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let stored = state
        .identity
        .set_notification_preference(
            &state.profile,
            &principal.tenant_id,
            &principal.user_id,
            &change.plugin_id,
            change.enabled,
            change.expected_revision,
        )
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    if !stored {
        return Err(StatusCode::CONFLICT);
    }
    read(State(state), Extension(principal)).await
}
