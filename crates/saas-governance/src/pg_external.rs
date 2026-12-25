//! PostgreSQL implementation of [`ExternalResourceStore`] backed by migration `0015` tables.

use agistack_admin_contracts::{
    ExternalProviderDto, ExternalProviderKind, ExternalSandboxInstanceDto, ExternalTemplateDto,
    FreshnessState, ProviderCapabilityMatrixDto, SandboxAttributionStatus, WebhookReceiptDto,
};
use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::audit::redact_audit_json;
use crate::error::{now_ms, GovernanceError, GovernanceResult};
use crate::external_resources::{
    ExternalResourceStore, RecordWebhookInput, UpsertProviderInput, UpsertSandboxInstanceInput,
    WebhookRecordOutcome,
};

fn pg_err(ctx: &str, err: sqlx::Error) -> GovernanceError {
    crate::error::map_pg_err(ctx, err)
}

/// PostgreSQL-backed [`ExternalResourceStore`].
#[derive(Clone)]
pub struct PgExternalResourceStore {
    pool: PgPool,
}

impl PgExternalResourceStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl ExternalResourceStore for PgExternalResourceStore {
    async fn list_providers(&self) -> GovernanceResult<Vec<ExternalProviderDto>> {
        let rows = sqlx::query(
            "SELECT provider_id, kind, display_name, endpoint_url, domain, capabilities_json, secret_record_key, operator_cr_ref, enabled, health_status, limitations_note, last_health_check_ms \
             FROM external_resource_providers ORDER BY provider_id ASC",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list external providers", e))?;
        Ok(rows.into_iter().map(row_to_provider).collect())
    }

    async fn get_provider(
        &self,
        provider_id: &str,
    ) -> GovernanceResult<Option<ExternalProviderDto>> {
        let row = sqlx::query(
            "SELECT provider_id, kind, display_name, endpoint_url, domain, capabilities_json, secret_record_key, operator_cr_ref, enabled, health_status, limitations_note, last_health_check_ms \
             FROM external_resource_providers WHERE provider_id = $1",
        )
        .bind(provider_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("get external provider", e))?;
        Ok(row.map(row_to_provider))
    }

    async fn upsert_provider(
        &self,
        input: UpsertProviderInput,
    ) -> GovernanceResult<ExternalProviderDto> {
        let caps = serde_json::to_value(&input.capabilities)
            .map_err(|e| GovernanceError::Storage(format!("serialize capabilities: {e}")))?;
        let now = now_ms();
        sqlx::query(
            "INSERT INTO external_resource_providers \
             (provider_id, kind, display_name, endpoint_url, domain, capabilities_json, secret_record_key, operator_cr_ref, enabled, limitations_note, updated_at_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11) \
             ON CONFLICT (provider_id) DO UPDATE SET \
               kind = EXCLUDED.kind, \
               display_name = EXCLUDED.display_name, \
               endpoint_url = EXCLUDED.endpoint_url, \
               domain = EXCLUDED.domain, \
               capabilities_json = EXCLUDED.capabilities_json, \
               secret_record_key = COALESCE(EXCLUDED.secret_record_key, external_resource_providers.secret_record_key), \
               operator_cr_ref = EXCLUDED.operator_cr_ref, \
               enabled = EXCLUDED.enabled, \
               limitations_note = EXCLUDED.limitations_note, \
               updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(input.provider_id.trim())
        .bind(input.kind.as_str())
        .bind(input.display_name.trim())
        .bind(input.endpoint_url.trim())
        .bind(&input.domain)
        .bind(&caps)
        .bind(&input.secret_record_key)
        .bind(&input.operator_cr_ref)
        .bind(input.enabled)
        .bind(&input.limitations_note)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("upsert external provider", e))?;
        self.get_provider(input.provider_id.trim())
            .await?
            .ok_or_else(|| GovernanceError::NotFound(format!("provider '{}'", input.provider_id)))
    }

    async fn delete_provider(&self, provider_id: &str) -> GovernanceResult<bool> {
        let res = sqlx::query("DELETE FROM external_resource_providers WHERE provider_id = $1")
            .bind(provider_id)
            .execute(&self.pool)
            .await
            .map_err(|e| pg_err("delete external provider", e))?;
        Ok(res.rows_affected() > 0)
    }

    async fn update_provider_health(
        &self,
        provider_id: &str,
        health_status: &str,
        checked_at_ms: i64,
    ) -> GovernanceResult<ExternalProviderDto> {
        sqlx::query(
            "UPDATE external_resource_providers SET health_status = $2, last_health_check_ms = $3, updated_at_ms = $3 WHERE provider_id = $1",
        )
        .bind(provider_id)
        .bind(health_status)
        .bind(checked_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("update provider health", e))?;
        self.get_provider(provider_id)
            .await?
            .ok_or_else(|| GovernanceError::NotFound(format!("provider '{provider_id}'")))
    }

    async fn list_templates(
        &self,
        provider_id: Option<&str>,
    ) -> GovernanceResult<Vec<ExternalTemplateDto>> {
        let rows = sqlx::query(
            "SELECT provider_id, template_id, alias, status, vcpu_millis, memory_mb, disk_mb, allowed_tenants_json, synced_at_ms \
             FROM external_sandbox_templates \
             WHERE ($1::TEXT IS NULL OR provider_id = $1) \
             ORDER BY provider_id ASC, template_id ASC",
        )
        .bind(provider_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list templates", e))?;
        Ok(rows.into_iter().map(row_to_template).collect())
    }

    async fn upsert_templates(
        &self,
        provider_id: &str,
        templates: Vec<ExternalTemplateDto>,
    ) -> GovernanceResult<Vec<ExternalTemplateDto>> {
        let mut tx = self.pool.begin().await.map_err(|e| pg_err("begin tx", e))?;
        let exists: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM external_resource_providers WHERE provider_id = $1")
                .bind(provider_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| pg_err("check provider exists", e))?;
        if exists.is_none() {
            return Err(GovernanceError::NotFound(format!(
                "provider '{provider_id}'"
            )));
        }
        for tmpl in templates {
            let allowed = serde_json::to_value(&tmpl.allowed_tenants).unwrap_or_default();
            sqlx::query(
                "INSERT INTO external_sandbox_templates \
                 (provider_id, template_id, alias, status, vcpu_millis, memory_mb, disk_mb, allowed_tenants_json, synced_at_ms) \
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
                 ON CONFLICT (provider_id, template_id) DO UPDATE SET \
                   alias = EXCLUDED.alias, \
                   status = EXCLUDED.status, \
                   vcpu_millis = EXCLUDED.vcpu_millis, \
                   memory_mb = EXCLUDED.memory_mb, \
                   disk_mb = EXCLUDED.disk_mb, \
                   allowed_tenants_json = EXCLUDED.allowed_tenants_json, \
                   synced_at_ms = EXCLUDED.synced_at_ms",
            )
            .bind(provider_id)
            .bind(&tmpl.template_id)
            .bind(&tmpl.alias)
            .bind(&tmpl.status)
            .bind(tmpl.vcpu_millis.map(|v| v as i64))
            .bind(tmpl.memory_mb.map(|v| v as i64))
            .bind(tmpl.disk_mb.map(|v| v as i64))
            .bind(&allowed)
            .bind(tmpl.synced_at_ms)
            .execute(&mut *tx)
            .await
            .map_err(|e| pg_err("upsert template", e))?;
        }
        tx.commit()
            .await
            .map_err(|e| pg_err("commit templates", e))?;
        self.list_templates(Some(provider_id)).await
    }

    async fn list_instances(
        &self,
        provider_id: Option<&str>,
        tenant_id: Option<&str>,
    ) -> GovernanceResult<Vec<ExternalSandboxInstanceDto>> {
        let rows = sqlx::query(
            "SELECT provider_id, external_sandbox_id, tenant_id, user_id, session_id, template_id, state, attribution_status, vcpu_millis, memory_mb, created_at_ms, last_seen_at_ms, expires_at_ms \
             FROM external_sandbox_instances \
             WHERE ($1::TEXT IS NULL OR provider_id = $1) \
               AND ($2::TEXT IS NULL OR tenant_id = $2) \
             ORDER BY created_at_ms DESC LIMIT 500",
        )
        .bind(provider_id)
        .bind(tenant_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list external instances", e))?;
        Ok(rows.into_iter().map(row_to_instance).collect())
    }

    async fn get_instance(
        &self,
        provider_id: &str,
        external_sandbox_id: &str,
    ) -> GovernanceResult<Option<(ExternalSandboxInstanceDto, Option<String>)>> {
        let row = sqlx::query(
            "SELECT provider_id, external_sandbox_id, tenant_id, user_id, session_id, template_id, state, attribution_status, vcpu_millis, memory_mb, encrypted_envd_token, created_at_ms, last_seen_at_ms, expires_at_ms \
             FROM external_sandbox_instances WHERE provider_id = $1 AND external_sandbox_id = $2",
        )
        .bind(provider_id)
        .bind(external_sandbox_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| pg_err("get external instance", e))?;
        Ok(row.map(|r| {
            let token: Option<String> = r.get("encrypted_envd_token");
            (row_to_instance(r), token)
        }))
    }

    async fn upsert_instance(
        &self,
        input: UpsertSandboxInstanceInput,
    ) -> GovernanceResult<ExternalSandboxInstanceDto> {
        let now = now_ms();
        let attr_str = attribution_as_str(input.attribution);
        sqlx::query(
            "INSERT INTO external_sandbox_instances \
             (provider_id, external_sandbox_id, tenant_id, user_id, session_id, template_id, state, attribution_status, vcpu_millis, memory_mb, encrypted_envd_token, created_at_ms, last_seen_at_ms, expires_at_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $12, $13) \
             ON CONFLICT (provider_id, external_sandbox_id) DO UPDATE SET \
               tenant_id = COALESCE(EXCLUDED.tenant_id, external_sandbox_instances.tenant_id), \
               user_id = COALESCE(EXCLUDED.user_id, external_sandbox_instances.user_id), \
               session_id = COALESCE(EXCLUDED.session_id, external_sandbox_instances.session_id), \
               template_id = CASE WHEN EXCLUDED.template_id <> '' THEN EXCLUDED.template_id ELSE external_sandbox_instances.template_id END, \
               state = EXCLUDED.state, \
               attribution_status = EXCLUDED.attribution_status, \
               vcpu_millis = COALESCE(EXCLUDED.vcpu_millis, external_sandbox_instances.vcpu_millis), \
               memory_mb = COALESCE(EXCLUDED.memory_mb, external_sandbox_instances.memory_mb), \
               encrypted_envd_token = COALESCE(EXCLUDED.encrypted_envd_token, external_sandbox_instances.encrypted_envd_token), \
               last_seen_at_ms = EXCLUDED.last_seen_at_ms, \
               expires_at_ms = COALESCE(EXCLUDED.expires_at_ms, external_sandbox_instances.expires_at_ms)",
        )
        .bind(&input.provider_id)
        .bind(&input.external_sandbox_id)
        .bind(&input.tenant_id)
        .bind(&input.user_id)
        .bind(&input.session_id)
        .bind(&input.template_id)
        .bind(&input.state)
        .bind(attr_str)
        .bind(input.vcpu_millis.map(|v| v as i64))
        .bind(input.memory_mb.map(|v| v as i64))
        .bind(&input.encrypted_envd_token)
        .bind(now)
        .bind(input.expires_at_ms)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("upsert external instance", e))?;
        self.get_instance(&input.provider_id, &input.external_sandbox_id)
            .await?
            .map(|(dto, _)| dto)
            .ok_or_else(|| {
                GovernanceError::NotFound(format!(
                    "instance '{}/{}'",
                    input.provider_id, input.external_sandbox_id
                ))
            })
    }

    async fn update_instance_state(
        &self,
        provider_id: &str,
        external_sandbox_id: &str,
        state: &str,
        attribution: Option<SandboxAttributionStatus>,
    ) -> GovernanceResult<Option<ExternalSandboxInstanceDto>> {
        let now = now_ms();
        let attr = attribution.map(attribution_as_str);
        sqlx::query(
            "UPDATE external_sandbox_instances \
             SET state = $3, attribution_status = COALESCE($4, attribution_status), last_seen_at_ms = $5 \
             WHERE provider_id = $1 AND external_sandbox_id = $2",
        )
        .bind(provider_id)
        .bind(external_sandbox_id)
        .bind(state)
        .bind(attr)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("update instance state", e))?;
        Ok(self
            .get_instance(provider_id, external_sandbox_id)
            .await?
            .map(|(dto, _)| dto))
    }

    async fn record_webhook_receipt(
        &self,
        input: RecordWebhookInput,
    ) -> GovernanceResult<WebhookRecordOutcome> {
        let receipt_id = format!("whr_{}", Uuid::new_v4().simple());
        let now = now_ms();
        let payload_redacted = redact_audit_json(&input.payload);
        let inserted = sqlx::query(
            "INSERT INTO external_webhook_receipts \
             (receipt_id, provider_id, delivery_id, event_type, external_resource_id, tenant_id, payload_redacted_json, processed_status, received_at_ms) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) \
             ON CONFLICT (provider_id, delivery_id) DO NOTHING",
        )
        .bind(&receipt_id)
        .bind(&input.provider_id)
        .bind(&input.delivery_id)
        .bind(&input.event_type)
        .bind(&input.external_resource_id)
        .bind(&input.tenant_id)
        .bind(&payload_redacted)
        .bind(&input.processed_status)
        .bind(now)
        .execute(&self.pool)
        .await
        .map_err(|e| pg_err("insert webhook receipt", e))?;
        let row = sqlx::query(
            "SELECT receipt_id, provider_id, delivery_id, event_type, external_resource_id, tenant_id, processed_status, received_at_ms \
             FROM external_webhook_receipts WHERE provider_id = $1 AND delivery_id = $2",
        )
        .bind(&input.provider_id)
        .bind(&input.delivery_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| pg_err("select webhook receipt", e))?;
        let dto = WebhookReceiptDto {
            receipt_id: row.get("receipt_id"),
            provider_id: row.get("provider_id"),
            delivery_id: row.get("delivery_id"),
            event_type: row.get("event_type"),
            external_resource_id: row.get("external_resource_id"),
            tenant_id: row.get("tenant_id"),
            processed_status: row.get("processed_status"),
            received_at_ms: row.get("received_at_ms"),
        };
        if inserted.rows_affected() > 0 {
            Ok(WebhookRecordOutcome::Recorded(dto))
        } else {
            Ok(WebhookRecordOutcome::Duplicate(dto))
        }
    }

    async fn list_webhook_receipts(
        &self,
        provider_id: Option<&str>,
        tenant_id: Option<&str>,
        limit: usize,
    ) -> GovernanceResult<Vec<WebhookReceiptDto>> {
        let rows = sqlx::query(
            "SELECT receipt_id, provider_id, delivery_id, event_type, external_resource_id, tenant_id, processed_status, received_at_ms \
             FROM external_webhook_receipts \
             WHERE ($1::TEXT IS NULL OR provider_id = $1) \
               AND ($2::TEXT IS NULL OR tenant_id = $2) \
             ORDER BY received_at_ms DESC LIMIT $3",
        )
        .bind(provider_id)
        .bind(tenant_id)
        .bind(limit.clamp(1, 500) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| pg_err("list webhook receipts", e))?;
        Ok(rows
            .into_iter()
            .map(|r| WebhookReceiptDto {
                receipt_id: r.get("receipt_id"),
                provider_id: r.get("provider_id"),
                delivery_id: r.get("delivery_id"),
                event_type: r.get("event_type"),
                external_resource_id: r.get("external_resource_id"),
                tenant_id: r.get("tenant_id"),
                processed_status: r.get("processed_status"),
                received_at_ms: r.get("received_at_ms"),
            })
            .collect())
    }

    async fn count_active_sandboxes_all(&self) -> GovernanceResult<u64> {
        let cnt: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM external_sandbox_instances WHERE state IN ('starting', 'running', 'paused')",
        )
        .fetch_one(&self.pool)
        .await
        .map_err(|e| pg_err("count active sandboxes", e))?;
        Ok(cnt.max(0) as u64)
    }
}

fn attribution_as_str(status: SandboxAttributionStatus) -> &'static str {
    match status {
        SandboxAttributionStatus::Attributed => "attributed",
        SandboxAttributionStatus::Orphan => "orphan",
        SandboxAttributionStatus::Drift => "drift",
    }
}

fn row_to_provider(r: sqlx::postgres::PgRow) -> ExternalProviderDto {
    let kind = ExternalProviderKind::parse(&r.get::<String, _>("kind"))
        .unwrap_or(ExternalProviderKind::Custom);
    let caps_json: serde_json::Value = r.get("capabilities_json");
    let capabilities: ProviderCapabilityMatrixDto =
        serde_json::from_value(caps_json).unwrap_or_default();
    let health_status: String = r.get("health_status");
    let freshness = match health_status.as_str() {
        "healthy" | "degraded" => FreshnessState::Fresh,
        _ => FreshnessState::Unknown,
    };
    let secret_key: Option<String> = r.get("secret_record_key");
    ExternalProviderDto {
        provider_id: r.get("provider_id"),
        kind,
        display_name: r.get("display_name"),
        endpoint_url: r.get("endpoint_url"),
        domain: r.get("domain"),
        enabled: r.get("enabled"),
        has_credentials: secret_key.is_some(),
        operator_cr_ref: r.get("operator_cr_ref"),
        health_status,
        freshness,
        last_health_check_ms: r.get("last_health_check_ms"),
        capabilities,
        limitations_note: r.get("limitations_note"),
    }
}

fn row_to_template(r: sqlx::postgres::PgRow) -> ExternalTemplateDto {
    let allowed_json: serde_json::Value = r.get("allowed_tenants_json");
    let allowed_tenants: Vec<String> = serde_json::from_value(allowed_json).unwrap_or_default();
    ExternalTemplateDto {
        provider_id: r.get("provider_id"),
        template_id: r.get("template_id"),
        alias: r.get("alias"),
        status: r.get("status"),
        vcpu_millis: r
            .get::<Option<i64>, _>("vcpu_millis")
            .map(|v| v.max(0) as u64),
        memory_mb: r
            .get::<Option<i64>, _>("memory_mb")
            .map(|v| v.max(0) as u64),
        disk_mb: r.get::<Option<i64>, _>("disk_mb").map(|v| v.max(0) as u64),
        allowed_tenants,
        synced_at_ms: r.get("synced_at_ms"),
    }
}

fn row_to_instance(r: sqlx::postgres::PgRow) -> ExternalSandboxInstanceDto {
    let attribution = match r.get::<String, _>("attribution_status").as_str() {
        "orphan" => SandboxAttributionStatus::Orphan,
        "drift" => SandboxAttributionStatus::Drift,
        _ => SandboxAttributionStatus::Attributed,
    };
    ExternalSandboxInstanceDto {
        provider_id: r.get("provider_id"),
        external_sandbox_id: r.get("external_sandbox_id"),
        tenant_id: r.get("tenant_id"),
        user_id: r.get("user_id"),
        session_id: r.get("session_id"),
        template_id: r.get("template_id"),
        state: r.get("state"),
        attribution,
        vcpu_millis: r
            .get::<Option<i64>, _>("vcpu_millis")
            .map(|v| v.max(0) as u64),
        memory_mb: r
            .get::<Option<i64>, _>("memory_mb")
            .map(|v| v.max(0) as u64),
        created_at_ms: r.get("created_at_ms"),
        last_seen_at_ms: r.get("last_seen_at_ms"),
        expires_at_ms: r.get("expires_at_ms"),
    }
}
