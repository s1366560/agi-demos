//! Authoritative external resource provider registry, template catalog,
//! tenant-to-sandbox ownership attribution ledger, and idempotent webhook receipt store.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_admin_contracts::{
    ExternalProviderDto, ExternalProviderKind, ExternalSandboxInstanceDto, ExternalTemplateDto,
    FreshnessState, ProviderCapabilityMatrixDto, SandboxAttributionStatus, WebhookReceiptDto,
};
use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;

use crate::audit::redact_audit_json;
use crate::error::{now_ms, GovernanceError, GovernanceResult};

/// Default capability profile for known external provider kinds.
pub fn default_capabilities_for_kind(kind: ExternalProviderKind) -> ProviderCapabilityMatrixDto {
    match kind {
        ExternalProviderKind::CubeSandbox => ProviderCapabilityMatrixDto {
            hardware_isolated: true,
            list_templates: true,
            list_instances: true,
            pause_resume: true,
            snapshots: true,
            volumes: true,
            timeout_extend: true,
            egress_rules: true,
            lifecycle_webhooks: true,
            native_multi_tenancy: false,
        },
        ExternalProviderKind::E2bCompat => ProviderCapabilityMatrixDto {
            hardware_isolated: true,
            list_templates: true,
            list_instances: true,
            pause_resume: true,
            snapshots: false,
            volumes: false,
            timeout_extend: true,
            egress_rules: false,
            lifecycle_webhooks: true,
            native_multi_tenancy: false,
        },
        ExternalProviderKind::Docker => ProviderCapabilityMatrixDto {
            hardware_isolated: false,
            list_templates: false,
            list_instances: true,
            pause_resume: false,
            snapshots: false,
            volumes: false,
            timeout_extend: false,
            egress_rules: false,
            lifecycle_webhooks: false,
            native_multi_tenancy: false,
        },
        ExternalProviderKind::Custom => ProviderCapabilityMatrixDto::default(),
    }
}

/// Default truthfulness disclaimer explaining provider-side isolation constraints.
pub fn default_limitations_note(kind: ExternalProviderKind) -> &'static str {
    match kind {
        ExternalProviderKind::CubeSandbox => {
            "CubeAPI has no native per-tenant list filter; AGI Stack enforces tenant ownership via external_sandbox_instances and never exposes raw CubeAPI keys or CubeOps /internal/v1/*."
        }
        ExternalProviderKind::E2bCompat => {
            "E2B-compatible API keys are shared per provider; AGI Stack brokers all lifecycle calls and enforces per-tenant ownership attribution."
        }
        ExternalProviderKind::Docker => {
            "Container isolation (non-MicroVM); pause/resume and snapshots are unsupported."
        }
        ExternalProviderKind::Custom => {
            "Custom external provider; capabilities are evaluated strictly from declared matrix."
        }
    }
}

/// Persisted external provider registration input.
#[derive(Debug, Clone)]
pub struct UpsertProviderInput {
    pub provider_id: String,
    pub kind: ExternalProviderKind,
    pub display_name: String,
    pub endpoint_url: String,
    pub domain: Option<String>,
    pub secret_record_key: Option<String>,
    pub operator_cr_ref: Option<String>,
    pub enabled: bool,
    pub capabilities: ProviderCapabilityMatrixDto,
    pub limitations_note: String,
}

/// Persisted external sandbox attribution row including optional encrypted `envd` token.
#[derive(Debug, Clone)]
pub struct UpsertSandboxInstanceInput {
    pub provider_id: String,
    pub external_sandbox_id: String,
    pub tenant_id: Option<String>,
    pub user_id: Option<String>,
    pub session_id: Option<String>,
    pub template_id: String,
    pub state: String,
    pub attribution: SandboxAttributionStatus,
    pub vcpu_millis: Option<u64>,
    pub memory_mb: Option<u64>,
    pub encrypted_envd_token: Option<String>,
    pub expires_at_ms: Option<i64>,
}

/// Incoming webhook receipt input (idempotent on `(provider_id, delivery_id)`).
#[derive(Debug, Clone)]
pub struct RecordWebhookInput {
    pub provider_id: String,
    pub delivery_id: String,
    pub event_type: String,
    pub external_resource_id: String,
    pub tenant_id: Option<String>,
    pub payload: Value,
    pub processed_status: String,
}

/// Result of idempotent webhook recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookRecordOutcome {
    Recorded(WebhookReceiptDto),
    Duplicate(WebhookReceiptDto),
}

/// Authoritative external resource store backed by PostgreSQL or in-memory state.
#[async_trait]
pub trait ExternalResourceStore: Send + Sync {
    async fn list_providers(&self) -> GovernanceResult<Vec<ExternalProviderDto>>;

    async fn get_provider(
        &self,
        provider_id: &str,
    ) -> GovernanceResult<Option<ExternalProviderDto>>;

    async fn upsert_provider(
        &self,
        input: UpsertProviderInput,
    ) -> GovernanceResult<ExternalProviderDto>;

    async fn delete_provider(&self, provider_id: &str) -> GovernanceResult<bool>;

    async fn update_provider_health(
        &self,
        provider_id: &str,
        health_status: &str,
        checked_at_ms: i64,
    ) -> GovernanceResult<ExternalProviderDto>;

    async fn list_templates(
        &self,
        provider_id: Option<&str>,
    ) -> GovernanceResult<Vec<ExternalTemplateDto>>;

    async fn upsert_templates(
        &self,
        provider_id: &str,
        templates: Vec<ExternalTemplateDto>,
    ) -> GovernanceResult<Vec<ExternalTemplateDto>>;

    async fn list_instances(
        &self,
        provider_id: Option<&str>,
        tenant_id: Option<&str>,
    ) -> GovernanceResult<Vec<ExternalSandboxInstanceDto>>;

    async fn get_instance(
        &self,
        provider_id: &str,
        external_sandbox_id: &str,
    ) -> GovernanceResult<Option<(ExternalSandboxInstanceDto, Option<String>)>>;

    async fn upsert_instance(
        &self,
        input: UpsertSandboxInstanceInput,
    ) -> GovernanceResult<ExternalSandboxInstanceDto>;

    async fn update_instance_state(
        &self,
        provider_id: &str,
        external_sandbox_id: &str,
        state: &str,
        attribution: Option<SandboxAttributionStatus>,
    ) -> GovernanceResult<Option<ExternalSandboxInstanceDto>>;

    async fn record_webhook_receipt(
        &self,
        input: RecordWebhookInput,
    ) -> GovernanceResult<WebhookRecordOutcome>;

    async fn list_webhook_receipts(
        &self,
        provider_id: Option<&str>,
        tenant_id: Option<&str>,
        limit: usize,
    ) -> GovernanceResult<Vec<WebhookReceiptDto>>;

    async fn count_active_sandboxes_all(&self) -> GovernanceResult<u64>;
}

#[derive(Default)]
struct MemExternalState {
    providers: BTreeMap<String, ExternalProviderDto>,
    templates: BTreeMap<(String, String), ExternalTemplateDto>,
    instances: BTreeMap<(String, String), (ExternalSandboxInstanceDto, Option<String>)>,
    receipts: Vec<WebhookReceiptDto>,
    receipt_keys: BTreeMap<(String, String), WebhookReceiptDto>,
}

/// Thread-safe in-memory [`ExternalResourceStore`] for unit, contract, and synthetic tests.
#[derive(Clone, Default)]
pub struct InMemoryExternalResourceStore {
    state: Arc<RwLock<MemExternalState>>,
}

impl InMemoryExternalResourceStore {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl ExternalResourceStore for InMemoryExternalResourceStore {
    async fn list_providers(&self) -> GovernanceResult<Vec<ExternalProviderDto>> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        Ok(g.providers.values().cloned().collect())
    }

    async fn get_provider(
        &self,
        provider_id: &str,
    ) -> GovernanceResult<Option<ExternalProviderDto>> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        Ok(g.providers.get(provider_id).cloned())
    }

    async fn upsert_provider(
        &self,
        input: UpsertProviderInput,
    ) -> GovernanceResult<ExternalProviderDto> {
        if input.provider_id.trim().is_empty() || input.endpoint_url.trim().is_empty() {
            return Err(GovernanceError::Validation(
                "provider_id and endpoint_url must be non-empty".into(),
            ));
        }
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        let existing = g.providers.get(&input.provider_id);
        let dto = ExternalProviderDto {
            provider_id: input.provider_id.trim().to_string(),
            kind: input.kind,
            display_name: input.display_name.trim().to_string(),
            endpoint_url: input.endpoint_url.trim().to_string(),
            domain: input.domain,
            enabled: input.enabled,
            has_credentials: input.secret_record_key.is_some()
                || existing.is_some_and(|p| p.has_credentials),
            operator_cr_ref: input.operator_cr_ref,
            health_status: existing
                .map(|p| p.health_status.clone())
                .unwrap_or_else(|| "unknown".to_string()),
            freshness: existing
                .map(|p| p.freshness)
                .unwrap_or(FreshnessState::Unknown),
            last_health_check_ms: existing.and_then(|p| p.last_health_check_ms),
            capabilities: input.capabilities,
            limitations_note: input.limitations_note,
        };
        g.providers.insert(dto.provider_id.clone(), dto.clone());
        Ok(dto)
    }

    async fn delete_provider(&self, provider_id: &str) -> GovernanceResult<bool> {
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        let removed = g.providers.remove(provider_id).is_some();
        if removed {
            g.templates.retain(|(pid, _), _| pid != provider_id);
            g.instances.retain(|(pid, _), _| pid != provider_id);
        }
        Ok(removed)
    }

    async fn update_provider_health(
        &self,
        provider_id: &str,
        health_status: &str,
        checked_at_ms: i64,
    ) -> GovernanceResult<ExternalProviderDto> {
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        let p = g
            .providers
            .get_mut(provider_id)
            .ok_or_else(|| GovernanceError::NotFound(format!("provider '{provider_id}'")))?;
        p.health_status = health_status.to_string();
        p.last_health_check_ms = Some(checked_at_ms);
        p.freshness = match health_status {
            "healthy" | "degraded" => FreshnessState::Fresh,
            _ => FreshnessState::Unknown,
        };
        Ok(p.clone())
    }

    async fn list_templates(
        &self,
        provider_id: Option<&str>,
    ) -> GovernanceResult<Vec<ExternalTemplateDto>> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        Ok(g.templates
            .values()
            .filter(|t| provider_id.is_none_or(|pid| t.provider_id == pid))
            .cloned()
            .collect())
    }

    async fn upsert_templates(
        &self,
        provider_id: &str,
        templates: Vec<ExternalTemplateDto>,
    ) -> GovernanceResult<Vec<ExternalTemplateDto>> {
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        if !g.providers.contains_key(provider_id) {
            return Err(GovernanceError::NotFound(format!(
                "provider '{provider_id}'"
            )));
        }
        for mut tmpl in templates {
            tmpl.provider_id = provider_id.to_string();
            g.templates
                .insert((provider_id.to_string(), tmpl.template_id.clone()), tmpl);
        }
        Ok(g.templates
            .values()
            .filter(|t| t.provider_id == provider_id)
            .cloned()
            .collect())
    }

    async fn list_instances(
        &self,
        provider_id: Option<&str>,
        tenant_id: Option<&str>,
    ) -> GovernanceResult<Vec<ExternalSandboxInstanceDto>> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        let mut out: Vec<ExternalSandboxInstanceDto> = g
            .instances
            .values()
            .map(|(dto, _)| dto)
            .filter(|i| {
                provider_id.is_none_or(|pid| i.provider_id == pid)
                    && tenant_id.is_none_or(|tid| i.tenant_id.as_deref() == Some(tid))
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        Ok(out)
    }

    async fn get_instance(
        &self,
        provider_id: &str,
        external_sandbox_id: &str,
    ) -> GovernanceResult<Option<(ExternalSandboxInstanceDto, Option<String>)>> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        Ok(g.instances
            .get(&(provider_id.to_string(), external_sandbox_id.to_string()))
            .cloned())
    }

    async fn upsert_instance(
        &self,
        input: UpsertSandboxInstanceInput,
    ) -> GovernanceResult<ExternalSandboxInstanceDto> {
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        if !g.providers.contains_key(&input.provider_id) {
            return Err(GovernanceError::NotFound(format!(
                "provider '{}'",
                input.provider_id
            )));
        }
        let now = now_ms();
        let key = (input.provider_id.clone(), input.external_sandbox_id.clone());
        let prev = g.instances.get(&key);
        let created_at_ms = prev.map(|(i, _)| i.created_at_ms).unwrap_or(now);
        let prev_token = prev.and_then(|(_, t)| t.clone());
        let dto = ExternalSandboxInstanceDto {
            provider_id: input.provider_id,
            external_sandbox_id: input.external_sandbox_id,
            tenant_id: input
                .tenant_id
                .or_else(|| prev.and_then(|(i, _)| i.tenant_id.clone())),
            user_id: input
                .user_id
                .or_else(|| prev.and_then(|(i, _)| i.user_id.clone())),
            session_id: input
                .session_id
                .or_else(|| prev.and_then(|(i, _)| i.session_id.clone())),
            template_id: if input.template_id.is_empty() {
                prev.map(|(i, _)| i.template_id.clone()).unwrap_or_default()
            } else {
                input.template_id
            },
            state: input.state,
            attribution: input.attribution,
            vcpu_millis: input
                .vcpu_millis
                .or_else(|| prev.and_then(|(i, _)| i.vcpu_millis)),
            memory_mb: input
                .memory_mb
                .or_else(|| prev.and_then(|(i, _)| i.memory_mb)),
            created_at_ms,
            last_seen_at_ms: now,
            expires_at_ms: input
                .expires_at_ms
                .or_else(|| prev.and_then(|(i, _)| i.expires_at_ms)),
        };
        let token = input.encrypted_envd_token.or(prev_token);
        g.instances.insert(key, (dto.clone(), token));
        Ok(dto)
    }

    async fn update_instance_state(
        &self,
        provider_id: &str,
        external_sandbox_id: &str,
        state: &str,
        attribution: Option<SandboxAttributionStatus>,
    ) -> GovernanceResult<Option<ExternalSandboxInstanceDto>> {
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        let key = (provider_id.to_string(), external_sandbox_id.to_string());
        if let Some((dto, _)) = g.instances.get_mut(&key) {
            dto.state = state.to_string();
            dto.last_seen_at_ms = now_ms();
            if let Some(attr) = attribution {
                dto.attribution = attr;
            }
            return Ok(Some(dto.clone()));
        }
        Ok(None)
    }

    async fn record_webhook_receipt(
        &self,
        input: RecordWebhookInput,
    ) -> GovernanceResult<WebhookRecordOutcome> {
        let mut g = self
            .state
            .write()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        if !g.providers.contains_key(&input.provider_id) {
            return Err(GovernanceError::NotFound(format!(
                "provider '{}'",
                input.provider_id
            )));
        }
        let dedup_key = (input.provider_id.clone(), input.delivery_id.clone());
        if let Some(existing) = g.receipt_keys.get(&dedup_key) {
            return Ok(WebhookRecordOutcome::Duplicate(existing.clone()));
        }
        let _redacted = redact_audit_json(&input.payload);
        let dto = WebhookReceiptDto {
            receipt_id: format!("whr_{}", Uuid::new_v4().simple()),
            provider_id: input.provider_id,
            delivery_id: input.delivery_id,
            event_type: input.event_type,
            external_resource_id: input.external_resource_id,
            tenant_id: input.tenant_id,
            processed_status: input.processed_status,
            received_at_ms: now_ms(),
        };
        g.receipt_keys.insert(dedup_key, dto.clone());
        g.receipts.push(dto.clone());
        Ok(WebhookRecordOutcome::Recorded(dto))
    }

    async fn list_webhook_receipts(
        &self,
        provider_id: Option<&str>,
        tenant_id: Option<&str>,
        limit: usize,
    ) -> GovernanceResult<Vec<WebhookReceiptDto>> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        let mut out: Vec<WebhookReceiptDto> = g
            .receipts
            .iter()
            .filter(|r| {
                provider_id.is_none_or(|pid| r.provider_id == pid)
                    && tenant_id.is_none_or(|tid| r.tenant_id.as_deref() == Some(tid))
            })
            .cloned()
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.received_at_ms));
        out.truncate(limit.clamp(1, 500));
        Ok(out)
    }

    async fn count_active_sandboxes_all(&self) -> GovernanceResult<u64> {
        let g = self
            .state
            .read()
            .map_err(|_| GovernanceError::Storage("external store lock poisoned".into()))?;
        Ok(g.instances
            .values()
            .filter(|(i, _)| i.state == "running" || i.state == "paused" || i.state == "starting")
            .count() as u64)
    }
}
