//! Synthetic unit regression tests for P1 independent acceptance P3 findings:
//! 1. Unified API key expiry/active/status projection matching active key counts (no secrets).
//! 2. Explicit `GovernanceError::NotFound` on missing tenant/user/provider boundaries.

use agistack_admin_contracts::{
    AdminApiKeyDto, AdminApiKeyStatus, ClusterIsolationMode, ExternalProviderKind, PlatformRoleDto,
    SandboxAttributionStatus,
};
use serde_json::json;

use crate::{
    default_capabilities_for_kind, default_limitations_note, now_ms, ExternalResourceStore,
    GovernanceError, InMemoryExternalResourceStore, InMemoryPlatformAuthStore, PlatformAuthStore,
    RecordWebhookInput, UpsertProviderInput, UpsertSandboxInstanceInput,
};

fn seed_key(
    id: &str,
    tenant_id: &str,
    user_id: &str,
    created_at_ms: i64,
    expires_at_ms: Option<i64>,
    revoked_at_ms: Option<i64>,
) -> AdminApiKeyDto {
    // Deliberately seed stale `active: true, status: Active` to prove `list_api_keys`
    // and `build_tenant_dto` derive status dynamically from timestamps on read.
    AdminApiKeyDto {
        id: id.into(),
        tenant_id: tenant_id.into(),
        user_id: user_id.into(),
        name: id.into(),
        key_prefix: "agk_test".into(),
        role: "member".into(),
        token_kind: "api_key".into(),
        device_id: None,
        created_at_ms,
        last_used_at_ms: None,
        expires_at_ms,
        revoked_at_ms,
        active: true,
        status: AdminApiKeyStatus::Active,
    }
}

#[tokio::test]
async fn in_memory_api_key_list_expiry_matches_tenant_active_count_without_secrets() {
    let auth = InMemoryPlatformAuthStore::new();
    auth.create_tenant("tenant-alpha", "Alpha", "standard")
        .await
        .unwrap();
    let user = auth
        .create_user(
            "owner@alpha.test",
            "Owner",
            "StrongPass123!",
            "tenant-alpha",
            "owner",
        )
        .await
        .unwrap();

    let now = now_ms();
    auth.seed_api_key(seed_key(
        "k-never",
        "tenant-alpha",
        &user.id,
        now - 500,
        None,
        None,
    ));
    auth.seed_api_key(seed_key(
        "k-future",
        "tenant-alpha",
        &user.id,
        now - 400,
        Some(now + 600_000),
        None,
    ));
    auth.seed_api_key(seed_key(
        "k-expired",
        "tenant-alpha",
        &user.id,
        now - 300,
        Some(now - 60_000),
        None,
    ));
    auth.seed_api_key(seed_key(
        "k-revoked",
        "tenant-alpha",
        &user.id,
        now - 200,
        None,
        Some(now - 10_000),
    ));
    auth.seed_api_key(seed_key(
        "k-revoked-expired",
        "tenant-alpha",
        &user.id,
        now - 100,
        Some(now - 60_000),
        Some(now - 5_000),
    ));

    let keys = auth.list_api_keys("tenant-alpha").await.unwrap();
    assert_eq!(keys.len(), 5);
    // Ordered by created_at_ms DESC matching PostgreSQL.
    assert_eq!(keys[0].id, "k-revoked-expired");
    assert_eq!(keys[4].id, "k-never");

    let by_id = |id: &str| keys.iter().find(|k| k.id == id).unwrap().clone();
    assert_eq!(by_id("k-never").status, AdminApiKeyStatus::Active);
    assert!(by_id("k-never").active);
    assert_eq!(by_id("k-never").expires_at_ms, None);

    assert_eq!(by_id("k-future").status, AdminApiKeyStatus::Active);
    assert!(by_id("k-future").active);
    assert!(by_id("k-future").expires_at_ms.is_some());

    assert_eq!(by_id("k-expired").status, AdminApiKeyStatus::Expired);
    assert!(!by_id("k-expired").active);

    assert_eq!(by_id("k-revoked").status, AdminApiKeyStatus::Revoked);
    assert!(!by_id("k-revoked").active);

    assert_eq!(
        by_id("k-revoked-expired").status,
        AdminApiKeyStatus::Revoked
    );
    assert!(!by_id("k-revoked-expired").active);

    let active_in_list = keys.iter().filter(|k| k.active).count() as u64;
    assert_eq!(active_in_list, 2);

    let tenant = auth.get_tenant("tenant-alpha").await.unwrap().unwrap();
    assert_eq!(tenant.active_api_key_count, active_in_list);

    // Ensure serialized JSON exposes no secret material.
    let serialized = serde_json::to_string(&keys).unwrap();
    assert!(!serialized.contains("key_hash"));

    // Revoking an active key flips status to Revoked and decrements active count to 1.
    assert!(auth
        .revoke_api_key("tenant-alpha", "k-never")
        .await
        .unwrap());
    let after = auth.list_api_keys("tenant-alpha").await.unwrap();
    assert_eq!(
        after.iter().find(|k| k.id == "k-never").unwrap().status,
        AdminApiKeyStatus::Revoked
    );
    assert_eq!(
        auth.get_tenant("tenant-alpha")
            .await
            .unwrap()
            .unwrap()
            .active_api_key_count,
        1
    );
}

#[tokio::test]
async fn in_memory_missing_entity_boundaries_return_not_found() {
    let auth = InMemoryPlatformAuthStore::new();
    auth.create_tenant("tenant-alpha", "Alpha", "standard")
        .await
        .unwrap();
    let user = auth
        .create_user(
            "u@alpha.test",
            "User",
            "StrongPass123!",
            "tenant-alpha",
            "member",
        )
        .await
        .unwrap();

    assert!(matches!(
        auth.create_user(
            "x@missing.test",
            "X",
            "StrongPass123!",
            "missing-tenant",
            "member"
        )
        .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.create_session(&user.id, "missing-tenant", "hash-1", now_ms() + 60_000)
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.create_session("missing-user", "tenant-alpha", "hash-2", now_ms() + 60_000)
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.assign_membership("missing-tenant", &user.id, "member")
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.assign_membership("tenant-alpha", "missing-user", "member")
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.upsert_cluster_binding(
            "missing-tenant",
            "agistack-shared",
            "shared",
            ClusterIsolationMode::Shared
        )
        .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.set_platform_role(
            "missing-user",
            PlatformRoleDto::PlatformAuditor,
            vec![],
            "root"
        )
        .await,
        Err(GovernanceError::NotFound(_))
    ));

    let ext = InMemoryExternalResourceStore::new();
    ext.upsert_provider(UpsertProviderInput {
        provider_id: "cube-1".into(),
        kind: ExternalProviderKind::CubeSandbox,
        display_name: "Cube".into(),
        endpoint_url: "https://cube.internal:3000".into(),
        domain: None,
        secret_record_key: None,
        operator_cr_ref: None,
        enabled: true,
        capabilities: default_capabilities_for_kind(ExternalProviderKind::CubeSandbox),
        limitations_note: default_limitations_note(ExternalProviderKind::CubeSandbox).into(),
    })
    .await
    .unwrap();

    assert!(matches!(
        ext.upsert_instance(UpsertSandboxInstanceInput {
            provider_id: "missing-provider".into(),
            external_sandbox_id: "sbx-1".into(),
            tenant_id: Some("tenant-alpha".into()),
            user_id: None,
            session_id: None,
            template_id: "base".into(),
            state: "running".into(),
            attribution: SandboxAttributionStatus::Attributed,
            vcpu_millis: None,
            memory_mb: None,
            encrypted_envd_token: None,
            expires_at_ms: None,
        })
        .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        ext.record_webhook_receipt(RecordWebhookInput {
            provider_id: "missing-provider".into(),
            delivery_id: "d-1".into(),
            event_type: "sandbox.killed".into(),
            external_resource_id: "sbx-1".into(),
            tenant_id: None,
            payload: json!({}),
            processed_status: "processed".into(),
        })
        .await,
        Err(GovernanceError::NotFound(_))
    ));
}
