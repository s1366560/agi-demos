use std::sync::Arc;

use agistack_admin_contracts::{
    AdminTenantStatus, ClusterIsolationMode, ConfirmSubmissionDto, ExternalProviderKind,
    PlatformAuditAccessKind, PlatformAuditOutcome, PlatformRoleDto, QuotaDimension,
    QuotaMeteringSupport, SandboxAttributionStatus, TenantQuotaLimitsDto,
};
use serde_json::json;

use crate::{
    default_capabilities_for_kind, default_limitations_note, AuditQueryFilter,
    DoubleConfirmService, ExternalResourceStore, GovernanceError, InMemoryExternalResourceStore,
    InMemoryPlatformAuditStore, InMemoryPlatformAuthStore, InMemoryQuotaLedger, NewAuditEvent,
    PlatformAuditStore, PlatformAuthStore, QuotaLedger, RecordUsageInput, RecordWebhookInput,
    ReserveOutcome, ReserveQuotaInput, UpsertProviderInput, UpsertSandboxInstanceInput,
    WebhookRecordOutcome,
};

#[tokio::test]
async fn concurrent_quota_race_admits_strictly_within_limit_and_replays_idempotently() {
    let ledger = Arc::new(InMemoryQuotaLedger::new());
    let policy = ledger
        .upsert_policy(
            "tenant-alpha",
            0,
            "enforce",
            TenantQuotaLimitsDto {
                max_concurrent_turns: Some(2),
                ..Default::default()
            },
            "superadmin",
        )
        .await
        .expect("create policy");
    assert_eq!(policy.revision, 1);

    // Optimistic concurrency rejects stale revision.
    let stale = ledger
        .upsert_policy(
            "tenant-alpha",
            0,
            "enforce",
            TenantQuotaLimitsDto::default(),
            "superadmin",
        )
        .await;
    assert!(matches!(stale, Err(GovernanceError::Conflict(_))));

    // Launch 8 concurrent reservations for 2 available turn slots.
    let mut handles = Vec::new();
    for i in 0..8 {
        let l = ledger.clone();
        handles.push(tokio::spawn(async move {
            l.reserve(ReserveQuotaInput {
                tenant_id: "tenant-alpha".into(),
                dimension: QuotaDimension::ConcurrentTurns,
                amount: 1,
                resource_ref: format!("turn-{i}"),
                idempotency_key: format!("idem-turn-{i}"),
                ttl_ms: 60_000,
            })
            .await
        }));
    }
    let mut admitted = Vec::new();
    let mut exceeded = 0usize;
    for h in handles {
        match h.await.unwrap() {
            Ok(ReserveOutcome::Reserved(r)) => admitted.push(r),
            Err(GovernanceError::QuotaExceeded { limit: 2, .. }) => exceeded += 1,
            other => panic!("unexpected result: {other:?}"),
        }
    }
    assert_eq!(admitted.len(), 2);
    assert_eq!(exceeded, 6);

    // Idempotent replay returns exact same reservation without double-charging.
    let replay = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::ConcurrentTurns,
            amount: 1,
            resource_ref: admitted[0].resource_ref.clone(),
            idempotency_key: admitted[0].idempotency_key.clone(),
            ttl_ms: 60_000,
        })
        .await
        .expect("idempotent replay");
    assert_eq!(
        replay,
        ReserveOutcome::IdempotentReplay(admitted[0].clone())
    );

    // Releasing one slot allows a fresh reservation.
    ledger
        .release_reservation(&admitted[0].reservation_id)
        .await
        .expect("release");
    let next = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "tenant-alpha".into(),
            dimension: QuotaDimension::ConcurrentTurns,
            amount: 1,
            resource_ref: "turn-after-release".into(),
            idempotency_key: "idem-after-release".into(),
            ttl_ms: 100,
        })
        .await
        .expect("reserve after release");
    assert!(matches!(next, ReserveOutcome::Reserved(_)));

    // Reaping expired leases frees leaked capacity.
    let reaped = ledger
        .reap_expired_reservations(crate::now_ms() + 120_000)
        .await
        .expect("reap");
    assert_eq!(reaped, 2);
}

#[tokio::test]
async fn usage_summary_explicitly_marks_unsupported_dimensions() {
    let ledger = InMemoryQuotaLedger::new();
    ledger
        .record_usage(RecordUsageInput {
            tenant_id: "tenant-alpha".into(),
            user_id: Some("u1".into()),
            session_id: Some("s1".into()),
            dimension: QuotaDimension::MonthlyModelTokens,
            delta: 4200,
            unit: "tokens".into(),
            provider_id: Some("openai".into()),
            model_id: Some("gpt-5".into()),
            resource_ref: "turn-1".into(),
            idempotency_key: "tok-1".into(),
        })
        .await
        .expect("record usage");
    // Duplicate idempotency key does not double count.
    ledger
        .record_usage(RecordUsageInput {
            tenant_id: "tenant-alpha".into(),
            user_id: Some("u1".into()),
            session_id: Some("s1".into()),
            dimension: QuotaDimension::MonthlyModelTokens,
            delta: 4200,
            unit: "tokens".into(),
            provider_id: Some("openai".into()),
            model_id: Some("gpt-5".into()),
            resource_ref: "turn-1".into(),
            idempotency_key: "tok-1".into(),
        })
        .await
        .expect("duplicate usage");

    let summary = ledger.summarize_usage("tenant-alpha").await.unwrap();
    let tokens = summary
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::MonthlyModelTokens)
        .unwrap();
    assert_eq!(tokens.support, QuotaMeteringSupport::Authoritative);
    assert_eq!(tokens.used, Some(4200));

    let usd = summary
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::ModelCostUsd)
        .unwrap();
    assert_eq!(usd.support, QuotaMeteringSupport::Unsupported);
    assert_eq!(usd.used, None);
}

#[test]
fn double_confirm_rejects_tamper_wrong_actor_wrong_phrase_and_expiry() {
    let svc =
        DoubleConfirmService::new(b"test-admin-secret-at-least-32-bytes-long!").with_ttl_ms(60_000);
    let payload = json!({ "backup_ref": "bk-01", "suspend": true });
    let challenge = svc
        .issue_challenge_at(
            crate::ConfirmChallengeInput {
                actor_user_id: "usr_super",
                action: "cluster_restore",
                target_ref: "agistack/prod-shared",
                payload: &payload,
                impact_summary: "Restoring shared cluster affects 2 tenants".into(),
                affected_tenants: vec!["tenant-alpha".into(), "tenant-beta".into()],
                rollback_guidance: "Set spec.maintenance.forceResumeToken if restore fails".into(),
            },
            1_000_000,
        )
        .expect("issue challenge");

    let valid = ConfirmSubmissionDto {
        confirm_token: challenge.confirm_token.clone(),
        confirm_phrase: challenge.required_phrase.clone(),
        idempotency_key: "restore-req-1".into(),
    };
    svc.verify_submission_at(
        "usr_super",
        "cluster_restore",
        "agistack/prod-shared",
        &payload,
        &valid,
        1_010_000,
    )
    .expect("valid submission");

    // Different payload key order still matches canonical hash.
    let reordered = json!({ "suspend": true, "backup_ref": "bk-01" });
    svc.verify_submission_at(
        "usr_super",
        "cluster_restore",
        "agistack/prod-shared",
        &reordered,
        &valid,
        1_010_000,
    )
    .expect("canonical payload matches");

    // Tampered payload rejected.
    let tampered = json!({ "backup_ref": "bk-99", "suspend": true });
    assert!(matches!(
        svc.verify_submission_at(
            "usr_super",
            "cluster_restore",
            "agistack/prod-shared",
            &tampered,
            &valid,
            1_010_000,
        ),
        Err(GovernanceError::ConfirmationInvalid(_))
    ));

    // Different actor rejected.
    assert!(matches!(
        svc.verify_submission_at(
            "usr_other",
            "cluster_restore",
            "agistack/prod-shared",
            &payload,
            &valid,
            1_010_000,
        ),
        Err(GovernanceError::ConfirmationInvalid(_))
    ));

    // Expired challenge rejected.
    assert!(matches!(
        svc.verify_submission_at(
            "usr_super",
            "cluster_restore",
            "agistack/prod-shared",
            &payload,
            &valid,
            1_070_000,
        ),
        Err(GovernanceError::ConfirmationInvalid(_))
    ));
}

#[tokio::test]
async fn auth_store_session_revocation_and_audit_redaction_work() {
    let auth = InMemoryPlatformAuthStore::new();
    auth.create_tenant("tenant-alpha", "Alpha Corp", "standard")
        .await
        .unwrap();
    auth.upsert_cluster_binding(
        "tenant-alpha",
        "agistack-shared",
        "shared-pool-a",
        ClusterIsolationMode::Shared,
    )
    .await
    .unwrap();
    let user = auth
        .create_user(
            "admin@alpha.test",
            "Alpha Admin",
            "StrongPass123!",
            "tenant-alpha",
            "admin",
        )
        .await
        .unwrap();
    let sess = auth
        .create_session(&user.id, "tenant-alpha", "hash-1", crate::now_ms() + 60_000)
        .await
        .unwrap();
    assert!(auth.is_session_active(&sess.session_id).await.unwrap());
    assert!(auth
        .resolve_active_identity(&user.id, "tenant-alpha", &sess.session_id)
        .await
        .unwrap()
        .is_some());

    // Suspending tenant blocks non-platform tenant admin immediately.
    auth.update_tenant(
        "tenant-alpha",
        None,
        None,
        Some(AdminTenantStatus::Suspended),
    )
    .await
    .unwrap();
    assert!(auth
        .resolve_active_identity(&user.id, "tenant-alpha", &sess.session_id)
        .await
        .unwrap()
        .is_none());

    // Reactivating restores access, then revoking session invalidates immediately.
    auth.update_tenant("tenant-alpha", None, None, Some(AdminTenantStatus::Active))
        .await
        .unwrap();
    auth.revoke_session(&sess.session_id).await.unwrap();
    assert!(!auth.is_session_active(&sess.session_id).await.unwrap());

    // Platform role assignment works independently of tenant role.
    let binding = auth
        .set_platform_role(
            &user.id,
            PlatformRoleDto::PlatformOperator,
            vec!["agistack-shared".into()],
            "usr_super",
        )
        .await
        .unwrap();
    assert_eq!(binding.role, PlatformRoleDto::PlatformOperator);

    // Audit redacts secrets cleanly.
    let audit = InMemoryPlatformAuditStore::new();
    let recorded = audit
        .record(NewAuditEvent {
            trace_id: "tr-1".into(),
            actor_user_id: user.id.clone(),
            actor_role: "platform_operator".into(),
            actor_tenant_id: "tenant-alpha".into(),
            target_tenant_id: Some("tenant-alpha".into()),
            action: "provider.register".into(),
            resource_type: "external_provider".into(),
            resource_id: "cube-1".into(),
            access_kind: PlatformAuditAccessKind::Write,
            outcome: PlatformAuditOutcome::Allowed,
            reason: None,
            summary: json!({
                "endpoint": "https://cube.example.com",
                "api_key": "super-secret-value",
                "nested": { "kubeconfig": "secret-yaml" }
            }),
        })
        .await
        .unwrap();
    assert_eq!(recorded.summary["api_key"], "[REDACTED]");
    assert_eq!(recorded.summary["nested"]["kubeconfig"], "[REDACTED]");
    let (rows, total) = audit
        .query(&AuditQueryFilter {
            target_tenant_id: Some("tenant-alpha".into()),
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(total, 1);
    assert_eq!(rows.len(), 1);
}

#[tokio::test]
async fn external_resources_enforces_tenant_filtering_and_webhook_idempotency() {
    let ext = InMemoryExternalResourceStore::new();
    ext.upsert_provider(UpsertProviderInput {
        provider_id: "cube-primary".into(),
        kind: ExternalProviderKind::CubeSandbox,
        display_name: "CubeSandbox Primary".into(),
        endpoint_url: "https://cube-api.sandbox.svc.cluster.local:3000".into(),
        domain: Some("sandbox.example.com".into()),
        secret_record_key: Some("admin:provider:cube-primary:api_key".into()),
        operator_cr_ref: Some("agistack/cube-primary".into()),
        enabled: true,
        capabilities: default_capabilities_for_kind(ExternalProviderKind::CubeSandbox),
        limitations_note: default_limitations_note(ExternalProviderKind::CubeSandbox).into(),
    })
    .await
    .unwrap();

    ext.upsert_instance(UpsertSandboxInstanceInput {
        provider_id: "cube-primary".into(),
        external_sandbox_id: "sbx-alpha-1".into(),
        tenant_id: Some("tenant-alpha".into()),
        user_id: Some("u-alpha".into()),
        session_id: Some("s-alpha".into()),
        template_id: "agistack-base".into(),
        state: "running".into(),
        attribution: SandboxAttributionStatus::Attributed,
        vcpu_millis: Some(2000),
        memory_mb: Some(2048),
        encrypted_envd_token: Some("enc-v1".into()),
        expires_at_ms: None,
    })
    .await
    .unwrap();
    ext.upsert_instance(UpsertSandboxInstanceInput {
        provider_id: "cube-primary".into(),
        external_sandbox_id: "sbx-beta-1".into(),
        tenant_id: Some("tenant-beta".into()),
        user_id: Some("u-beta".into()),
        session_id: Some("s-beta".into()),
        template_id: "agistack-base".into(),
        state: "running".into(),
        attribution: SandboxAttributionStatus::Attributed,
        vcpu_millis: Some(2000),
        memory_mb: Some(2048),
        encrypted_envd_token: None,
        expires_at_ms: None,
    })
    .await
    .unwrap();

    let alpha_only = ext
        .list_instances(Some("cube-primary"), Some("tenant-alpha"))
        .await
        .unwrap();
    assert_eq!(alpha_only.len(), 1);
    assert_eq!(alpha_only[0].external_sandbox_id, "sbx-alpha-1");

    let first = ext
        .record_webhook_receipt(RecordWebhookInput {
            provider_id: "cube-primary".into(),
            delivery_id: "deliv-100".into(),
            event_type: "sandbox.lifecycle.killed".into(),
            external_resource_id: "sbx-alpha-1".into(),
            tenant_id: Some("tenant-alpha".into()),
            payload: json!({ "sandbox_id": "sbx-alpha-1", "token": "hide-me" }),
            processed_status: "processed".into(),
        })
        .await
        .unwrap();
    assert!(matches!(first, WebhookRecordOutcome::Recorded(_)));

    let dup = ext
        .record_webhook_receipt(RecordWebhookInput {
            provider_id: "cube-primary".into(),
            delivery_id: "deliv-100".into(),
            event_type: "sandbox.lifecycle.killed".into(),
            external_resource_id: "sbx-alpha-1".into(),
            tenant_id: Some("tenant-alpha".into()),
            payload: json!({ "sandbox_id": "sbx-alpha-1" }),
            processed_status: "processed".into(),
        })
        .await
        .unwrap();
    assert!(matches!(dup, WebhookRecordOutcome::Duplicate(_)));
}

#[tokio::test]
async fn platform_role_revocation_overrides_legacy_superadmin_membership() {
    let auth = InMemoryPlatformAuthStore::new();
    auth.create_tenant("tenant-alpha", "Alpha Corp", "standard")
        .await
        .unwrap();

    // Case 1: User has legacy `superadmin` tenant membership + explicit `platform_operator` binding.
    // Revoking the platform binding must yield `None`, never restoring/escalating to `PlatformSuperadmin`.
    let user = auth
        .create_user(
            "op-super@alpha.test",
            "Op Super",
            "StrongPass123!",
            "tenant-alpha",
            "superadmin",
        )
        .await
        .unwrap();
    let auth_initial = auth
        .authenticate(
            "op-super@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(
        auth_initial.platform_role,
        Some(PlatformRoleDto::PlatformSuperadmin)
    );

    auth.set_platform_role(
        &user.id,
        PlatformRoleDto::PlatformOperator,
        vec!["agistack-shared".into()],
        "usr_root",
    )
    .await
    .unwrap();
    let sess = auth
        .create_session(
            &user.id,
            "tenant-alpha",
            "hash-op",
            crate::now_ms() + 60_000,
        )
        .await
        .unwrap();
    let active_before = auth
        .resolve_active_identity(&user.id, "tenant-alpha", &sess.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        active_before.platform_role,
        Some(PlatformRoleDto::PlatformOperator)
    );

    assert!(auth.revoke_platform_role(&user.id).await.unwrap());
    assert!(!auth.revoke_platform_role(&user.id).await.unwrap());
    assert_eq!(auth.get_platform_role(&user.id).await.unwrap(), None);

    let after_auth = auth
        .authenticate(
            "op-super@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(after_auth.platform_role, None);
    let after_active = auth
        .resolve_active_identity(&user.id, "tenant-alpha", &sess.session_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after_active.platform_role, None);
    let listed = auth.list_users(Some("tenant-alpha")).await.unwrap();
    assert_eq!(
        listed
            .iter()
            .find(|u| u.id == user.id)
            .unwrap()
            .platform_role,
        None
    );

    // Re-granting clears revocation cleanly.
    auth.set_platform_role(
        &user.id,
        PlatformRoleDto::PlatformAuditor,
        vec![],
        "usr_root",
    )
    .await
    .unwrap();
    let regranted = auth
        .authenticate(
            "op-super@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(
        regranted.platform_role,
        Some(PlatformRoleDto::PlatformAuditor)
    );

    // Case 2: Legacy bootstrap superadmin with no prior binding row can also be revoked directly.
    let legacy = auth
        .create_user(
            "legacy-super@alpha.test",
            "Legacy Super",
            "StrongPass123!",
            "tenant-alpha",
            "superadmin",
        )
        .await
        .unwrap();
    assert!(auth.revoke_platform_role(&legacy.id).await.unwrap());
    let legacy_auth = auth
        .authenticate(
            "legacy-super@alpha.test",
            "StrongPass123!",
            Some("tenant-alpha"),
        )
        .await
        .unwrap();
    assert_eq!(legacy_auth.platform_role, None);
}

#[tokio::test]
async fn record_usage_rejects_conflicting_idempotent_replays_across_tenants_and_params() {
    let ledger = InMemoryQuotaLedger::new();
    let base_input = RecordUsageInput {
        tenant_id: "tenant-alpha".into(),
        user_id: Some("u1".into()),
        session_id: Some("s1".into()),
        dimension: QuotaDimension::MonthlyModelTokens,
        delta: 1500,
        unit: "tokens".into(),
        provider_id: Some("openai".into()),
        model_id: Some("gpt-5".into()),
        resource_ref: "turn-1".into(),
        idempotency_key: "usage-idem-conflict-1".into(),
    };
    let first = ledger.record_usage(base_input.clone()).await.unwrap();

    // Exact replay succeeds idempotently without double counting.
    let exact = ledger.record_usage(base_input.clone()).await.unwrap();
    assert_eq!(exact.event_id, first.event_id);

    // Cross-tenant reuse of idempotency_key must fail with Conflict (never return tenant-alpha's event).
    let mut wrong_tenant = base_input.clone();
    wrong_tenant.tenant_id = "tenant-beta".into();
    assert!(matches!(
        ledger.record_usage(wrong_tenant).await,
        Err(GovernanceError::Conflict(_))
    ));

    // Different dimension, delta, unit, or resource_ref must also fail with Conflict.
    let mut wrong_dim = base_input.clone();
    wrong_dim.dimension = QuotaDimension::StorageBytes;
    assert!(matches!(
        ledger.record_usage(wrong_dim).await,
        Err(GovernanceError::Conflict(_))
    ));

    let mut wrong_delta = base_input.clone();
    wrong_delta.delta = 9999;
    assert!(matches!(
        ledger.record_usage(wrong_delta).await,
        Err(GovernanceError::Conflict(_))
    ));

    let mut wrong_ref = base_input.clone();
    wrong_ref.resource_ref = "turn-2".into();
    assert!(matches!(
        ledger.record_usage(wrong_ref).await,
        Err(GovernanceError::Conflict(_))
    ));

    // Confirm tenant-alpha counted once and tenant-beta remained 0.
    let alpha_sum = ledger.summarize_usage("tenant-alpha").await.unwrap();
    let alpha_toks = alpha_sum
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::MonthlyModelTokens)
        .unwrap();
    assert_eq!(alpha_toks.used, Some(1500));

    let beta_sum = ledger.summarize_usage("tenant-beta").await.unwrap();
    let beta_toks = beta_sum
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::MonthlyModelTokens)
        .unwrap();
    assert_eq!(beta_toks.used, Some(0));
}

#[test]
fn rolling_30d_window_bounds_splits_partial_cutoff_hour_and_exact_hour() {
    use crate::pg_quota::{rolling_30d_window_bounds, HOUR_MS, THIRTY_DAYS_MS};

    // Exact hour boundary: no partial cutoff hour.
    let exact_now = THIRTY_DAYS_MS + 12 * HOUR_MS;
    assert_eq!(
        rolling_30d_window_bounds(exact_now),
        (12 * HOUR_MS, 12 * HOUR_MS)
    );

    // Mid-hour cutoff at 12:30: partial cutoff hour [12:30, 13:00), full buckets >= 13:00.
    let mid_now = THIRTY_DAYS_MS + 12 * HOUR_MS + 30 * 60 * 1000;
    assert_eq!(
        rolling_30d_window_bounds(mid_now),
        (12 * HOUR_MS + 30 * 60 * 1000, 13 * HOUR_MS)
    );

    // 1ms past hour boundary: partial cutoff hour [12:00:00.001, 13:00), full buckets >= 13:00.
    let edge_now = THIRTY_DAYS_MS + 12 * HOUR_MS + 1;
    assert_eq!(
        rolling_30d_window_bounds(edge_now),
        (12 * HOUR_MS + 1, 13 * HOUR_MS)
    );
}

#[tokio::test]
async fn external_instance_upsert_persists_newly_supplied_ownership_and_preserves_existing() {
    let ext = InMemoryExternalResourceStore::new();
    ext.upsert_provider(UpsertProviderInput {
        provider_id: "cube-own".into(),
        kind: ExternalProviderKind::CubeSandbox,
        display_name: "Cube Ownership".into(),
        endpoint_url: "https://cube-own.internal:3000".into(),
        domain: None,
        secret_record_key: None,
        operator_cr_ref: None,
        enabled: true,
        capabilities: default_capabilities_for_kind(ExternalProviderKind::CubeSandbox),
        limitations_note: default_limitations_note(ExternalProviderKind::CubeSandbox).into(),
    })
    .await
    .unwrap();

    // Initially recorded without ownership details.
    ext.upsert_instance(UpsertSandboxInstanceInput {
        provider_id: "cube-own".into(),
        external_sandbox_id: "sbx-1".into(),
        tenant_id: None,
        user_id: None,
        session_id: None,
        template_id: "base".into(),
        state: "running".into(),
        attribution: SandboxAttributionStatus::Orphan,
        vcpu_millis: Some(1000),
        memory_mb: Some(1024),
        encrypted_envd_token: None,
        expires_at_ms: None,
    })
    .await
    .unwrap();

    // Subsequent upsert supplies tenant/user/session attribution.
    let updated = ext
        .upsert_instance(UpsertSandboxInstanceInput {
            provider_id: "cube-own".into(),
            external_sandbox_id: "sbx-1".into(),
            tenant_id: Some("tenant-alpha".into()),
            user_id: Some("usr-1".into()),
            session_id: Some("sess-1".into()),
            template_id: "base".into(),
            state: "running".into(),
            attribution: SandboxAttributionStatus::Attributed,
            vcpu_millis: None,
            memory_mb: None,
            encrypted_envd_token: None,
            expires_at_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(updated.tenant_id.as_deref(), Some("tenant-alpha"));
    assert_eq!(updated.user_id.as_deref(), Some("usr-1"));
    assert_eq!(updated.session_id.as_deref(), Some("sess-1"));
    assert_eq!(updated.vcpu_millis, Some(1000));
    assert_eq!(updated.memory_mb, Some(1024));

    // Heartbeat without ownership fields preserves recorded attribution.
    let heartbeat = ext
        .upsert_instance(UpsertSandboxInstanceInput {
            provider_id: "cube-own".into(),
            external_sandbox_id: "sbx-1".into(),
            tenant_id: None,
            user_id: None,
            session_id: None,
            template_id: String::new(),
            state: "paused".into(),
            attribution: SandboxAttributionStatus::Attributed,
            vcpu_millis: None,
            memory_mb: None,
            encrypted_envd_token: None,
            expires_at_ms: None,
        })
        .await
        .unwrap();
    assert_eq!(heartbeat.user_id.as_deref(), Some("usr-1"));
    assert_eq!(heartbeat.session_id.as_deref(), Some("sess-1"));
    assert_eq!(heartbeat.template_id, "base");
}
