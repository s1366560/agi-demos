use super::*;

fn token_event(tenant: &str, delta: i64, key: &str) -> RecordUsageInput {
    RecordUsageInput {
        tenant_id: tenant.into(),
        user_id: None,
        session_id: None,
        dimension: QuotaDimension::MonthlyModelTokens,
        delta,
        unit: "tokens".into(),
        provider_id: None,
        model_id: None,
        resource_ref: key.into(),
        idempotency_key: key.into(),
    }
}

fn monthly_tokens_used(summary: &TenantUsageSummaryDto) -> Option<u64> {
    summary
        .items
        .iter()
        .find(|i| i.dimension == QuotaDimension::MonthlyModelTokens)
        .and_then(|i| i.used)
}

#[tokio::test]
async fn negative_token_deltas_adjust_usage_and_admission_with_pg_parity() {
    let ledger = InMemoryQuotaLedger::new();
    ledger
        .upsert_policy(
            "t-signed",
            0,
            "enforce",
            TenantQuotaLimitsDto {
                max_monthly_model_tokens: Some(100),
                ..Default::default()
            },
            "admin",
        )
        .await
        .unwrap();

    ledger
        .record_usage(token_event("t-signed", 100, "k1"))
        .await
        .unwrap();
    ledger
        .record_usage(token_event("t-signed", -20, "k2"))
        .await
        .unwrap();
    // Idempotent replay of negative correction must not subtract twice.
    ledger
        .record_usage(token_event("t-signed", -20, "k2"))
        .await
        .unwrap();
    let sum = ledger.summarize_usage("t-signed").await.unwrap();
    assert_eq!(monthly_tokens_used(&sum), Some(80));

    // Admission sees 80 used and allows reserving 20 up to limit 100.
    let res = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "t-signed".into(),
            dimension: QuotaDimension::MonthlyModelTokens,
            amount: 20,
            resource_ref: "turn-ok".into(),
            idempotency_key: "res-20".into(),
            ttl_ms: 60_000,
        })
        .await
        .unwrap();
    assert!(matches!(res, ReserveOutcome::Reserved(_)));

    // Negative-first then positive preserves signed net total (-50 + 100 = 50), flooring display at 0.
    ledger
        .record_usage(token_event("t-neg-first", -50, "nf1"))
        .await
        .unwrap();
    assert_eq!(
        monthly_tokens_used(&ledger.summarize_usage("t-neg-first").await.unwrap()),
        Some(0)
    );
    ledger
        .record_usage(token_event("t-neg-first", 100, "nf2"))
        .await
        .unwrap();
    assert_eq!(
        monthly_tokens_used(&ledger.summarize_usage("t-neg-first").await.unwrap()),
        Some(50)
    );
}

#[tokio::test]
async fn monthly_token_usage_expires_outside_rolling_30_day_window() {
    let ledger = InMemoryQuotaLedger::new();
    ledger
        .upsert_policy(
            "t-expiry",
            0,
            "enforce",
            TenantQuotaLimitsDto {
                max_monthly_model_tokens: Some(100),
                ..Default::default()
            },
            "admin",
        )
        .await
        .unwrap();

    // Record an event that exhausts the 100-token monthly limit, plus a recent 40-token event.
    ledger
        .record_usage(token_event("t-expiry", 100, "old-full"))
        .await
        .unwrap();
    ledger
        .record_usage(token_event("t-expiry", 40, "recent-ok"))
        .await
        .unwrap();

    // Age `old-full` past the 30-day rolling cutoff while keeping `recent-ok` inside the window.
    {
        let mut guard = ledger.state.lock().unwrap();
        let now = now_ms();
        for ev in &mut guard.ledger {
            if ev.idempotency_key == "old-full" {
                ev.recorded_at_ms = now - THIRTY_DAYS_MS - 60_000;
            } else if ev.idempotency_key == "recent-ok" {
                ev.recorded_at_ms = now - THIRTY_DAYS_MS + 60_000;
            }
        }
    }

    // Expired 100-token event is excluded from summary; only the 40-token in-window event counts.
    let summary = ledger.summarize_usage("t-expiry").await.unwrap();
    assert_eq!(monthly_tokens_used(&summary), Some(40));

    // Admission allows reserving 60 (40 + 60 == 100) and rejects 61 (40 + 61 > 100).
    let over = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "t-expiry".into(),
            dimension: QuotaDimension::MonthlyModelTokens,
            amount: 61,
            resource_ref: "turn-over".into(),
            idempotency_key: "exp-over".into(),
            ttl_ms: 60_000,
        })
        .await;
    assert!(matches!(
        over,
        Err(GovernanceError::QuotaExceeded {
            current: 40,
            limit: 100,
            ..
        })
    ));

    let ok = ledger
        .reserve(ReserveQuotaInput {
            tenant_id: "t-expiry".into(),
            dimension: QuotaDimension::MonthlyModelTokens,
            amount: 60,
            resource_ref: "turn-fit".into(),
            idempotency_key: "exp-fit".into(),
            ttl_ms: 60_000,
        })
        .await
        .unwrap();
    assert!(matches!(ok, ReserveOutcome::Reserved(_)));
}
