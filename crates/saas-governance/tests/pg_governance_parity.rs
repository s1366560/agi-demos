//! Disposable PostgreSQL parity tests for PR #267 review findings:
//! 1. Explicit `platform_role_bindings` revocation overrides legacy `memberships.role = 'superadmin'`.
//! 2. Historical migration `0014` backfill AND post-0014 attachment uploads accurately attribute
//!    storage quota per tenant without misattributing ambiguous `(project_id, session_id)` rows.
//! 3. Transactional `record_usage` and `reserve` replay validation rejects cross-tenant or
//!    mismatched-parameter idempotency reuse without committing or leaking another tenant's data.

use agistack_admin_contracts::{PlatformRoleDto, QuotaDimension, TenantQuotaLimitsDto};
use agistack_saas_governance::{
    now_ms, GovernanceError, PgPlatformAuthStore, PgQuotaLedger, PlatformAuthStore, QuotaLedger,
    RecordUsageInput, ReserveOutcome, ReserveQuotaInput,
};
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};

const PRE_0014_MIGRATIONS: &[&str] = &[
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
];

const MIGRATION_0014: &str =
    include_str!("../../storage-pg/migrations/0014_saas_admin_governance.sql");
const MIGRATION_0015: &str =
    include_str!("../../storage-pg/migrations/0015_external_resources.sql");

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

async fn run_sql_batch(pool: &PgPool, sql: &str) {
    sqlx::raw_sql(sql)
        .execute(pool)
        .await
        .expect("execute migration sql");
}

#[tokio::test]
#[ignore = "requires TEST_DATABASE_URL"]
async fn pg_role_revocation_attachment_metering_and_replay_consistency() {
    let base_url = std::env::var("TEST_DATABASE_URL").expect("TEST_DATABASE_URL");
    let schema = format!(
        "gov_parity_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..10]
    );
    let pool = isolated_pool(&base_url, &schema).await;

    // 1. Run historical migrations 0001..0013 first.
    for sql in PRE_0014_MIGRATIONS {
        run_sql_batch(&pool, sql).await;
    }

    let now = now_ms();
    // Seed pre-0014 tenants, sessions (including an ambiguous shared session_id), and historical attachments.
    for (tid, name) in [("tenant-alpha", "Alpha"), ("tenant-beta", "Beta")] {
        sqlx::query(
            "INSERT INTO tenants (id, name, slug, plan, created_at_ms, updated_at_ms) \
             VALUES ($1, $2, $1, 'standard', $3, $3)",
        )
        .bind(tid)
        .bind(name)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (tid, sid) in [
        ("tenant-alpha", "sess-alpha-only"),
        ("tenant-beta", "sess-beta-only"),
        ("tenant-alpha", "sess-shared-ambig"),
        ("tenant-beta", "sess-shared-ambig"),
    ] {
        sqlx::query(
            "INSERT INTO session_headers (tenant_id, project_id, session_id, created_at_ms, updated_at_ms) \
             VALUES ($1, 'proj-1', $2, $3, $3)",
        )
        .bind(tid)
        .bind(sid)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
    }
    for (att_id, sid, size) in [
        ("att-pre-alpha", "sess-alpha-only", 1_000_i64),
        ("att-pre-beta", "sess-beta-only", 2_500_i64),
        ("att-pre-ambig", "sess-shared-ambig", 9_999_i64),
    ] {
        sqlx::query(
            "INSERT INTO attachments (id, project_id, session_id, filename, mime_type, byte_size, sha256, object_key, created_at_ms) \
             VALUES ($1, 'proj-1', $2, 'file.bin', 'application/octet-stream', $3, 'abc', 'obj', $4)",
        )
        .bind(att_id)
        .bind(sid)
        .bind(size)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
    }

    // 2. Apply migrations 0014 & 0015 and verify unambiguous historical backfill.
    run_sql_batch(&pool, MIGRATION_0014).await;
    run_sql_batch(&pool, MIGRATION_0015).await;

    let pre_alpha_tid: Option<String> =
        sqlx::query_scalar("SELECT tenant_id FROM attachments WHERE id = 'att-pre-alpha'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let pre_beta_tid: Option<String> =
        sqlx::query_scalar("SELECT tenant_id FROM attachments WHERE id = 'att-pre-beta'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let pre_ambig_tid: Option<String> =
        sqlx::query_scalar("SELECT tenant_id FROM attachments WHERE id = 'att-pre-ambig'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(pre_alpha_tid.as_deref(), Some("tenant-alpha"));
    assert_eq!(pre_beta_tid.as_deref(), Some("tenant-beta"));
    assert_eq!(
        pre_ambig_tid, None,
        "ambiguous historical attachment must remain NULL instead of misattributing"
    );

    // 3. Insert post-0014 attachments:
    //    (a) legacy NULL tenant_id row (e.g. older replica) belonging unambiguously to tenant-alpha (500 B)
    //    (b) explicitly attributed row belonging to tenant-alpha even on shared session_id (700 B)
    sqlx::query(
        "INSERT INTO attachments (id, project_id, session_id, filename, mime_type, byte_size, sha256, object_key, created_at_ms, tenant_id) \
         VALUES ('att-post-null-alpha', 'proj-1', 'sess-alpha-only', 'new.bin', 'application/octet-stream', 500, 'd1', 'k1', $1, NULL)",
    )
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO attachments (id, project_id, session_id, filename, mime_type, byte_size, sha256, object_key, created_at_ms, tenant_id) \
         VALUES ('att-post-explicit-alpha', 'proj-1', 'sess-shared-ambig', 'new2.bin', 'application/octet-stream', 700, 'd2', 'k2', $1, 'tenant-alpha')",
    )
    .bind(now)
    .execute(&pool)
    .await
    .unwrap();

    let ledger = PgQuotaLedger::new(pool.clone());
    // Set storage quota on tenant-alpha to 2,500 B; currently used = 1,000 + 500 + 700 = 2,200 B.
    ledger
        .upsert_policy(
            "tenant-alpha",
            0,
            "enforce",
            TenantQuotaLimitsDto {
                max_storage_bytes: Some(2_500),
                ..Default::default()
            },
            "test-super",
        )
        .await
        .unwrap();

    let alpha_usage = ledger.summarize_usage("tenant-alpha").await.unwrap();
    let alpha_storage = alpha_usage
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::StorageBytes)
        .unwrap();
    assert_eq!(alpha_storage.used, Some(2_200));

    let beta_usage = ledger.summarize_usage("tenant-beta").await.unwrap();
    let beta_storage = beta_usage
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::StorageBytes)
        .unwrap();
    assert_eq!(beta_storage.used, Some(2_500));

    // Reserving 400 B on tenant-alpha (2200 + 400 > 2500) must fail with QuotaExceeded.
    let over = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::StorageBytes,
            amount: 400,
            resource_ref: "upload-over".into(),
            idempotency_key: "stor-over-1".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(matches!(
        over,
        Err(GovernanceError::QuotaExceeded {
            current: 2_200,
            limit: 2_500,
            ..
        })
    ));

    // Reserving 300 B fits (2200 + 300 == 2500); exact replay succeeds; cross-tenant replay fails with Conflict.
    let ok_res = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::StorageBytes,
            amount: 300,
            resource_ref: "upload-fit".into(),
            idempotency_key: "stor-fit-1".into(),
            ttl_ms: 60_000,
        })
        .await
        .unwrap();
    assert!(matches!(ok_res, ReserveOutcome::Reserved(_)));

    let conflict_res = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-beta".into(),
            dimension: QuotaDimension::StorageBytes,
            amount: 300,
            resource_ref: "upload-fit".into(),
            idempotency_key: "stor-fit-1".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(matches!(conflict_res, Err(GovernanceError::Conflict(_))));

    // 4. Verify PgQuotaLedger::record_usage transactional replay consistency.
    let usage_in = RecordUsageInput {
        tenant_id: "tenant-alpha".into(),
        user_id: Some("u1".into()),
        session_id: Some("sess-alpha-only".into()),
        dimension: QuotaDimension::MonthlyModelTokens,
        delta: 3_000,
        unit: "tokens".into(),
        provider_id: Some("openai".into()),
        model_id: Some("gpt-5".into()),
        resource_ref: "turn-pg-1".into(),
        idempotency_key: "pg-usage-idem-1".into(),
    };
    let ev1 = ledger.record_usage(usage_in.clone()).await.unwrap();
    let ev_replay = ledger.record_usage(usage_in.clone()).await.unwrap();
    assert_eq!(ev1.event_id, ev_replay.event_id);

    let mut wrong_tenant_usage = usage_in.clone();
    wrong_tenant_usage.tenant_id = "tenant-beta".into();
    assert!(matches!(
        ledger.record_usage(wrong_tenant_usage).await,
        Err(GovernanceError::Conflict(_))
    ));

    let mut wrong_delta_usage = usage_in.clone();
    wrong_delta_usage.delta = 9_999;
    assert!(matches!(
        ledger.record_usage(wrong_delta_usage).await,
        Err(GovernanceError::Conflict(_))
    ));

    let alpha_rollup: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(total_delta), 0)::BIGINT FROM usage_rollups_hourly \
         WHERE tenant_id = 'tenant-alpha' AND dimension = 'monthly_model_tokens'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let beta_rollup: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(total_delta), 0)::BIGINT FROM usage_rollups_hourly \
         WHERE tenant_id = 'tenant-beta' AND dimension = 'monthly_model_tokens'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(alpha_rollup, 3_000);
    assert_eq!(beta_rollup, 0);

    // 5. Verify PgPlatformAuthStore explicit platform-role revocation priority over legacy superadmin.
    let auth = PgPlatformAuthStore::new(pool.clone());
    let u = auth
        .create_user(
            "pg-super@alpha.test",
            "PG Super",
            "StrongPass123!",
            "tenant-alpha",
            "superadmin",
        )
        .await
        .unwrap();
    auth.set_platform_role(
        &u.id,
        PlatformRoleDto::PlatformOperator,
        vec![],
        "bootstrap",
    )
    .await
    .unwrap();
    let sess = auth
        .create_session(&u.id, "tenant-alpha", "pg-tok-hash", now + 60_000)
        .await
        .unwrap();
    assert!(auth.revoke_platform_role(&u.id).await.unwrap());
    assert!(!auth.revoke_platform_role(&u.id).await.unwrap());

    let auth_after = auth
        .authenticate(
            "pg-super@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(auth_after.platform_role, None);
    let active_after = auth
        .resolve_active_identity(&u.id, "tenant-alpha", &sess.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(active_after.platform_role, None);
    let listed = auth.list_users(Some("tenant-alpha")).await.unwrap();
    assert_eq!(
        listed.iter().find(|x| x.id == u.id).unwrap().platform_role,
        None
    );

    // Legacy superadmin without prior binding row can also be revoked directly.
    let legacy = auth
        .create_user(
            "pg-legacy@alpha.test",
            "PG Legacy",
            "StrongPass123!",
            "tenant-alpha",
            "superadmin",
        )
        .await
        .unwrap();
    assert!(auth.revoke_platform_role(&legacy.id).await.unwrap());
    let legacy_row =
        sqlx::query("SELECT revoked_at_ms FROM platform_role_bindings WHERE user_id = $1")
            .bind(&legacy.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(legacy_row.get::<Option<i64>, _>("revoked_at_ms").is_some());
    let legacy_auth = auth
        .authenticate(
            "pg-legacy@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(legacy_auth.platform_role, None);

    // Re-granting restores the new explicit role.
    auth.set_platform_role(&u.id, PlatformRoleDto::PlatformAuditor, vec![], "bootstrap")
        .await
        .unwrap();
    let regranted = auth
        .authenticate(
            "pg-super@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(
        regranted.platform_role,
        Some(PlatformRoleDto::PlatformAuditor)
    );

    // Clean up temporary schema.
    sqlx::query(&format!("DROP SCHEMA IF EXISTS {schema} CASCADE"))
        .execute(&pool)
        .await
        .unwrap();
}
