use super::{make_api_state, ApiState, TenantRole};

#[test]
fn unauthenticated_dev_fallback_does_not_attest_local_ipc() {
    let (state, _) = make_api_state("desktop", false);
    let request =
        |state: &ApiState, ipc| state.resolve_principal(None, ipc, None, "/api/v1/auth/me");
    assert_ne!(request(&state, None).unwrap().auth_method, "local_ipc");
    let secret = uuid::Uuid::new_v4().to_string();
    let desktop = state.with_ipc_secret(&secret);
    assert!(request(&desktop, None).is_none());
    assert_eq!(
        request(&desktop, Some(&secret)).unwrap().auth_method,
        "local_ipc"
    );
}

#[test]
fn a_demoted_platform_admin_cannot_reuse_a_signed_session() {
    let (state, _) = make_api_state("cloud", true);
    let (admin, _) = state
        .identity
        .create_user(
            "admin@example.test",
            "Admin",
            &uuid::Uuid::new_v4().to_string(),
            "default",
            TenantRole::Superadmin,
        )
        .unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let token = agistack_vault_auth::sign_session_token(
        &agistack_vault_auth::AuthClaims {
            user_id: admin.id.clone(),
            tenant_id: "default".into(),
            email: admin.email,
            role: TenantRole::Superadmin,
            issued_at_secs: now,
            expires_at_secs: now + 60,
            session_id: "admin-session".into(),
        },
        &state.jwt_secret,
    )
    .unwrap();
    let bearer = format!("Bearer {token}");
    let principal = || state.resolve_principal(Some(&bearer), None, None, "/api/v1/auth/me");
    assert!(principal().unwrap().is_platform_superadmin());
    state
        .identity
        .assign_membership("default", &admin.id, TenantRole::Owner)
        .unwrap();
    assert!(principal().is_none());
}
