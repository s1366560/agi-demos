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
fn a_demoted_user_cannot_reuse_a_signed_session_or_ticket() {
    for (initial, reduced) in [
        (TenantRole::Superadmin, TenantRole::Owner),
        (TenantRole::Owner, TenantRole::Member),
        (TenantRole::Member, TenantRole::Viewer),
    ] {
        check_demotion(initial, reduced);
    }
}

fn check_demotion(initial: TenantRole, reduced: TenantRole) {
    let (state, _) = make_api_state("cloud", true);
    let (admin, _) = state
        .identity
        .create_user(
            "admin@example.test",
            "Admin",
            &uuid::Uuid::new_v4().to_string(),
            "default",
            initial,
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
            role: initial,
            issued_at_secs: now,
            expires_at_secs: now + 60,
            session_id: "admin-session".into(),
        },
        &state.jwt_secret,
    )
    .unwrap();
    let bearer = format!("Bearer {token}");
    let principal = || state.resolve_principal(Some(&bearer), None, None, "/api/v1/auth/me");
    let caller = principal().unwrap();
    assert_eq!(
        caller.is_platform_superadmin(),
        initial == TenantRole::Superadmin
    );
    let (ticket, _) = state.ws_tickets.issue(caller).unwrap();
    state
        .identity
        .assign_membership("default", &admin.id, reduced)
        .unwrap();
    assert!(principal().is_none());
    assert!(matches!(
        state.resolve_ws_principal(None, None, None, Some(&ticket), "/ws"),
        crate::WsAuthOutcome::InvalidTicket
    ));
}

#[test]
fn scoped_api_keys_must_stay_within_the_current_membership() {
    let (state, _) = make_api_state("cloud", true);
    let (user, _) = state
        .identity
        .create_user(
            "owner@example.test",
            "Owner",
            &uuid::Uuid::new_v4().to_string(),
            "default",
            TenantRole::Owner,
        )
        .unwrap();
    let key = |role| {
        state
            .identity
            .mint_tenant_api_key("default", &user.id, "test", role)
            .unwrap()
            .1
            .plaintext_once
    };
    let read = key(TenantRole::Viewer);
    let write = key(TenantRole::Member);
    let resolve = |key: &str| state.resolve_principal(None, None, Some(key), "/api/v1/auth/me");
    let (ticket, _) = state.ws_tickets.issue(resolve(&write).unwrap()).unwrap();
    state
        .identity
        .assign_membership("default", &user.id, TenantRole::Viewer)
        .unwrap();
    assert_eq!(resolve(&read).unwrap().role, "viewer");
    assert!(resolve(&write).is_none());
    assert!(matches!(
        state.resolve_ws_principal(None, None, None, Some(&ticket), "/ws"),
        crate::WsAuthOutcome::InvalidTicket
    ));
}

#[test]
fn tickets_keep_desktop_ipc_permissions() {
    let (state, _) = make_api_state("desktop", false);
    let expected = agistack_runtime::PrincipalContext::local_desktop();
    let (ticket, _) = state.ws_tickets.issue(expected.clone()).unwrap();
    let crate::WsAuthOutcome::Authenticated(caller) =
        state.resolve_ws_principal(None, None, None, Some(&ticket), "/ws")
    else {
        panic!("Desktop IPC ticket refused");
    };
    assert_eq!(caller.permissions, expected.permissions);
}
