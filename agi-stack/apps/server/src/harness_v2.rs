//! Cloud Rust Server V2 Agent Harness (ADR-0013..0018).
//!
//! Composes the portable Rust agent core inside `agistack-server`:
//! - Authorized-scope persistence: `PgSessionSurfaceStore` when Postgres is
//!   attached, or tenant/project/account-partitioned `InMemorySessionPersistence`.
//! - Authorized-scope spill storage (`PgSpillStore` / `InMemorySpillStorage`)
//!   wired with `SessionSpillTools` (`spill_read` / `spill_grep`).
//! - Real `WasmtimePtcRuntime` (`quickjs-ng-ptc.wasm`) exposed as `run_code`.
//! - Two-stage `CompactionSeam` + `CompactionLoopHook`.
//! - Incremental `SessionProjectionRegistry` watermark cache per scope.
//! - `ws_compat` projection into `EventStream` (`agent:events:{conversation_id}`).

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use agistack_adapters_mem::spill_store::InMemorySpillStorage;
use agistack_adapters_mem::{InMemorySessionPersistence, SystemClock};
use agistack_adapters_postgres::{PgPool, PgSessionSurfaceStore, PgSpillStore};
use agistack_adapters_wasmtime::WasmtimePtcRuntime;
use agistack_core::agent::events::{AgentEventType, EventEnvelope};
use agistack_core::agent::loop_driver::{AgentLoopDriver, LoopTurnResult, SurfaceModelPort};
use agistack_core::agent::projections::{
    enqueue_session_input, SessionProjectionRegistry, SessionProjectionsSnapshot,
};
use agistack_core::agent::session::{
    ContentBlock, EpochHeader, InboxTarget, MessageSource, QueuedInput, SessionLog,
    SessionPersistencePort,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline, ToolStep};
use agistack_core::agent::{
    project_session_event_to_ws_envelopes, record_ptc_dispatches, CharEstimateTokenMeter,
    CompactionLoopHook, CompactionPolicy, CompactionSeam, CostBudget,
    ExtractiveCompactionSummarizer, SyncedSessionJournal,
};
use agistack_core::ports::{Clock, CoreError, CoreResult, LlmPort, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use serde::Serialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::agent_ws;
use crate::harness_v2_runtime::{
    collect_tool_definitions, content_blocks_to_string, LlmPortSurfaceAdapter,
    ServerCompositeToolHost, ServerLoopHook, ServerToolPresenter,
};
use crate::AppState;

pub(crate) use crate::harness_v2_runtime::RUN_CODE_TOOL_NAME;

const DEFAULT_SPILL_SCOPE_BYTES: usize = 32 * 1024 * 1024;
const CUTOVER_ENV_VAR: &str = "AGISTACK_SERVER_HARNESS_V2";

/// Host-verified multi-tenant scope required for every V2 harness operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AuthorizedHarnessScope {
    pub(crate) tenant_id: String,
    pub(crate) project_id: String,
    pub(crate) account_id: String,
}

impl AuthorizedHarnessScope {
    pub(crate) fn new(
        tenant_id: impl Into<String>,
        project_id: impl Into<String>,
        account_id: impl Into<String>,
    ) -> CoreResult<Self> {
        let scope = Self {
            tenant_id: tenant_id.into(),
            project_id: project_id.into(),
            account_id: account_id.into(),
        };
        for field in [&scope.tenant_id, &scope.project_id, &scope.account_id] {
            if field.trim().is_empty() {
                return Err(CoreError::Storage(
                    "authorized harness scope requires tenant_id, project_id, and account_id"
                        .into(),
                ));
            }
        }
        Ok(scope)
    }

    fn cache_key(&self, session_id: &str) -> String {
        format!(
            "{}\x1f{}\x1f{}\x1f{}",
            self.tenant_id, self.project_id, self.account_id, session_id
        )
    }
}

/// Deterministic tenant cutover gate for `/api/v1/agent/ws` `SendMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HarnessV2CutoverConfig {
    Disabled,
    AllTenants,
    TenantAllowlist(BTreeSet<String>),
}

impl HarnessV2CutoverConfig {
    pub(crate) fn from_env() -> Self {
        let raw = std::env::var(CUTOVER_ENV_VAR).ok();
        Self::from_raw(raw.as_deref())
    }

    pub(crate) fn from_raw(raw: Option<&str>) -> Self {
        let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Disabled;
        };
        match trimmed.to_ascii_lowercase().as_str() {
            "0" | "false" | "off" | "disabled" => Self::Disabled,
            "1" | "true" | "all" | "*" | "enabled" => Self::AllTenants,
            _ => {
                let tenants: BTreeSet<String> = trimmed
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if tenants.is_empty() {
                    Self::Disabled
                } else {
                    Self::TenantAllowlist(tenants)
                }
            }
        }
    }

    pub(crate) fn is_enabled_for_tenant(&self, tenant_id: &str) -> bool {
        match self {
            Self::Disabled => false,
            Self::AllTenants => true,
            Self::TenantAllowlist(set) => set.contains(tenant_id),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ServerTurnResult {
    pub(crate) turn: u32,
    pub(crate) steps_executed: u32,
    pub(crate) reason: agistack_core::TurnEndReason,
    pub(crate) final_text: Option<String>,
    pub(crate) projection: SessionProjectionsSnapshot,
}

/// Cloud Server V2 Agent Harness wired into [`AppState`].
pub(crate) struct ServerHarnessV2 {
    pool: Option<PgPool>,
    llm: Arc<dyn LlmPort>,
    base_tools: Arc<dyn ToolHost>,
    cutover: HarnessV2CutoverConfig,
    compaction_policy: CompactionPolicy,
    mem_persistence: Mutex<HashMap<AuthorizedHarnessScope, Arc<InMemorySessionPersistence>>>,
    mem_spill: InMemorySpillStorage,
    projections: Mutex<HashMap<String, SessionProjectionRegistry>>,
    ptc_runtime: WasmtimePtcRuntime,
    clock: Arc<SystemClock>,
}

impl ServerHarnessV2 {
    pub(crate) fn new(
        pool: Option<PgPool>,
        llm: Arc<dyn LlmPort>,
        base_tools: Arc<dyn ToolHost>,
        cutover: HarnessV2CutoverConfig,
    ) -> Self {
        Self {
            pool,
            llm,
            base_tools,
            cutover,
            compaction_policy: CompactionPolicy::default(),
            mem_persistence: Mutex::new(HashMap::new()),
            mem_spill: InMemorySpillStorage::default(),
            projections: Mutex::new(HashMap::new()),
            ptc_runtime: WasmtimePtcRuntime::new(),
            clock: Arc::new(SystemClock),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(llm: Arc<dyn LlmPort>, base_tools: Arc<dyn ToolHost>) -> Arc<Self> {
        Arc::new(Self::new(
            None,
            llm,
            base_tools,
            HarnessV2CutoverConfig::Disabled,
        ))
    }

    #[cfg(test)]
    pub(crate) fn with_compaction_policy(mut self, policy: CompactionPolicy) -> Self {
        self.compaction_policy = policy;
        self
    }

    pub(crate) fn is_enabled_for_tenant(&self, tenant_id: &str) -> bool {
        self.cutover.is_enabled_for_tenant(tenant_id)
    }

    fn persistence_for_scope(
        &self,
        scope: &AuthorizedHarnessScope,
    ) -> CoreResult<Arc<dyn SessionPersistencePort>> {
        if let Some(pool) = &self.pool {
            let pg = PgSessionSurfaceStore::for_authorized_scope(
                pool.clone(),
                &scope.tenant_id,
                &scope.project_id,
                &scope.account_id,
            )?;
            return Ok(Arc::new(pg));
        }
        let mut guard = self.mem_persistence.lock().map_err(|_| {
            CoreError::Storage("in-memory session persistence lock poisoned".into())
        })?;
        let store = guard
            .entry(scope.clone())
            .or_insert_with(|| Arc::new(InMemorySessionPersistence::new()));
        Ok(Arc::clone(store) as Arc<dyn SessionPersistencePort>)
    }

    fn spill_for_scope(&self, scope: &AuthorizedHarnessScope) -> Option<Arc<dyn SpillStorePort>> {
        if let Some(pool) = &self.pool {
            return PgSpillStore::for_authorized_scope(
                pool.clone(),
                &scope.tenant_id,
                &scope.project_id,
                &scope.account_id,
                DEFAULT_SPILL_SCOPE_BYTES,
            )
            .ok()
            .map(|s| Arc::new(s) as Arc<dyn SpillStorePort>);
        }
        self.mem_spill
            .for_authorized_scope(&scope.tenant_id, &scope.project_id, &scope.account_id)
            .ok()
            .map(|s| Arc::new(s) as Arc<dyn SpillStorePort>)
    }

    fn project_and_cache(
        &self,
        scope: &AuthorizedHarnessScope,
        session: &SessionLog,
    ) -> CoreResult<SessionProjectionsSnapshot> {
        let mut guard = self
            .projections
            .lock()
            .map_err(|_| CoreError::Storage("projection registry lock poisoned".into()))?;
        let registry = guard
            .entry(scope.cache_key(session.id()))
            .or_insert_with(SessionProjectionRegistry::new);
        registry.snapshot(session)
    }

    pub(crate) async fn load_projection(
        &self,
        scope: &AuthorizedHarnessScope,
        session_id: &str,
    ) -> CoreResult<SessionProjectionsSnapshot> {
        let persistence = self.persistence_for_scope(scope)?;
        let events = persistence.load_events(session_id).await?;
        let log = SessionLog::from_events(session_id, events, 0)?;
        self.project_and_cache(scope, &log)
    }

    pub(crate) async fn run_turn(
        &self,
        scope: &AuthorizedHarnessScope,
        session_id: &str,
        user_message: &str,
        message_id: Option<&str>,
        header: EpochHeader,
        budget: CostBudget,
    ) -> CoreResult<(ServerTurnResult, Vec<EventEnvelope>)> {
        let tool_defs = collect_tool_definitions(self.base_tools.as_ref());
        let adapter = LlmPortSurfaceAdapter::new(Arc::clone(&self.llm), tool_defs);
        self.run_turn_with_model(
            scope,
            session_id,
            user_message,
            message_id,
            &adapter,
            Arc::clone(&self.base_tools),
            header,
            budget,
            SpillPolicyConfig::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn run_turn_with_model(
        &self,
        scope: &AuthorizedHarnessScope,
        session_id: &str,
        user_message: &str,
        message_id: Option<&str>,
        model: &dyn SurfaceModelPort,
        base_tools: Arc<dyn ToolHost>,
        header: EpochHeader,
        budget: CostBudget,
        spill_policy: SpillPolicyConfig,
    ) -> CoreResult<(ServerTurnResult, Vec<EventEnvelope>)> {
        let persistence = self.persistence_for_scope(scope)?;
        let spill = self.spill_for_scope(scope);
        let existing = persistence.load_events(session_id).await?;
        let persisted_len = existing.len();
        let mut session = if existing.is_empty() {
            SessionLog::new(session_id)
        } else {
            SessionLog::from_events(session_id, existing, 0)?
        };
        let next_turn = self.project_and_cache(scope, &session)?.current_turn + 1;

        let now = self.clock.now_ms().max(0) as u64;
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: message_id
                    .filter(|s| !s.trim().is_empty())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("msg-{}", Uuid::new_v4().simple())),
                content: vec![ContentBlock::Text {
                    text: user_message.to_string(),
                }],
                source: MessageSource::User,
            },
            now,
        )?;

        let mut pipeline = ToolExecutionPipeline::new(spill_policy);
        pipeline.add_presenter(Arc::new(ServerToolPresenter));
        let pipeline = Arc::new(pipeline);

        let base_defs = collect_tool_definitions(base_tools.as_ref());
        let base_step = ToolStep::from_definitions(
            base_defs.clone(),
            &["read", "read_file", "grep", "glob", "list_dir", "search"],
        );
        let mut all_defs = base_defs;
        all_defs.push(ServerCompositeToolHost::run_code_definition());
        all_defs.push(ToolDefinition::new(
            "spill_read",
            "Read a byte or line window from a spilled tool result",
            json!({ "type": "object", "properties": { "spill_id": { "type": "string" } }, "required": ["spill_id"] }),
        ));
        all_defs.push(ToolDefinition::new(
            "spill_grep",
            "Search a spilled tool result for a substring",
            json!({ "type": "object", "properties": { "spill_id": { "type": "string" }, "pattern": { "type": "string" } }, "required": ["spill_id", "pattern"] }),
        ));
        let full_step = ToolStep::from_definitions(
            all_defs,
            &[
                "read",
                "read_file",
                "grep",
                "glob",
                "list_dir",
                "search",
                "spill_read",
                "spill_grep",
            ],
        );

        let session_snapshot = Arc::new(Mutex::new(session.clone()));
        let captured_ptc_records = Arc::new(Mutex::new(Vec::new()));
        let composite_tools = ServerCompositeToolHost {
            session_id: session_id.to_string(),
            base: base_tools,
            pipeline: Arc::clone(&pipeline),
            base_step,
            spill: spill.clone(),
            ptc_runtime: self.ptc_runtime.clone(),
            session_snapshot: Arc::clone(&session_snapshot),
            captured_ptc_records: Arc::clone(&captured_ptc_records),
        };
        let inner_hook = ServerLoopHook { session_snapshot };
        let journal = SyncedSessionJournal::new(Arc::clone(&persistence), persisted_len);
        let compaction_seam = Arc::new(CompactionSeam {
            policy: self.compaction_policy.clone(),
            meter: Arc::new(CharEstimateTokenMeter),
            summarizer: Arc::new(ExtractiveCompactionSummarizer),
            spills: spill.clone(),
            image_authority: None,
            provider: header.provider.clone(),
            model: header.model.clone(),
            generation_digest: "server-v2".to_string(),
        });
        let hook = CompactionLoopHook::new(
            inner_hook,
            compaction_seam,
            journal.clone(),
            Arc::clone(&self.clock) as Arc<dyn Clock>,
        );
        let driver = AgentLoopDriver {
            model,
            tools: &composite_tools,
            pipeline: pipeline.as_ref(),
            spill: spill.as_deref(),
            supervisor: None,
            hooks: &hook,
            clock: self.clock.as_ref(),
            max_steps_per_turn: 12,
        };

        let mut turn_res: LoopTurnResult = driver
            .run_turn(&mut session, next_turn, &header, &full_step, budget)
            .await?;

        let ptc_records = captured_ptc_records
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        if !ptc_records.is_empty() {
            let parent_call_id = session
                .events()
                .iter()
                .rev()
                .find_map(|ev| match &ev.payload {
                    agistack_core::SessionEventPayload::ToolCall { call_id, name, .. }
                        if name == RUN_CODE_TOOL_NAME =>
                    {
                        Some(call_id.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| "run_code".to_string());
            let ts = self.clock.now_ms().max(0) as u64;
            record_ptc_dispatches(&mut session, &parent_call_id, &ptc_records, ts, "server-v2")?;
        }

        journal.flush_pending(&session).await?;
        let delta = &session.events()[persisted_len..];
        let mut ws_envelopes = Vec::new();
        for ev in delta {
            ws_envelopes.extend(project_session_event_to_ws_envelopes(session_id, ev));
        }
        let projection = self.project_and_cache(scope, &session)?;

        if turn_res.final_text.is_none() {
            turn_res.final_text = session
                .events()
                .iter()
                .rev()
                .find_map(|ev| match &ev.payload {
                    agistack_core::SessionEventPayload::AssistantMessage { content, .. } => {
                        let t = content_blocks_to_string(content);
                        (!t.is_empty()).then_some(t)
                    }
                    _ => None,
                });
        }

        Ok((
            ServerTurnResult {
                turn: turn_res.turn,
                steps_executed: turn_res.steps_executed,
                reason: turn_res.reason,
                final_text: turn_res.final_text,
                projection,
            },
            ws_envelopes,
        ))
    }

    /// Execute a V2 turn and publish all `ws_compat` envelopes onto `app.events`.
    pub(crate) async fn run_turn_and_publish_ws(
        app: &AppState,
        scope: &AuthorizedHarnessScope,
        conversation_id: &str,
        message_id: Option<&str>,
        user_message: &str,
        model_override: Option<&str>,
    ) -> Result<(ServerTurnResult, usize), String> {
        let model_name = model_override
            .filter(|s| !s.trim().is_empty())
            .map(ToString::to_string)
            .or_else(|| std::env::var("AGISTACK_LLM_MODEL").ok())
            .unwrap_or_else(|| "default".to_string());
        let header = EpochHeader {
            provider: "server-v2".to_string(),
            model: model_name,
            reasoning_effort: None,
            max_tokens: None,
            tool_names: app.harness_v2.base_tools.list_tools(),
        };
        let (result, ws_envelopes) = app
            .harness_v2
            .run_turn(
                scope,
                conversation_id,
                user_message,
                message_id,
                header,
                CostBudget::default(),
            )
            .await
            .map_err(|e| e.to_string())?;

        let mut emitted = 0usize;
        for env in ws_envelopes {
            if let Ok(event_type) =
                serde_json::from_value::<AgentEventType>(Value::String(env.event_type))
            {
                let mut data = env.payload;
                if let Some(obj) = data.as_object_mut() {
                    obj.entry("project_id")
                        .or_insert_with(|| Value::String(scope.project_id.clone()));
                    if let Some(mid) = message_id {
                        obj.entry("message_id")
                            .or_insert_with(|| Value::String(mid.to_string()));
                    }
                }
                agent_ws::append_event(app, conversation_id, event_type, data).await?;
                emitted += 1;
            }
        }
        Ok((result, emitted))
    }
}

/// Optional tenant-gated WebSocket cutover dispatch called from `agent_ws`.
pub(crate) async fn try_run_ws_message(
    app: &AppState,
    user_id: &str,
    conversation_id: &str,
    project_id: &str,
    tenant_id: &str,
    message_id: Option<&str>,
    message: &str,
) -> Option<Result<(), String>> {
    if !app.harness_v2.is_enabled_for_tenant(tenant_id) {
        return None;
    }
    let scope = match AuthorizedHarnessScope::new(tenant_id, project_id, user_id) {
        Ok(scope) => scope,
        Err(error) => return Some(Err(error.to_string())),
    };
    Some(
        ServerHarnessV2::run_turn_and_publish_ws(
            app,
            &scope,
            conversation_id,
            message_id,
            message,
            None,
        )
        .await
        .map(|_| ()),
    )
}

#[cfg(test)]
#[path = "harness_v2_tests.rs"]
mod tests;
