//! Host authentication, API key (`as_sk_`), and revocable device token (`as_dev_`) routes.
//!
//! Extracted from `routes_host_admin.rs` to keep both modules compact and focused.

use agistack_runtime::{PrincipalContext, HOST_PERM_TENANTS_ADMIN};
use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole};
use axum::extract::{Extension, Path, State};
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::contracts_device_auth::{
    MintDeviceTokenRequest, MintDeviceTokenResponse, RevokeDeviceTokensResponse, RevokeKeyResponse,
};
use crate::contracts_host::{
    ApiKeySummaryDto, AuthLoginRequest, AuthLoginResponse, MintApiKeyRequest, MintApiKeyResponse,
    PrincipalDto,
};
use crate::routes_host_admin::{bad_req, ensure_role_assignable, require_perm};
use crate::state::ApiState;

pub fn host_auth_routes() -> Router<ApiState> {
    Router::new()
        .route("/auth/login", post(auth_login))
        .route("/auth/me", get(auth_me))
        .route(
            "/auth/me/notification-preferences",
            get(crate::notification_preferences::read).put(crate::notification_preferences::update),
        )
        .route("/auth/api-keys", get(list_api_keys).post(create_api_key))
        .route("/auth/api-keys/{id}", delete(revoke_api_key))
        .route("/auth/device-tokens", post(create_device_token))
        .route("/auth/device-tokens/{id}", delete(revoke_device_token))
        .route(
            "/auth/devices/{device_id}/tokens",
            delete(revoke_tokens_for_device),
        )
}

async fn auth_login(
    State(state): State<ApiState>,
    Json(req): Json<AuthLoginRequest>,
) -> Result<Json<AuthLoginResponse>, (StatusCode, Json<Value>)> {
    if req.email.trim().is_empty() || req.password.is_empty() {
        return Err(bad_req("email and password are required".into()));
    }
    let (user, tenant_id, role) = state
        .identity
        .authenticate_user(&req.email, &req.password, req.tenant_id.as_deref())
        .map_err(|e| (StatusCode::UNAUTHORIZED, Json(json!({ "error": e }))))?;

    if state.require_auth && role != TenantRole::Superadmin {
        if let Some(ref guard) = state.governance_guard {
            if let Err(denial) = guard.ensure_tenant_active(&tenant_id).await {
                let (code, err_name, msg) = crate::governance::denial_parts(denial);
                return Err((code, Json(json!({ "error": err_name, "message": msg }))));
            }
        }
    }

    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let claims = AuthClaims {
        user_id: user.id.clone(),
        tenant_id: tenant_id.clone(),
        email: user.email.clone(),
        role,
        session_id: format!("auth-{}", Uuid::new_v4()),
        issued_at_secs: now_secs,
        expires_at_secs: now_secs + 86_400,
    };
    let token = sign_session_token(&claims, &state.jwt_secret).map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
    })?;
    Ok(Json(AuthLoginResponse {
        token,
        user_id: user.id,
        email: user.email,
        tenant_id,
        role: role.as_str().to_string(),
    }))
}

async fn auth_me(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Json<PrincipalDto> {
    let mut user = PrincipalDto::from(principal);
    user.project_id = Some(state.project_id);
    Json(user)
}

async fn list_api_keys(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<ApiKeySummaryDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    let items = state
        .identity
        .list_api_keys(&principal.tenant_id)
        .map_err(bad_req)?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

async fn create_api_key(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<MintApiKeyRequest>,
) -> Result<Json<MintApiKeyResponse>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    let label = req.label.trim().to_string();
    if label.is_empty() {
        return Err(bad_req("api key label is required".into()));
    }
    let role = match req.role.as_deref() {
        Some(raw) => {
            TenantRole::parse(raw).ok_or_else(|| bad_req(format!("invalid role '{raw}'")))?
        }
        None => TenantRole::Member,
    };
    ensure_role_assignable(&principal, role)?;
    let (summary, minted) = state
        .identity
        .mint_tenant_api_key(&principal.tenant_id, &principal.user_id, &label, role)
        .map_err(bad_req)?;
    Ok(Json(MintApiKeyResponse {
        key_id: summary.id,
        prefix: minted.key_prefix,
        plaintext_key: minted.plaintext_once,
        label,
        role: role.as_str().to_string(),
    }))
}

async fn revoke_api_key(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(key_id): Path<String>,
) -> Result<Json<RevokeKeyResponse>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    let revoked = state
        .identity
        .revoke_api_key(&principal.tenant_id, key_id.trim(), None)
        .map_err(bad_req)?;
    if !revoked {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "api key not found" })),
        ));
    }
    Ok(Json(RevokeKeyResponse {
        key_id: key_id.trim().to_string(),
        revoked: true,
    }))
}

fn require_authenticated(principal: &PrincipalContext) -> Result<(), (StatusCode, Json<Value>)> {
    if principal.auth_method == "none" || principal.user_id.trim().is_empty() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "authentication required" })),
        ));
    }
    Ok(())
}

/// Mint a revocable, least-privilege `as_dev_` token bound to `(tenant_id, user_id, device_id)`.
/// Regular `member` (and above) can mint for their own device; `viewer` is rejected (403);
/// minted role is ALWAYS capped at `TenantRole::Member` (never `admin`/`owner`/`superadmin`).
async fn create_device_token(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<MintDeviceTokenRequest>,
) -> Result<impl IntoResponse, (StatusCode, Json<Value>)> {
    require_authenticated(&principal)?;
    if principal.auth_method == "device_token" {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "device tokens cannot mint additional device tokens"
            })),
        ));
    }
    let caller_role = TenantRole::parse(&principal.role).ok_or_else(|| {
        (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "forbidden", "detail": "unknown principal role" })),
        )
    })?;
    if caller_role < TenantRole::Member {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "viewer role cannot mint device tokens"
            })),
        ));
    }

    let device_id = req.device_id.trim().to_string();
    let label = req
        .device_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(device_id.as_str())
        .to_string();
    // Least-privilege cap: device tokens never carry tenant-admin/owner/superadmin privileges.
    let device_role = TenantRole::Member;
    let (summary, minted) = state
        .identity
        .mint_device_token(
            &principal.tenant_id,
            &principal.user_id,
            &device_id,
            &label,
            device_role,
        )
        .map_err(bad_req)?;

    let body = MintDeviceTokenResponse {
        key_id: summary.id,
        device_id,
        prefix: minted.key_prefix,
        token: minted.plaintext_once,
        role: device_role.as_str().to_string(),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(body)))
}

async fn revoke_device_token(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(key_id): Path<String>,
) -> Result<Json<RevokeKeyResponse>, (StatusCode, Json<Value>)> {
    require_authenticated(&principal)?;
    let is_tenant_admin = require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN).is_ok();
    let caller_user_filter = (!is_tenant_admin).then_some(principal.user_id.as_str());
    let revoked = state
        .identity
        .revoke_device_token(&principal.tenant_id, key_id.trim(), caller_user_filter)
        .map_err(bad_req)?;
    if !revoked {
        return Err((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "device token not found" })),
        ));
    }
    Ok(Json(RevokeKeyResponse {
        key_id: key_id.trim().to_string(),
        revoked: true,
    }))
}

async fn revoke_tokens_for_device(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(device_id): Path<String>,
) -> Result<Json<RevokeDeviceTokensResponse>, (StatusCode, Json<Value>)> {
    require_authenticated(&principal)?;
    let clean_device = device_id.trim().to_string();
    if clean_device.is_empty() {
        return Err(bad_req("device_id must not be empty".into()));
    }
    let revoked_count = state
        .identity
        .revoke_device_tokens(&principal.tenant_id, &principal.user_id, &clean_device)
        .map_err(bad_req)?;
    Ok(Json(RevokeDeviceTokensResponse {
        device_id: clean_device,
        revoked_count,
    }))
}
