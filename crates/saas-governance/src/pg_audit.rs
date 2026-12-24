//! PostgreSQL-backed durable [`PlatformAuditStore`].

use agistack_admin_contracts::{
    PlatformAuditAccessKind, PlatformAuditEventDto, PlatformAuditOutcome,
};
use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::audit::{redact_audit_json, AuditQueryFilter, NewAuditEvent, PlatformAuditStore};
use crate::error::{now_ms, GovernanceError, GovernanceResult};

fn pg_audit_err(ctx: &str, err: sqlx::Error) -> GovernanceError {
    GovernanceError::Storage(format!("{ctx}: {err}"))
}

/// PostgreSQL-backed durable [`PlatformAuditStore`].
#[derive(Clone)]
pub struct PgPlatformAuditStore {
    pool: PgPool,
}

impl PgPlatformAuditStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl PlatformAuditStore for PgPlatformAuditStore {
    async fn record(&self, event: NewAuditEvent) -> GovernanceResult<PlatformAuditEventDto> {
        let event_id = format!("aud_{}", Uuid::new_v4().simple());
        let occurred_at_ms = now_ms();
        let trace_id = if event.trace_id.trim().is_empty() {
            format!("tr_{}", Uuid::new_v4().simple())
        } else {
            event.trace_id
        };
        let summary = redact_audit_json(&event.summary);
        let access_kind_str = match event.access_kind {
            PlatformAuditAccessKind::Read => "read",
            PlatformAuditAccessKind::Write => "write",
        };
        let outcome_str = match event.outcome {
            PlatformAuditOutcome::Allowed => "allowed",
            PlatformAuditOutcome::Denied => "denied",
            PlatformAuditOutcome::Failed => "failed",
        };
        sqlx::query(
            "INSERT INTO platform_audit_events \
             (event_id, occurred_at_ms, trace_id, actor_user_id, actor_role, actor_tenant_id, target_tenant_id, action, resource_type, resource_id, access_kind, outcome, reason, summary_json) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(&event_id)
        .bind(occurred_at_ms)
        .bind(&trace_id)
        .bind(&event.actor_user_id)
        .bind(&event.actor_role)
        .bind(&event.actor_tenant_id)
        .bind(&event.target_tenant_id)
        .bind(&event.action)
        .bind(&event.resource_type)
        .bind(&event.resource_id)
        .bind(access_kind_str)
        .bind(outcome_str)
        .bind(&event.reason)
        .bind(&summary)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_audit_err("insert platform_audit_events", e))?;
        Ok(PlatformAuditEventDto {
            event_id,
            occurred_at_ms,
            trace_id,
            actor_user_id: event.actor_user_id,
            actor_role: event.actor_role,
            actor_tenant_id: event.actor_tenant_id,
            target_tenant_id: event.target_tenant_id,
            action: event.action,
            resource_type: event.resource_type,
            resource_id: event.resource_id,
            access_kind: event.access_kind,
            outcome: event.outcome,
            reason: event.reason,
            summary,
        })
    }

    async fn query(
        &self,
        filter: &AuditQueryFilter,
    ) -> GovernanceResult<(Vec<PlatformAuditEventDto>, u64)> {
        let access_str = filter.access_kind.map(|k| match k {
            PlatformAuditAccessKind::Read => "read",
            PlatformAuditAccessKind::Write => "write",
        });
        let outcome_str = filter.outcome.map(|o| match o {
            PlatformAuditOutcome::Allowed => "allowed",
            PlatformAuditOutcome::Denied => "denied",
            PlatformAuditOutcome::Failed => "failed",
        });
        let limit = filter.limit.clamp(1, 500) as i64;
        let offset = filter.offset as i64;
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM platform_audit_events \
             WHERE ($1::TEXT IS NULL OR target_tenant_id = $1 OR actor_tenant_id = $1) \
               AND ($2::TEXT IS NULL OR actor_user_id = $2) \
               AND ($3::TEXT IS NULL OR action LIKE ('%' || $3 || '%')) \
               AND ($4::TEXT IS NULL OR access_kind = $4) \
               AND ($5::TEXT IS NULL OR outcome = $5)",
        )
        .bind(&filter.target_tenant_id)
        .bind(&filter.actor_user_id)
        .bind(&filter.action)
        .bind(access_str)
        .bind(outcome_str)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| pg_audit_err("count platform_audit_events", e))?;

        let rows = sqlx::query(
            "SELECT event_id, occurred_at_ms, trace_id, actor_user_id, actor_role, actor_tenant_id, target_tenant_id, action, resource_type, resource_id, access_kind, outcome, reason, summary_json \
             FROM platform_audit_events \
             WHERE ($1::TEXT IS NULL OR target_tenant_id = $1 OR actor_tenant_id = $1) \
               AND ($2::TEXT IS NULL OR actor_user_id = $2) \
               AND ($3::TEXT IS NULL OR action LIKE ('%' || $3 || '%')) \
               AND ($4::TEXT IS NULL OR access_kind = $4) \
               AND ($5::TEXT IS NULL OR outcome = $5) \
             ORDER BY occurred_at_ms DESC LIMIT $6 OFFSET $7",
        )
        .bind(&filter.target_tenant_id)
        .bind(&filter.actor_user_id)
        .bind(&filter.action)
        .bind(access_str)
        .bind(outcome_str)
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_audit_err("query platform_audit_events", e))?;

        let events = rows
            .into_iter()
            .map(|r| PlatformAuditEventDto {
                event_id: r.get("event_id"),
                occurred_at_ms: r.get("occurred_at_ms"),
                trace_id: r.get("trace_id"),
                actor_user_id: r.get("actor_user_id"),
                actor_role: r.get("actor_role"),
                actor_tenant_id: r.get("actor_tenant_id"),
                target_tenant_id: r.get("target_tenant_id"),
                action: r.get("action"),
                resource_type: r.get("resource_type"),
                resource_id: r.get("resource_id"),
                access_kind: match r.get::<String, _>("access_kind").as_str() {
                    "read" => PlatformAuditAccessKind::Read,
                    _ => PlatformAuditAccessKind::Write,
                },
                outcome: match r.get::<String, _>("outcome").as_str() {
                    "denied" => PlatformAuditOutcome::Denied,
                    "failed" => PlatformAuditOutcome::Failed,
                    _ => PlatformAuditOutcome::Allowed,
                },
                reason: r.get("reason"),
                summary: r.get("summary_json"),
            })
            .collect();
        Ok((events, total.max(0) as u64))
    }
}
