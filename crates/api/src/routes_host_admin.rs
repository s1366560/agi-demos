//! Pure Host Admin routes covering the 5 Host responsibilities:
//! - Auth, Tenants, Users, Memberships, API Keys (`/auth/*`, `/tenants/*`, `/users/*`)
//! - Open RBAC Permissions Catalog & Security Audit (`/permissions/*`)
//! - Event Bus Management (`/events/*`)
//! - Dynamic Route Inspection (`/routes`)
//! - Live UI Assembly (`/ui/assembly`)

use agistack_runtime::{
    EventEnvelope, PrincipalContext, HOST_PERM_EVENTS_INSPECT, HOST_PERM_EVENTS_PUBLISH,
    HOST_PERM_PERMISSIONS_MANAGE, HOST_PERM_PLUGINS_INSPECT, HOST_PERM_PLUGINS_MANAGE,
    HOST_PERM_ROUTES_INSPECT, HOST_PERM_TENANTS_ADMIN, HOST_PERM_USERS_MANAGE,
};
use agistack_vault_auth::{sign_session_token, AuthClaims, TenantRole};
use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::contracts_host::{
    ApiKeySummaryDto, AssignMembershipRequest, AuthLoginRequest, AuthLoginResponse,
    CreateTenantRequest, CreateUserRequest, EventAuditDto, EventCatalogDto, GlobalNetworkPolicyDto,
    MembershipDto, MintApiKeyRequest, MintApiKeyResponse, PermissionCatalogDto, PrincipalDto,
    PublishEventRequest, RegisteredRouteDto, SecurityAuditDto, TenantDto,
    TestGlobalNetworkPolicyRequest, TestGlobalNetworkPolicyResponse, UiAssemblyDto,
    UiHostAccessDto, UpdateGlobalNetworkPolicyRequest, UserDto,
};
use crate::state::ApiState;

pub fn host_admin_routes() -> Router<ApiState> {
    Router::new()
        .route("/auth/login", post(auth_login))
        .route("/auth/me", get(auth_me))
        .route("/auth/api-keys", get(list_api_keys).post(create_api_key))
        .route("/tenants", get(list_tenants).post(create_tenant))
        .route(
            "/tenants/{id}/members",
            get(list_memberships).post(assign_membership),
        )
        .route("/users", get(list_users).post(create_user))
        .route("/permissions/catalog", get(list_permissions_catalog))
        .route("/permissions/audit", get(list_security_audit))
        .route(
            "/security/network-policy",
            get(get_global_network_policy).put(update_global_network_policy),
        )
        .route(
            "/security/network-policy/test",
            post(test_global_network_policy),
        )
        .route("/events/catalog", get(list_event_catalog))
        .route("/events/log", get(list_event_log))
        .route("/events/publish", post(publish_admin_event))
        .route("/routes", get(list_registered_routes))
        .route("/ui/assembly", get(get_ui_assembly))
        .route(
            "/ui/plugins/{id}/events",
            post(crate::plugin_events::publish),
        )
        .route("/ui/client-slots/reply", post(reply_client_slots))
}

fn require_perm(
    state: &ApiState,
    principal: &PrincipalContext,
    perm: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    state
        .kernel
        .permissions()
        .check_principal_permission(principal, perm)
        .map_err(|detail| {
            (
                StatusCode::FORBIDDEN,
                Json(json!({ "error": "forbidden", "permission": perm, "detail": detail })),
            )
        })
}

fn bad_req(msg: String) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg })))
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

fn ensure_tenant_access(
    principal: &PrincipalContext,
    target_tenant_id: &str,
) -> Result<(), (StatusCode, Json<Value>)> {
    if principal.is_platform_superadmin() || principal.tenant_id == target_tenant_id {
        Ok(())
    } else {
        Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": format!(
                    "cross-tenant access denied (caller tenant '{}', target tenant '{}')",
                    principal.tenant_id, target_tenant_id
                )
            })),
        ))
    }
}

fn ensure_role_assignable(
    principal: &PrincipalContext,
    target_role: TenantRole,
) -> Result<(), (StatusCode, Json<Value>)> {
    if target_role == TenantRole::Superadmin && !principal.is_platform_superadmin() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "only platform superadmins may grant superadmin role"
            })),
        ));
    }
    if target_role == TenantRole::Owner
        && !principal.is_platform_superadmin()
        && principal.role != "owner"
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "only tenant owners or platform superadmins may grant owner role"
            })),
        ));
    }
    Ok(())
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

async fn list_tenants(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<TenantDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    let items = state.identity.list_tenants().map_err(bad_req)?;
    let scoped = if principal.is_platform_superadmin() {
        items
    } else {
        items
            .into_iter()
            .filter(|t| t.id == principal.tenant_id)
            .collect()
    };
    Ok(Json(scoped.into_iter().map(Into::into).collect()))
}

async fn create_tenant(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<CreateTenantRequest>,
) -> Result<Json<TenantDto>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    if !principal.is_platform_superadmin() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "creating new tenants requires platform superadmin privilege"
            })),
        ));
    }
    let record = state
        .identity
        .ensure_tenant(&req.id, &req.name)
        .map_err(bad_req)?;
    Ok(Json(record.into()))
}

async fn list_users(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<UserDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_USERS_MANAGE)?;
    let items = if principal.is_platform_superadmin() {
        state.identity.list_users().map_err(bad_req)?
    } else {
        state
            .identity
            .list_users_for_tenant(&principal.tenant_id)
            .map_err(bad_req)?
    };
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

async fn create_user(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<CreateUserRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_USERS_MANAGE)?;
    ensure_tenant_access(&principal, &req.tenant_id)?;
    let role = TenantRole::parse(&req.role)
        .ok_or_else(|| bad_req(format!("invalid role '{}'", req.role)))?;
    ensure_role_assignable(&principal, role)?;
    let (user, membership) = state
        .identity
        .create_user(
            &req.email,
            &req.display_name,
            &req.password,
            &req.tenant_id,
            role,
        )
        .map_err(bad_req)?;
    Ok(Json(json!({
        "user": UserDto::from(user),
        "membership": MembershipDto::from(membership),
    })))
}

async fn list_memberships(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(tenant_id): Path<String>,
) -> Result<Json<Vec<MembershipDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    ensure_tenant_access(&principal, &tenant_id)?;
    let items = state
        .identity
        .list_memberships(&tenant_id)
        .map_err(bad_req)?;
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

async fn assign_membership(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Path(tenant_id): Path<String>,
    Json(req): Json<AssignMembershipRequest>,
) -> Result<Json<MembershipDto>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_TENANTS_ADMIN)?;
    ensure_tenant_access(&principal, &tenant_id)?;
    let role = TenantRole::parse(&req.role)
        .ok_or_else(|| bad_req(format!("invalid role '{}'", req.role)))?;
    ensure_role_assignable(&principal, role)?;
    if !principal.is_platform_superadmin() {
        let Some(existing_role) = state
            .identity
            .get_membership_role(&tenant_id, &req.user_id)
            .map_err(bad_req)?
        else {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "forbidden",
                    "detail": "only platform superadmins may attach external users to a tenant"
                })),
            ));
        };
        let is_target_superadmin = state
            .identity
            .user_has_superadmin_role(&req.user_id)
            .map_err(bad_req)?;
        if is_target_superadmin {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "error": "forbidden",
                    "detail": "only platform superadmins may modify a superadmin user's membership"
                })),
            ));
        }
        ensure_role_assignable(&principal, existing_role)?;
    }
    let rec = state
        .identity
        .assign_membership(&tenant_id, &req.user_id, role)
        .map_err(bad_req)?;
    Ok(Json(rec.into()))
}

async fn list_permissions_catalog(
    State(state): State<ApiState>,
) -> Json<Vec<PermissionCatalogDto>> {
    let items = state
        .kernel
        .permissions()
        .catalog()
        .into_iter()
        .map(Into::into)
        .collect();
    Json(items)
}

#[derive(Deserialize)]
struct LimitQuery {
    #[serde(default)]
    limit: Option<usize>,
}

async fn list_security_audit(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Query(q): Query<LimitQuery>,
) -> Result<Json<Vec<SecurityAuditDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_EVENTS_INSPECT)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 512);
    let raw = state.kernel.permissions().audit_log(limit);
    let items = if principal.is_platform_superadmin() {
        raw
    } else {
        raw.into_iter()
            .filter(|r| r.tenant_id == principal.tenant_id)
            .collect()
    };
    Ok(Json(items.into_iter().map(Into::into).collect()))
}

async fn list_event_catalog(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<EventCatalogDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_EVENTS_INSPECT)?;
    let items = state
        .kernel
        .events()
        .catalog()
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(Json(items))
}

async fn list_event_log(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Query(q): Query<LimitQuery>,
) -> Result<Json<Vec<EventAuditDto>>, (StatusCode, Json<Value>)> {
    require_perm(&state, &principal, HOST_PERM_EVENTS_INSPECT)?;
    let limit = q.limit.unwrap_or(100).clamp(1, 512);
    let tenant_filter = if principal.is_platform_superadmin() {
        None
    } else {
        Some(principal.tenant_id.as_str())
    };
    let items = state
        .kernel
        .events()
        .recent_events(tenant_filter, limit)
        .into_iter()
        .map(Into::into)
        .collect();
    Ok(Json(items))
}

async fn publish_admin_event(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<PublishEventRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if !principal.is_platform_superadmin() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "publishing host events requires platform superadmin privilege"
            })),
        ));
    }
    require_perm(&state, &principal, HOST_PERM_EVENTS_PUBLISH)?;
    let topic = req.topic.trim();
    if topic.is_empty() {
        return Err(bad_req("topic must not be empty".into()));
    }
    let delivered = state
        .kernel
        .events()
        .publish(EventEnvelope::new(
            topic.to_string(),
            "host.admin",
            &principal,
            req.payload,
        ))
        .await;
    Ok(Json(json!({ "topic": topic, "delivered": delivered })))
}

async fn list_registered_routes(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Result<Json<Vec<RegisteredRouteDto>>, (StatusCode, Json<Value>)> {
    use agistack_runtime::ScopedWsPort;
    require_perm(&state, &principal, HOST_PERM_ROUTES_INSPECT)?;
    let items = state
        .kernel
        .routes()
        .list()
        .into_iter()
        .chain(state.kernel.ws_routes().list_ws())
        .map(Into::into)
        .collect();
    Ok(Json(items))
}

async fn get_ui_assembly(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> impl axum::response::IntoResponse {
    let allowed = |permission| require_perm(&state, &principal, permission).is_ok();
    let plugin_admin = |permission| {
        crate::routes_plugins::require_plugin_admin(&state, &principal, permission).is_ok()
    };
    let actions = UiHostAccessDto {
        can_inspect_plugins: plugin_admin(HOST_PERM_PLUGINS_INSPECT),
        can_manage_plugins: plugin_admin(HOST_PERM_PLUGINS_MANAGE),
        can_manage_grants: plugin_admin(HOST_PERM_PERMISSIONS_MANAGE),
        can_admin_tenants: allowed(HOST_PERM_TENANTS_ADMIN),
        can_create_tenants: principal.is_platform_superadmin() && allowed(HOST_PERM_TENANTS_ADMIN),
        can_manage_users: allowed(HOST_PERM_USERS_MANAGE),
        can_inspect_events: allowed(HOST_PERM_EVENTS_INSPECT),
        can_publish_events: principal.is_platform_superadmin() && allowed(HOST_PERM_EVENTS_PUBLISH),
        can_inspect_routes: allowed(HOST_PERM_ROUTES_INSPECT),
        can_manage_network_policy: can_manage_network_policy(&state, &principal),
    };
    let mut dto = UiAssemblyDto::from(state.plugin_manager.ui_assembly().await);
    dto.session_plugins = Some(
        dto.active_plugins
            .iter()
            .filter(|id| state.plugin_manager.session_ui(id))
            .cloned()
            .collect(),
    );
    dto.parallel_plugins = Some(
        dto.active_plugins
            .iter()
            .filter(|id| state.plugin_manager.allows_parallel_ui(id))
            .cloned()
            .collect(),
    );
    if !actions.can_inspect_plugins {
        // Custom panels can still use their own authorized read routes.
        dto.settings_sections.retain_mut(|section| {
            section.revision = None;
            section.patch_fields = None;
            section.schema = None;
            section.ui_schema = json!({});
            section.value = json!({});
            section.secret_fields.clear();
            section.settings_view.is_some()
        });
    }
    dto.plugin_generations = Some(
        dto.active_plugins
            .iter()
            .filter_map(|id| {
                crate::plugin_events::generation(&state, id).map(|version| (id.clone(), version))
            })
            .collect(),
    );
    dto.host_access = Some(actions);
    (
        [(axum::http::header::CACHE_CONTROL, "private, no-store")],
        Json(dto),
    )
}

fn can_manage_network_policy(state: &ApiState, principal: &PrincipalContext) -> bool {
    principal.is_platform_superadmin()
        && require_perm(state, principal, HOST_PERM_PERMISSIONS_MANAGE).is_ok()
}

async fn get_global_network_policy(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
) -> Json<GlobalNetworkPolicyDto> {
    let can_manage = can_manage_network_policy(&state, &principal);
    Json(state.network_policy.get(&state.profile, can_manage).await)
}

async fn update_global_network_policy(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<UpdateGlobalNetworkPolicyRequest>,
) -> Result<Json<GlobalNetworkPolicyDto>, (StatusCode, Json<Value>)> {
    if !can_manage_network_policy(&state, &principal) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "updating global network security policy requires host administrator privilege"
            })),
        ));
    }
    let updated = state
        .network_policy
        .update(&state.kernel, &principal, &state.profile, req)
        .await?;
    Ok(Json(updated))
}

async fn test_global_network_policy(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(mut req): Json<TestGlobalNetworkPolicyRequest>,
) -> Result<Json<TestGlobalNetworkPolicyResponse>, (StatusCode, Json<Value>)> {
    if req.policy.is_some() && !can_manage_network_policy(&state, &principal) {
        // Non-administrators may only test against the active policy, not arbitrary drafts.
        req.policy = None;
    }
    let outcome = state.network_policy.test_url(req).await?;
    Ok(Json(outcome))
}

async fn reply_client_slots(
    State(state): State<ApiState>,
    Extension(principal): Extension<PrincipalContext>,
    Json(req): Json<crate::contracts_dynamic::ClientSlotsReplyRequest>,
) -> Result<Json<Value>, (StatusCode, Json<Value>)> {
    if state
        .plugin_manager
        .profile_name()
        .eq_ignore_ascii_case("cloud")
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "error": "forbidden",
                "detail": "client_slots inspection is disabled on the cloud profile"
            })),
        ));
    }
    require_perm(&state, &principal, HOST_PERM_EVENTS_INSPECT)?;
    let request_id = req.request_id.trim().to_string();
    if request_id.is_empty() {
        return Err(bad_req("request_id must not be empty".to_string()));
    }
    let snapshot: agistack_plugins::client_slots::ClientSlotsSnapshot = req.into();
    state
        .plugin_manager
        .submit_client_slots_reply(&request_id, &principal.tenant_id, snapshot)
        .map_err(|detail| {
            let status = if detail.contains("denied") {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({ "error": detail })))
        })?;
    Ok(Json(json!({ "accepted": true, "request_id": request_id })))
}
