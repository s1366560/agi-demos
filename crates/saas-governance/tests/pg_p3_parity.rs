//! Disposable PostgreSQL 16 parity tests for P1 independent acceptance P3 findings:
//! 1. `AdminApiKeyDto` exposes `expires_at_ms`, `active`, and derived `status` matching
//!    `active_api_key_count` and quota active key counts across PG and InMemory (zero secrets).
//! 2. PostgreSQL FK violations (`23503`) for missing tenant/user/provider map to business
//!    `GovernanceError::NotFound` matching InMemory (never returning `Storage` / HTTP 500).

use agistack_admin_contracts::{
    AdminApiKeyStatus, ClusterIsolationMode, ExternalProviderKind, ExternalTemplateDto,
    PlatformRoleDto, QuotaDimension, QuotaReservationState, SandboxAttributionStatus,
    TenantQuotaLimitsDto,
};
use agistack_saas_governance::{
    default_capabilities_for_kind, default_limitations_note, now_ms, ExternalResourceStore,
    GovernanceError, PgExternalResourceStore, PgPlatformAuthStore, PgQuotaLedger,
    PlatformAuthStore, QuotaLedger, RecordUsageInput, RecordWebhookInput, ReserveOutcome,
    ReserveQuotaInput, UpsertProviderInput, UpsertSandboxInstanceInput,
};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use sqlx::PgPool;

const MIGRATIONS: &[&str] = &[
    include_str!("../../storage-pg/migrations/0001_initial_schema.sql"),
    include_str!("../../storage-pg/migrations/0002_tenant_isolation_and_checkpoints.sql"),
    include_str!("../../storage-pg/migrations/0003_scoped_journal.sql"),
    include_str!("../../storage-pg/migrations/0004_session_visibility.sql"),
    include_str!("../../storage-pg/migrations/0005_peer_approval_due.sql"),
    include_str!("../../storage-pg/migrations/0006_session_workspace_binding.sql"),
    include_str!("../../storage-pg/migrations/0007_session_documents.sql"),
    include_str!("../../storage-pg/migrations/0008_session_document_bindings.sql"),
    include_str!("../../storage-pg/migrations/0009_workflow_policy_admission.sql"),
    include_str!("../../storage-pg/migrations/0010_policy_publication.sql"),
    include_str!("../../storage-pg/migrations/0011_durable_inbox.sql"),
    include_str!("../../storage-pg/migrations/0012_cloud_shared_state.sql"),
    include_str!("../../storage-pg/migrations/0013_cloud_multi_replica_state.sql"),
    include_str!("../../storage-pg/migrations/0014_saas_admin_governance.sql"),
    include_str!("../../storage-pg/migrations/0015_external_resources.sql"),
];

async fn isolated_pool(base_url: &str, schema: &str) -> PgPool {
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(base_url)
        .await
        .expect("connect base TEST_DATABASE_URL");
    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&admin)
        .await
        .expect("drop schema");
    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&admin)
        .await
        .expect("create schema");
    admin.close().await;

    let schema_owned = schema.to_string();
    PgPoolOptions::new()
        .max_connections(4)
        .after_connect(move |conn, _meta| {
            let s = schema_owned.clone();
            Box::pin(async move {
                sqlx::query(&format!("SET search_path TO {s}, public"))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(base_url)
        .await
        .expect("connect schema pool")
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_p3_api_key_expiry_status_and_fk_not_found_parity() {
    let base_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let schema = format!(
        "p3_parity_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    );
    let pool = isolated_pool(&base_url, &schema).await;

    for sql in MIGRATIONS {
        sqlx::raw_sql(sql)
            .execute(&pool)
            .await
            .expect("apply migration");
    }

    let auth = PgPlatformAuthStore::new(pool.clone());
    let quota = PgQuotaLedger::new(pool.clone());
    let ext = PgExternalResourceStore::new(pool.clone());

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

    // --- P3 #1: API key expiry & status projection matches active key counts ---
    let now = now_ms();
    for (kid, created, exp, rev) in [
        ("k-never", now - 500, None, None),
        ("k-future", now - 400, Some(now + 600_000), None),
        ("k-expired", now - 300, Some(now - 60_000), None),
        ("k-revoked", now - 200, None, Some(now - 10_000)),
        (
            "k-revoked-expired",
            now - 100,
            Some(now - 60_000),
            Some(now - 5_000),
        ),
    ] {
        sqlx::query(
            "INSERT INTO api_keys \
             (id, tenant_id, user_id, name, key_prefix, key_hash, expires_at_ms, revoked_at_ms, created_at_ms) \
             VALUES ($1, 'tenant-alpha', $2, $1, 'agk_pg', $3, $4, $5, $6)",
        )
        .bind(kid)
        .bind(&user.id)
        .bind(format!("secret-hash-{kid}"))
        .bind(exp)
        .bind(rev)
        .bind(created)
        .execute(&pool)
        .await
        .unwrap();
    }

    let keys = auth.list_api_keys("tenant-alpha").await.unwrap();
    assert_eq!(keys.len(), 5);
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
    assert!(by_id("k-expired").revoked_at_ms.is_none());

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
    let quota_sum = quota.summarize_usage("tenant-alpha").await.unwrap();
    let quota_keys = quota_sum
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::ApiKeys)
        .unwrap()
        .used;
    assert_eq!(quota_keys, Some(active_in_list));

    // Secret hash must never leak into DTO JSON.
    let encoded = serde_json::to_string(&keys).unwrap();
    assert!(!encoded.contains("secret-hash"));
    assert!(!encoded.contains("key_hash"));

    // --- P3 #2: PostgreSQL FK violations (23503) map cleanly to GovernanceError::NotFound ---
    assert!(matches!(
        auth.create_user(
            "ghost@missing.test",
            "Ghost",
            "StrongPass123!",
            "missing-tenant",
            "member"
        )
        .await,
        Err(GovernanceError::NotFound(_))
    ));
    // Transaction rolled back cleanly: no orphan user row left behind.
    let ghost_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE email = 'ghost@missing.test'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(ghost_count, 0);

    assert!(matches!(
        auth.create_session(&user.id, "missing-tenant", "tok-miss-t", now + 60_000)
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        auth.create_session("missing-user", "tenant-alpha", "tok-miss-u", now + 60_000)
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

    // Quota writes on non-existent tenant -> NotFound (never Storage / HTTP 500).
    assert!(matches!(
        quota
            .upsert_policy(
                "missing-tenant",
                0,
                "enforce",
                TenantQuotaLimitsDto::default(),
                "root"
            )
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        quota
            .reserve(ReserveQuotaInput {
                tenant_id: "missing-tenant".into(),
                dimension: QuotaDimension::ConcurrentTurns,
                amount: 1,
                resource_ref: "turn-missing".into(),
                idempotency_key: "res-missing-t".into(),
                ttl_ms: 60_000,
            })
            .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        quota
            .record_usage(RecordUsageInput {
                tenant_id: "missing-tenant".into(),
                user_id: None,
                session_id: None,
                dimension: QuotaDimension::MonthlyModelTokens,
                delta: 100,
                unit: "tokens".into(),
                provider_id: None,
                model_id: None,
                resource_ref: "turn-missing".into(),
                idempotency_key: "use-missing-t".into(),
            })
            .await,
        Err(GovernanceError::NotFound(_))
    ));

    // External resource writes on non-existent provider or tenant -> NotFound.
    ext.upsert_provider(UpsertProviderInput {
        provider_id: "cube-p3".into(),
        kind: ExternalProviderKind::CubeSandbox,
        display_name: "Cube P3".into(),
        endpoint_url: "https://cube-p3.internal:3000".into(),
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
        ext.upsert_templates(
            "missing-provider",
            vec![ExternalTemplateDto {
                provider_id: "missing-provider".into(),
                template_id: "tmpl-1".into(),
                alias: None,
                status: "ready".into(),
                vcpu_millis: Some(1000),
                memory_mb: Some(1024),
                disk_mb: Some(4096),
                allowed_tenants: vec![],
                synced_at_ms: now,
            }]
        )
        .await,
        Err(GovernanceError::NotFound(_))
    ));
    assert!(matches!(
        ext.upsert_templates("missing-provider", vec![]).await,
        Err(GovernanceError::NotFound(_))
    ));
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
        ext.upsert_instance(UpsertSandboxInstanceInput {
            provider_id: "cube-p3".into(),
            external_sandbox_id: "sbx-missing-tenant".into(),
            tenant_id: Some("missing-tenant".into()),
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

    // Renewable quota reservation parity on PG16 (active extend, released conflict, expired conflict, NotFound).
    quota
        .upsert_policy(
            "tenant-alpha",
            0,
            "enforce",
            TenantQuotaLimitsDto {
                max_concurrent_turns: Some(1),
                ..Default::default()
            },
            "platform-admin",
        )
        .await
        .unwrap();
    let ReserveOutcome::Reserved(r1) = quota
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::ConcurrentTurns,
            amount: 1,
            resource_ref: "session/pg-renew-1".into(),
            idempotency_key: "pg-renew-1".into(),
            ttl_ms: 2_000,
        })
        .await
        .unwrap()
    else {
        panic!("expected Reserved");
    };
    let renewed = quota
        .renew_reservation(&r1.reservation_id, 60_000)
        .await
        .unwrap();
    assert_eq!(renewed.state, QuotaReservationState::Active);
    assert!(renewed.lease_expires_at_ms > r1.lease_expires_at_ms);

    // Released reservation rejects renewal and replays as Released (caller must not accept as live).
    quota.release_reservation(&r1.reservation_id).await.unwrap();
    assert!(matches!(
        quota.renew_reservation(&r1.reservation_id, 60_000).await,
        Err(GovernanceError::Conflict(_))
    ));
    let replay = quota
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::ConcurrentTurns,
            amount: 1,
            resource_ref: "session/pg-renew-1".into(),
            idempotency_key: "pg-renew-1".into(),
            ttl_ms: 2_000,
        })
        .await
        .unwrap();
    match replay {
        ReserveOutcome::IdempotentReplay(prev) => {
            assert_eq!(prev.state, QuotaReservationState::Released);
        }
        other => panic!("expected IdempotentReplay of released row, got {other:?}"),
    }

    // Expired active reservation fails renewal and transitions to expired so a fresh turn succeeds.
    let ReserveOutcome::Reserved(r2) = quota
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::ConcurrentTurns,
            amount: 1,
            resource_ref: "session/pg-renew-2".into(),
            idempotency_key: "pg-renew-2".into(),
            ttl_ms: 5_000,
        })
        .await
        .unwrap()
    else {
        panic!("expected Reserved");
    };
    sqlx::query("UPDATE quota_reservations SET lease_expires_at_ms = $2 WHERE reservation_id = $1")
        .bind(&r2.reservation_id)
        .bind(now - 5_000)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        quota.renew_reservation(&r2.reservation_id, 60_000).await,
        Err(GovernanceError::Conflict(_))
    ));
    assert!(matches!(
        quota.renew_reservation("qres_missing_pg", 60_000).await,
        Err(GovernanceError::NotFound(_))
    ));

    // Fresh reservation succeeds cleanly once stale lease expired.
    let ReserveOutcome::Reserved(r3) = quota
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::ConcurrentTurns,
            amount: 1,
            resource_ref: "session/pg-renew-3".into(),
            idempotency_key: "pg-renew-3".into(),
            ttl_ms: 5_000,
        })
        .await
        .unwrap()
    else {
        panic!("expected Reserved after expired lease reclaimed");
    };
    quota.release_reservation(&r3.reservation_id).await.unwrap();
    assert_eq!(
        quota
            .list_reservations("tenant-alpha", true)
            .await
            .unwrap()
            .len(),
        0
    );

    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
}
