//! Host wiring helpers: declarative profile loading, SQLite adapters
//! (schedules, local content-addressed attachments, Vision blob hydrator,
//! full workbench state persistence), live LLM / Ollama / custom endpoint
//! resolution (with encrypted vault persistence), and optional seams (LSP, Neo4j).

use std::sync::Arc;

use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::EpochHeader;
use agistack_core::ports::{CoreError, CoreResult, EmbeddingPort, GraphStore};
use agistack_harness::{
    AttachmentMeta, AttachmentStorePort, AuditEntry, AuditLogService, AuditPersistencePort,
    DeliverableItem, ExecutionMode, ManagedSchedule, PersistedPlanState, PlanDocument, PlanStatus,
    RuntimeProfileConfig, SchedulePersistencePort, SessionGoal, StatePersistencePort, TodoItem,
    WorkflowDefinition, WorkflowRunResult,
};
use agistack_llm::{
    build_surface_model_with_media, find_env_key_for_provider, AutoBroker, HttpEmbeddingClient,
    ImageBlobResolver, LlmProviderConfig, LocalHashEmbedder, ModelTarget, ModelTargetMeta,
    ModelsDevCatalog, ModelsDevModel,
};
use agistack_schedule::ScheduleSpec;
use agistack_storage_graph::Neo4jGraphStore;
use agistack_storage_sqlite::{
    SqliteAttachmentStore, SqliteScheduleStore, SqliteStateStore, StoredAttachment, StoredAuditRow,
    StoredDeliverableRow, StoredGoalRow, StoredPlanRow, StoredScheduleRow, StoredWorkflowRow,
    StoredWorkflowRunRow,
};
use agistack_vault_auth::ApplicationCredentialVault;
use base64::Engine;

use crate::cli::HostProfile;
use crate::mock_model::LocalEchoModel;

const CLOUD_PROFILE_YAML: &str = include_str!("../../../profiles/cloud.yaml");
const DESKTOP_PROFILE_YAML: &str = include_str!("../../../profiles/desktop.yaml");
const HEADLESS_PROFILE_YAML: &str = include_str!("../../../profiles/headless.yaml");

pub type ModelSelection = (String, String, Arc<dyn SurfaceModelPort>, bool);

pub fn load_runtime_profile(profile: HostProfile) -> RuntimeProfileConfig {
    let raw = match profile {
        HostProfile::Cloud => CLOUD_PROFILE_YAML,
        HostProfile::Desktop => DESKTOP_PROFILE_YAML,
        HostProfile::Headless | HostProfile::Acp => HEADLESS_PROFILE_YAML,
    };
    RuntimeProfileConfig::from_yaml_str(raw).unwrap_or_else(|err| {
        tracing::warn!(error = %err, "failed to parse embedded runtime profile; using defaults");
        RuntimeProfileConfig {
            profile: profile.as_str().into(),
            plugins: Vec::new(),
            host: Default::default(),
            storage: Default::default(),
            sandbox: Default::default(),
            auth: Default::default(),
            harness: Default::default(),
        }
    })
}

/// Bridges `SqliteScheduleStore` into `agistack_harness::SchedulePersistencePort`.
pub struct SqliteScheduleAdapter(pub SqliteScheduleStore);

#[derive(serde::Serialize, serde::Deserialize)]
struct PersistedSchedulePayload {
    prompt: String,
    spec: ScheduleSpec,
}

impl SchedulePersistencePort for SqliteScheduleAdapter {
    fn save_schedule(&self, record: &ManagedSchedule) -> CoreResult<()> {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let payload_json = serde_json::to_string(&PersistedSchedulePayload {
            prompt: record.prompt.clone(),
            spec: record.spec.clone(),
        })
        .map_err(|e| CoreError::Storage(format!("serialize schedule payload: {e}")))?;
        self.0.upsert(&StoredScheduleRow {
            id: record.id.clone(),
            scope_id: record.scope_id.clone(),
            title: record.title.clone(),
            kind: record.spec.kind_name().to_string(),
            payload_json,
            next_fire_at_ms: record.next_fire_at_ms,
            active: record.active,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        })
    }

    fn load_schedules(&self) -> CoreResult<Vec<ManagedSchedule>> {
        let rows = self.0.list_all()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(decoded) = serde_json::from_str::<PersistedSchedulePayload>(&row.payload_json)
            {
                out.push(ManagedSchedule {
                    id: row.id,
                    scope_id: row.scope_id,
                    title: row.title,
                    prompt: decoded.prompt,
                    spec: decoded.spec,
                    next_fire_at_ms: row.next_fire_at_ms,
                    active: row.active,
                });
            }
        }
        Ok(out)
    }

    fn cancel_schedule(&self, id: &str, now_ms: i64) -> CoreResult<bool> {
        self.0.cancel(id, now_ms)
    }

    fn update_schedule_fire(
        &self,
        id: &str,
        next_fire_at_ms: Option<i64>,
        active: bool,
        now_ms: i64,
    ) -> CoreResult<()> {
        self.0.update_next_fire(id, next_fire_at_ms, active, now_ms)
    }
}

/// Bridges local content-addressed `SqliteAttachmentStore` into `AttachmentStorePort`
/// (strictly local `data_dir/blobs/<sha256>` + SQLite metadata, zero S3/MinIO).
#[derive(Clone)]
pub struct SqliteAttachmentAdapter(pub SqliteAttachmentStore);

fn to_attachment_meta(a: StoredAttachment) -> AttachmentMeta {
    AttachmentMeta {
        id: a.id,
        session_id: a.session_id,
        filename: a.filename,
        mime_type: a.mime_type,
        byte_size: a.byte_size,
        sha256: a.sha256,
        created_at_ms: a.created_at_ms,
    }
}

impl AttachmentStorePort for SqliteAttachmentAdapter {
    fn save_bytes(
        &self,
        session_id: &str,
        filename: &str,
        mime_type: &str,
        bytes: &[u8],
    ) -> CoreResult<AttachmentMeta> {
        self.0
            .save_bytes(
                session_id,
                filename,
                mime_type,
                bytes,
                chrono::Utc::now().timestamp_millis(),
            )
            .map(to_attachment_meta)
    }

    fn get_meta(&self, id: &str) -> CoreResult<Option<AttachmentMeta>> {
        Ok(self.0.get_meta(id)?.map(to_attachment_meta))
    }

    fn read_bytes(&self, id: &str) -> CoreResult<Option<(AttachmentMeta, Vec<u8>)>> {
        Ok(self
            .0
            .read_bytes(id)?
            .map(|(m, b)| (to_attachment_meta(m), b)))
    }

    fn list_for_session(&self, session_id: &str) -> CoreResult<Vec<AttachmentMeta>> {
        Ok(self
            .0
            .list_for_session(session_id)?
            .into_iter()
            .map(to_attachment_meta)
            .collect())
    }

    fn exists_for_session(&self, session_id: &str, media_id: &str) -> CoreResult<bool> {
        self.0.exists_for_session(session_id, media_id)
    }
}

/// Hydrates local `data_dir/blobs/<sha256>` attachments into real Base64 data for
/// multimodal Vision LLM providers (OpenAI, Anthropic, Gemini, Ollama).
impl ImageBlobResolver for SqliteAttachmentAdapter {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        let Some((meta, bytes)) = self.0.read_bytes(media_id)? else {
            return Ok(None);
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(Some((meta.mime_type, encoded)))
    }
}

/// Bridges `SqliteStateStore` into `agistack_harness::StatePersistencePort`
/// so Plans, Todos, Deliverables, Goals, and Workflows survive restarts cleanly.
pub struct SqliteStateAdapter(pub SqliteStateStore);

impl SqliteStateAdapter {
    fn plan_row(state: &PersistedPlanState) -> StoredPlanRow {
        let (version, title, content_markdown, status) = match &state.plan {
            Some(doc) => (
                doc.version,
                Some(doc.title.clone()),
                Some(doc.content_markdown.clone()),
                Some(doc.status.as_str().to_string()),
            ),
            None => (0, None, None, None),
        };
        StoredPlanRow {
            session_id: state.session_id.clone(),
            mode: state.mode.as_str().to_string(),
            version,
            title,
            content_markdown,
            status,
            updated_at_ms: state.updated_at_ms,
        }
    }

    fn deliverable_row(item: &DeliverableItem) -> StoredDeliverableRow {
        StoredDeliverableRow {
            id: item.id.clone(),
            session_id: item.session_id.clone(),
            title: item.title.clone(),
            kind: item.kind.clone(),
            content: item.content.clone(),
            path: item.path.clone(),
            created_at_ms: item.created_at_ms,
        }
    }
}

impl StatePersistencePort for SqliteStateAdapter {
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()> {
        self.0.save_plan(&Self::plan_row(state))
    }

    fn save_plan_state_for_tenant(
        &self,
        state: &PersistedPlanState,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.0
            .save_plan_for_tenant(&Self::plan_row(state), expected_tenant)
    }

    fn delete_plan_state(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_plan(session_id)
    }

    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
        let rows = self.0.load_plans()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let mode = ExecutionMode::parse(&row.mode).unwrap_or(ExecutionMode::Execute);
            let plan = match (row.title, row.content_markdown, row.status) {
                (Some(title), Some(content_markdown), Some(status_raw)) => {
                    let status = match status_raw.as_str() {
                        "pending_approval" => PlanStatus::PendingApproval,
                        "approved" => PlanStatus::Approved,
                        "rejected" => PlanStatus::Rejected,
                        _ => PlanStatus::Draft,
                    };
                    Some(PlanDocument {
                        session_id: row.session_id.clone(),
                        version: row.version.max(1),
                        title,
                        content_markdown,
                        status,
                        updated_at_ms: row.updated_at_ms,
                    })
                }
                _ => None,
            };
            out.push(PersistedPlanState {
                session_id: row.session_id,
                mode,
                plan,
                updated_at_ms: row.updated_at_ms,
            });
        }
        Ok(out)
    }

    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()> {
        let json = serde_json::to_string(items)
            .map_err(|e| CoreError::Storage(format!("serialize todos: {e}")))?;
        self.0
            .save_todos(session_id, &json, chrono::Utc::now().timestamp_millis())
    }

    fn save_todos_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        items: &[TodoItem],
    ) -> CoreResult<bool> {
        let json = serde_json::to_string(items)
            .map_err(|e| CoreError::Storage(format!("serialize todos: {e}")))?;
        self.0.save_todos_for_tenant(
            session_id,
            expected_tenant,
            &json,
            chrono::Utc::now().timestamp_millis(),
        )
    }

    fn delete_todos(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_todos(session_id)
    }

    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
        let rows = self.0.load_todos()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(items) = serde_json::from_str::<Vec<TodoItem>>(&row.items_json) {
                out.push((row.session_id, items));
            }
        }
        Ok(out)
    }

    fn save_deliverable(&self, item: &DeliverableItem) -> CoreResult<()> {
        self.0.insert_deliverable(&Self::deliverable_row(item))
    }

    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableItem,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        self.0
            .insert_deliverable_for_tenant(&Self::deliverable_row(item), expected_tenant)
    }

    fn delete_deliverables(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_deliverables(session_id)
    }

    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>> {
        Ok(self
            .0
            .load_deliverables()?
            .into_iter()
            .map(|r| DeliverableItem {
                id: r.id,
                session_id: r.session_id,
                title: r.title,
                kind: r.kind,
                content: r.content,
                path: r.path,
                created_at_ms: r.created_at_ms,
            })
            .collect())
    }

    fn save_goal(&self, session_id: &str, goal: &SessionGoal) -> CoreResult<()> {
        let criteria_json = serde_json::to_string(&goal.acceptance_criteria)
            .map_err(|e| CoreError::Storage(format!("serialize goal criteria: {e}")))?;
        self.0.save_goal(&StoredGoalRow {
            session_id: session_id.to_string(),
            title: goal.title.clone(),
            criteria_json,
            updated_at_ms: goal.updated_at_ms,
        })
    }

    fn save_goal_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        goal: &SessionGoal,
    ) -> CoreResult<bool> {
        let criteria_json = serde_json::to_string(&goal.acceptance_criteria)
            .map_err(|e| CoreError::Storage(format!("serialize goal criteria: {e}")))?;
        self.0.save_goal_for_tenant(
            &StoredGoalRow {
                session_id: session_id.to_string(),
                title: goal.title.clone(),
                criteria_json,
                updated_at_ms: goal.updated_at_ms,
            },
            expected_tenant,
        )
    }

    fn delete_goal(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_goal(session_id)
    }

    fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>> {
        let rows = self.0.load_goals()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let criteria =
                serde_json::from_str::<Vec<String>>(&row.criteria_json).unwrap_or_default();
            out.push((
                row.session_id,
                SessionGoal {
                    title: row.title,
                    acceptance_criteria: criteria,
                    updated_at_ms: row.updated_at_ms,
                },
            ));
        }
        Ok(out)
    }

    fn save_workflow(&self, def: &WorkflowDefinition) -> CoreResult<()> {
        let steps_json = serde_json::to_string(&def.steps)
            .map_err(|e| CoreError::Storage(format!("serialize workflow steps: {e}")))?;
        self.0.save_workflow(&StoredWorkflowRow {
            id: def.id.clone(),
            name: def.name.clone(),
            description: def.description.clone(),
            steps_json,
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        })
    }

    fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>> {
        let rows = self.0.load_workflows()?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(steps) = serde_json::from_str(&row.steps_json) {
                out.push(WorkflowDefinition {
                    id: row.id,
                    name: row.name,
                    description: row.description,
                    steps,
                });
            }
        }
        Ok(out)
    }

    fn save_workflow_run(&self, run: &WorkflowRunResult, created_at_ms: i64) -> CoreResult<()> {
        let steps_json = serde_json::to_string(&run.steps)
            .map_err(|e| CoreError::Storage(format!("serialize workflow run: {e}")))?;
        self.0.insert_workflow_run(&StoredWorkflowRunRow {
            run_id: run.run_id.clone(),
            workflow_id: run.workflow_id.clone(),
            session_id: run.session_id.clone(),
            status: run.status.clone(),
            steps_json,
            created_at_ms,
        })
    }

    fn load_workflow_runs(&self, limit: usize) -> CoreResult<Vec<WorkflowRunResult>> {
        let rows = self.0.load_workflow_runs(limit)?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            if let Ok(steps) = serde_json::from_str(&row.steps_json) {
                out.push(WorkflowRunResult {
                    run_id: row.run_id,
                    workflow_id: row.workflow_id,
                    session_id: row.session_id,
                    status: row.status,
                    steps,
                });
            }
        }
        Ok(out)
    }
}

pub const PRIORITY_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "deepseek",
    "google",
    "openrouter",
    "moonshotai",
    "zhipuai",
    "alibaba",
    "minimax",
    "groq",
    "xai",
    "mistral",
    "togetherai",
    "fireworks-ai",
    "siliconflow",
    "cerebras",
    "deepinfra",
    "perplexity",
    "cohere",
    "volcengine",
];

pub fn vault_key_for_provider(provider_id: &str) -> String {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    format!("provider:{canonical}:api_key")
}

/// Resolve a provider's API key from encrypted `ApplicationCredentialVault` first,
/// falling back to any environment variable declared in the provider's `models.dev` `env` list.
/// Returns `(api_key, key_source, matched_env_var)` where `key_source` is `"vault"` or `"env"`.
pub fn resolve_provider_api_key(
    provider_id: &str,
    catalog: &ModelsDevCatalog,
    vault: Option<&ApplicationCredentialVault>,
) -> Option<(String, &'static str, Option<String>)> {
    let canonical = ModelsDevCatalog::canonical_provider_id(provider_id);
    if let Some(v) = vault {
        if let Ok(Some(key)) = v.get(&format!("provider:{canonical}:api_key")) {
            if !key.trim().is_empty() {
                return Some((key, "vault", None));
            }
        }
        // Backwards compatibility with pre-models.dev `provider:gemini:api_key` vault entries.
        if canonical == "google" {
            if let Ok(Some(key)) = v.get("provider:gemini:api_key") {
                if !key.trim().is_empty() {
                    return Some((key, "vault", None));
                }
            }
        }
    }

    if let Some(prov) = catalog.provider(&canonical) {
        if let Some((env_name, val)) = find_env_key_for_provider(prov) {
            return Some((val, "env", Some(env_name)));
        }
    }

    if canonical == "openai_compatible" {
        if let Ok(val) = std::env::var("OPENAI_COMPATIBLE_API_KEY") {
            if !val.trim().is_empty() {
                return Some((val, "env", Some("OPENAI_COMPATIBLE_API_KEY".into())));
            }
        }
    }

    None
}

/// List every runtime-supported `models.dev` provider that currently has a valid API key
/// in either `ApplicationCredentialVault` or process environment variables.
pub fn list_configured_providers(
    catalog: &ModelsDevCatalog,
    vault: Option<&ApplicationCredentialVault>,
) -> Vec<String> {
    let mut configured = Vec::new();
    for id in ordered_catalog_provider_ids(catalog) {
        if let Some(prov) = catalog.provider(&id) {
            if prov.is_runtime_supported()
                && resolve_provider_api_key(&prov.id, catalog, vault).is_some()
            {
                configured.push(prov.id.clone());
            }
        }
    }
    configured
}

pub fn ordered_catalog_provider_ids(catalog: &ModelsDevCatalog) -> Vec<String> {
    let mut out = Vec::with_capacity(catalog.providers.len());
    for &pid in PRIORITY_PROVIDERS {
        if catalog.providers.contains_key(pid) {
            out.push(pid.to_string());
        }
    }
    for pid in catalog.providers.keys() {
        if !PRIORITY_PROVIDERS.contains(&pid.as_str()) {
            out.push(pid.clone());
        }
    }
    out
}

pub fn resolve_initial_model_with_catalog(
    vault: Option<&ApplicationCredentialVault>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    catalog: &ModelsDevCatalog,
) -> ModelSelection {
    let explicit_provider = std::env::var("LLM_PROVIDER").ok();
    let explicit_model = std::env::var("LLM_MODEL").ok();
    let explicit_base_url = std::env::var("LLM_BASE_URL").ok();

    if let Some(provider) = explicit_provider.as_deref() {
        if let Ok(sel) = build_model_from_settings_with_catalog(
            provider,
            explicit_model.as_deref().unwrap_or(""),
            explicit_base_url.as_deref(),
            None,
            ModelBuildContext {
                vault,
                image_resolver: image_resolver.clone(),
                audit_log: None,
                catalog,
            },
        ) {
            return sel;
        }
    }

    for pid in ordered_catalog_provider_ids(catalog) {
        let Some(prov) = catalog.provider(&pid) else {
            continue;
        };
        if !prov.is_runtime_supported() || prov.needs_base_url() {
            continue;
        }
        if let Some((key, _, _)) = resolve_provider_api_key(&prov.id, catalog, vault) {
            if let Ok(resolved) = prov.build_provider_config(
                key,
                explicit_model.as_deref(),
                explicit_base_url.as_deref(),
            ) {
                if let Ok(port) =
                    build_surface_model_with_media(resolved.config, image_resolver.clone())
                {
                    return (resolved.provider_id, resolved.model_id, port, true);
                }
            }
        }
    }

    (
        "local".into(),
        "echo".into(),
        Arc::new(LocalEchoModel),
        false,
    )
}

/// Resolve concrete `LlmProviderConfig` + metadata for any `models.dev` provider,
/// Ollama, or custom OpenAI-compatible gateway without mutating the vault.
///
/// Defense-in-depth: when a caller supplies a custom `base_url_override` that differs
/// from the provider's canonical default endpoint without explicitly supplying an
/// `api_key`, stored host vault/env secrets are NEVER auto-injected onto the custom URL.
pub fn resolve_provider_config_for_probe(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    vault: Option<&ApplicationCredentialVault>,
    catalog: &ModelsDevCatalog,
) -> Result<(LlmProviderConfig, String, String, Option<ModelsDevModel>), String> {
    resolve_provider_config_inner(
        provider,
        model_override,
        base_url_override,
        supplied_api_key,
        vault,
        catalog,
        false,
    )
}

fn resolve_provider_config_inner(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    vault: Option<&ApplicationCredentialVault>,
    catalog: &ModelsDevCatalog,
    allow_stored_key_on_custom_base: bool,
) -> Result<(LlmProviderConfig, String, String, Option<ModelsDevModel>), String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let fresh_key = supplied_api_key
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "[REDACTED]");
    let model_opt = (!model_override.trim().is_empty()).then_some(model_override.trim());
    let custom_base = base_url_override.map(str::trim).filter(|s| !s.is_empty());

    match provider_norm.as_str() {
        "ollama" => {
            let model = model_opt.unwrap_or("llama3.2").to_string();
            let cfg = LlmProviderConfig::ollama(base_url_override, &model);
            Ok((cfg, "ollama".into(), model, None))
        }
        "openai_compatible" => {
            let base = custom_base
                .ok_or_else(|| "openai_compatible provider requires base_url".to_string())?;
            let key = fresh_key
                .map(str::to_string)
                .or_else(|| {
                    allow_stored_key_on_custom_base
                        .then(|| {
                            resolve_provider_api_key("openai_compatible", catalog, vault)
                                .map(|(k, _, _)| k)
                        })
                        .flatten()
                })
                .unwrap_or_default();
            let model = model_opt.unwrap_or("default").to_string();
            let cfg = LlmProviderConfig::openai_compatible(base, key, &model);
            Ok((cfg, "openai_compatible".into(), model, None))
        }
        _ => {
            let prov = catalog
                .provider(&provider_norm)
                .ok_or_else(|| format!("unsupported provider '{provider_norm}'"))?;
            let custom_base_differs = match custom_base {
                Some(raw) => {
                    let model_id = model_opt
                        .map(str::to_string)
                        .or_else(|| prov.default_model_id());
                    let model_meta = model_id.as_deref().and_then(|id| prov.models.get(id));
                    match (
                        prov.resolve_endpoint(model_meta, None).ok(),
                        prov.resolve_endpoint(model_meta, Some(raw)).ok(),
                    ) {
                        (Some(canon), Some(ovr)) => {
                            !canon.base_url.eq_ignore_ascii_case(&ovr.base_url)
                        }
                        _ => true,
                    }
                }
                None => false,
            };
            let allow_stored = allow_stored_key_on_custom_base || !custom_base_differs;
            let key = fresh_key
                .map(str::to_string)
                .or_else(|| {
                    allow_stored
                        .then(|| {
                            resolve_provider_api_key(&prov.id, catalog, vault).map(|(k, _, _)| k)
                        })
                        .flatten()
                })
                .unwrap_or_default();
            let resolved = prov.build_provider_config(key, model_opt, base_url_override)?;
            Ok((
                resolved.config,
                resolved.provider_id,
                resolved.model_id,
                resolved.model_meta,
            ))
        }
    }
}

/// Runtime dependencies used when resolving and constructing a `SurfaceModelPort`.
pub struct ModelBuildContext<'a> {
    pub vault: Option<&'a ApplicationCredentialVault>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub audit_log: Option<AuditLogService>,
    pub catalog: &'a ModelsDevCatalog,
}

/// Build or hot-swap a concrete `SurfaceModelPort` from live UI settings backed by
/// the live/cached `models.dev` catalog (supporting any `models.dev` provider with
/// API-key-only setup, local Ollama, custom `openai_compatible`, AutoBroker, and local echo).
pub fn build_model_from_settings_with_catalog(
    provider: &str,
    model_override: &str,
    base_url_override: Option<&str>,
    supplied_api_key: Option<&str>,
    ctx: ModelBuildContext<'_>,
) -> Result<ModelSelection, String> {
    let provider_norm = provider.trim().to_ascii_lowercase();
    let fresh_key = supplied_api_key
        .map(str::trim)
        .filter(|k| !k.is_empty() && *k != "[REDACTED]");

    if let (Some(v), Some(key)) = (ctx.vault, fresh_key) {
        if !matches!(provider_norm.as_str(), "" | "local" | "ollama" | "auto") {
            let _ = v.put(&vault_key_for_provider(&provider_norm), key);
        }
    }

    match provider_norm.as_str() {
        "local" => Ok((
            "local".into(),
            "echo".into(),
            Arc::new(LocalEchoModel),
            false,
        )),
        "auto" => build_auto_broker_with_catalog(
            ctx.vault,
            ctx.image_resolver,
            ctx.audit_log,
            ctx.catalog,
        ),
        _ => {
            let (cfg, prov_id, model_id, _) = resolve_provider_config_inner(
                &provider_norm,
                model_override,
                base_url_override,
                fresh_key,
                ctx.vault,
                ctx.catalog,
                true,
            )?;
            let port = build_surface_model_with_media(cfg, ctx.image_resolver)
                .map_err(|e| e.to_string())?;
            Ok((prov_id, model_id, port, true))
        }
    }
}

fn build_auto_broker_with_catalog(
    vault: Option<&ApplicationCredentialVault>,
    image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    audit_log: Option<AuditLogService>,
    catalog: &ModelsDevCatalog,
) -> Result<ModelSelection, String> {
    let mut targets = Vec::new();
    for pid in ordered_catalog_provider_ids(catalog) {
        let Some(prov) = catalog.provider(&pid) else {
            continue;
        };
        if !prov.is_runtime_supported() || prov.needs_base_url() {
            continue;
        }
        let Some((key, _, _)) = resolve_provider_api_key(&prov.id, catalog, vault) else {
            continue;
        };
        let Ok(resolved) = prov.build_provider_config(key, None, None) else {
            continue;
        };
        let supports_vision = resolved
            .model_meta
            .as_ref()
            .is_some_and(ModelsDevModel::supports_vision);
        let supports_tools = resolved
            .model_meta
            .as_ref()
            .map(|m| m.tool_call)
            .unwrap_or(true);
        let max_context_tokens = resolved
            .model_meta
            .as_ref()
            .map(ModelsDevModel::context_limit)
            .filter(|&c| c > 0)
            .unwrap_or(128_000);
        let description = resolved
            .model_meta
            .as_ref()
            .and_then(|m| m.description.clone())
            .unwrap_or_else(|| format!("{} {}", resolved.provider_name, resolved.model_name));

        if let Ok(port) = build_surface_model_with_media(resolved.config, image_resolver.clone()) {
            targets.push(ModelTarget {
                meta: ModelTargetMeta {
                    id: format!("{}:{}", resolved.provider_id, resolved.model_id),
                    provider: resolved.provider_id,
                    model: resolved.model_id,
                    description,
                    supports_vision,
                    supports_tools,
                    max_context_tokens,
                },
                port,
            });
        }
    }
    if targets.is_empty() {
        return Err("auto broker requires at least one configured LLM provider key".into());
    }
    let default_id = targets[0].meta.id.clone();
    let router_port = Arc::clone(&targets[0].port);
    let router_header = EpochHeader {
        provider: targets[0].meta.provider.clone(),
        model: targets[0].meta.model.clone(),
        reasoning_effort: None,
        max_tokens: Some(256),
        tool_names: vec!["route_request".into()],
    };
    let mut broker = AutoBroker::new(targets, default_id)
        .map_err(|e| e.to_string())?
        .with_router_agent(router_port, router_header);
    if let Some(audit) = audit_log {
        broker = broker.with_audit_hook(Arc::new(move |rec| {
            audit.record_routing(
                &rec.chosen_target_id,
                &rec.rationale,
                rec.delegated_to_router_agent,
                rec.latency_ms,
            );
        }));
    }
    Ok(("auto".into(), "auto-broker".into(), Arc::new(broker), true))
}

/// Bridges `SqliteStateStore::insert_audit_event/load_audit_events` into
/// `agistack_harness::AuditPersistencePort`.
pub struct SqliteAuditAdapter(pub SqliteStateStore);

impl AuditPersistencePort for SqliteAuditAdapter {
    fn save_audit_entry(&self, entry: &AuditEntry) -> CoreResult<()> {
        self.0.insert_audit_event(&StoredAuditRow {
            id: entry.id.clone(),
            kind: entry.kind.clone(),
            session_id: entry.session_id.clone(),
            agent_id: entry.agent_id.clone(),
            tool_name: entry.tool_name.clone(),
            verdict: entry.verdict.clone(),
            rationale: entry.rationale.clone(),
            latency_ms: entry.latency_ms,
            payload_json: entry.payload.to_string(),
            created_at_ms: entry.created_at_ms,
        })
    }

    fn load_audit_entries(&self, limit: usize) -> CoreResult<Vec<AuditEntry>> {
        let rows = self.0.load_audit_events(None, None, limit)?;
        Ok(rows
            .into_iter()
            .map(|r| AuditEntry {
                id: r.id,
                kind: r.kind,
                session_id: r.session_id,
                agent_id: r.agent_id,
                tool_name: r.tool_name,
                verdict: r.verdict,
                rationale: r.rationale,
                latency_ms: r.latency_ms,
                payload: serde_json::from_str(&r.payload_json)
                    .unwrap_or_else(|_| serde_json::json!({})),
                created_at_ms: r.created_at_ms,
            })
            .collect())
    }
}

/// Construct the local-first `EmbeddingPort`: uses Ollama/OpenAI HTTP embeddings
/// when `AGISTACK_EMBED_URL` or `OLLAMA_EMBED_MODEL` is configured (falling back
/// seamlessly to `LocalHashEmbedder`), or pure offline `LocalHashEmbedder` by default.
pub fn build_local_embedder() -> Arc<dyn EmbeddingPort> {
    let local: Arc<dyn EmbeddingPort> = Arc::new(LocalHashEmbedder::default());
    if let Ok(model) = std::env::var("OLLAMA_EMBED_MODEL") {
        if !model.trim().is_empty() {
            let base = std::env::var("OLLAMA_BASE_URL").ok();
            if let Ok(client) = HttpEmbeddingClient::ollama(base.as_deref(), model) {
                return Arc::new(client.with_fallback(local));
            }
        }
    }
    if let Ok(url) = std::env::var("AGISTACK_EMBED_URL") {
        if !url.trim().is_empty() {
            let key = std::env::var("AGISTACK_EMBED_API_KEY")
                .or_else(|_| std::env::var("OPENAI_API_KEY"))
                .unwrap_or_default();
            let model = std::env::var("AGISTACK_EMBED_MODEL")
                .unwrap_or_else(|_| "text-embedding-3-small".into());
            if let Ok(client) = HttpEmbeddingClient::openai_compatible(url, key, model) {
                return Arc::new(client.with_fallback(local));
            }
        }
    }
    local
}

pub async fn maybe_connect_neo4j() -> Option<Arc<dyn GraphStore>> {
    let uri = std::env::var("NEO4J_URI")
        .ok()
        .filter(|s| !s.trim().is_empty())?;
    let user = std::env::var("NEO4J_USER").unwrap_or_else(|_| "neo4j".into());
    let password = std::env::var("NEO4J_PASSWORD").unwrap_or_default();
    match agistack_storage_graph::connect(&uri, &user, &password).await {
        Ok(graph) => {
            tracing::info!(uri = %uri, "connected Neo4j knowledge graph seam");
            Some(Arc::new(Neo4jGraphStore::new(graph)) as Arc<dyn GraphStore>)
        }
        Err(err) => {
            tracing::warn!(uri = %uri, error = %err, "Neo4j connection failed; falling back to SQLite graph");
            None
        }
    }
}
