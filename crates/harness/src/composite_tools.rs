//! Unified `CompositeToolHost` combining built-in, MCP, LSP, orchestration,
//! spill (`spill_read` / `spill_grep`), and QuickJS-NG WASM PTC (`run_code`)
//! tools with exact schema parity and fail-closed allowlisting.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::ptc::{
    PtcEffects, PtcOutcome, PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord,
    PtcToolInvoker, ToolPtcDispatch,
};
use agistack_core::agent::session::SessionLog;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::spill_tools::{SessionSpillTools, SpillReadAuthority};
use agistack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolRiskMetadata, ToolStep};
use agistack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::event_bus::RequestSnapshot;
use agistack_runtime::{EventEnvelope, HostEventBus, PrincipalContext, RuntimeError, ScopePath};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use crate::event_contracts::{ptc_callback_topic, tool_invoke_topic};

pub use agistack_ptc_wasm_contracts::RUN_CODE_TOOL;
pub const SPILL_READ_TOOL: &str = "spill_read";
pub const SPILL_GREP_TOOL: &str = "spill_grep";

/// Always-permit authority for the current authorized session's own spill blobs
/// (forked parent blobs are already structurally blocked by `SessionSpillTools::trace_spill`).
struct OwnedSessionSpillAuthority(String);

#[async_trait]
impl SpillReadAuthority for OwnedSessionSpillAuthority {
    async fn permits(&self, session_id: &str, _spill_id: &str) -> CoreResult<bool> {
        Ok(session_id == self.0)
    }
}

type PtcAuditLog = Arc<Mutex<Vec<(String, Vec<PtcToolCallRecord>)>>>;

/// Composes multiple `ToolHost` providers with exact `spill_read`/`spill_grep`
/// schemas and `run_code` WASM PTC dispatch (direct or via a bound provider).
#[derive(Clone)]
pub struct CompositeToolHost {
    session_id: String,
    providers: Vec<Arc<dyn ToolHost>>,
    spill_store: Option<Arc<dyn SpillStorePort>>,
    ptc_runtime: Option<Arc<dyn PtcRuntimePort>>,
    event_bus: Option<(Arc<RequestSnapshot>, PrincipalContext)>,
    /// Immutable snapshot of the durable session log for spill authorization.
    session_snapshot: Arc<Mutex<SessionLog>>,
    /// Collected PTC inner dispatch records for the active step so the host
    /// appends `SessionEventPayload::ToolPtcDispatch` in-step (never post-TurnEnd).
    ptc_audit_records: PtcAuditLog,
    /// Shared pipeline used to enforce identical ToolGuards on inner PTC calls.
    inner_pipeline: Arc<ToolExecutionPipeline>,
    /// Allowed tool names for the current preset (`*` or explicit set).
    allowed_patterns: Vec<String>,
}

impl CompositeToolHost {
    pub fn new(
        session_id: impl Into<String>,
        session_snapshot: SessionLog,
        inner_pipeline: Arc<ToolExecutionPipeline>,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            providers: Vec::new(),
            spill_store: None,
            ptc_runtime: None,
            event_bus: None,
            session_snapshot: Arc::new(Mutex::new(session_snapshot)),
            ptc_audit_records: Arc::new(Mutex::new(Vec::new())),
            inner_pipeline,
            allowed_patterns: vec!["*".into()],
        }
    }

    pub fn with_provider(mut self, host: Arc<dyn ToolHost>) -> Self {
        self.providers.push(host);
        self
    }

    pub fn with_spill(mut self, spill: Arc<dyn SpillStorePort>) -> Self {
        self.spill_store = Some(spill);
        self
    }

    pub fn with_ptc(mut self, ptc: Arc<dyn PtcRuntimePort>) -> Self {
        self.ptc_runtime = Some(ptc);
        self
    }

    pub fn with_event_bus(self, bus: HostEventBus, principal: PrincipalContext) -> Self {
        let scope = ScopePath::for_session(&principal.tenant_id, &self.session_id);
        self.with_event_snapshot(
            Arc::new(bus.request_snapshot_in(&scope, &principal)),
            principal,
        )
    }

    pub(crate) fn with_event_snapshot(
        mut self,
        requests: Arc<RequestSnapshot>,
        principal: PrincipalContext,
    ) -> Self {
        self.event_bus = Some((requests, principal));
        self
    }

    pub fn with_allowed_patterns(mut self, patterns: Vec<String>) -> Self {
        if !patterns.is_empty() {
            self.allowed_patterns = patterns;
        }
        self
    }

    pub fn update_session_snapshot(&self, snapshot: SessionLog) {
        if let Ok(mut guard) = self.session_snapshot.lock() {
            *guard = snapshot;
        }
    }

    pub fn drain_ptc_records(&self) -> Vec<(String, Vec<PtcToolCallRecord>)> {
        self.ptc_audit_records
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default()
    }

    fn permits(&self, name: &str) -> bool {
        self.allowed_patterns.iter().any(|p| p == "*" || p == name)
    }

    fn has_run_code_provider(&self) -> bool {
        self.providers.iter().any(|p| p.can_dispatch(RUN_CODE_TOOL))
    }

    pub fn risk_for(&self, name: &str) -> ToolRiskMetadata {
        if name == RUN_CODE_TOOL && (self.ptc_runtime.is_some() || self.has_run_code_provider()) {
            return ToolRiskMetadata::elevated();
        }
        if matches!(name, SPILL_READ_TOOL | SPILL_GREP_TOOL) && self.spill_store.is_some() {
            return ToolRiskMetadata::read_only();
        }
        for provider in &self.providers {
            if provider.can_dispatch(name) {
                return provider.tool_risk(name);
            }
        }
        ToolRiskMetadata::fail_closed()
    }

    /// Build the exact `ToolStep` advertised to the model for one step, with
    /// read-only concurrency flags and per-tool dynamic [`ToolRiskMetadata`].
    pub fn build_tool_step(&self, concurrency_safe_tools: &[&str]) -> CoreResult<ToolStep> {
        let defs = self.tool_definitions()?;
        let mut safe_list: Vec<&str> = concurrency_safe_tools.to_vec();
        safe_list.push(SPILL_READ_TOOL);
        safe_list.push(SPILL_GREP_TOOL);
        let mut risk_map = BTreeMap::new();
        for def in &defs {
            risk_map.insert(def.name.clone(), self.risk_for(&def.name));
        }
        if self.event_bus.is_some() {
            // A name retained by an old profile cannot confer parallel execution
            // on a replacement provider. Standalone hosts keep their own policy.
            safe_list.retain(|name| risk_map.get(*name) == Some(&ToolRiskMetadata::read_only()));
        }
        Ok(ToolStep::from_definitions(defs, &safe_list).with_risk_map(risk_map))
    }

    pub fn run_code_definition() -> ToolDefinition {
        agistack_ptc_wasm_contracts::run_code_definition()
    }

    fn spill_tool_definitions(&self) -> Vec<ToolDefinition> {
        let Some(store) = &self.spill_store else {
            return Vec::new();
        };
        let Ok(snap) = self.session_snapshot.lock() else {
            return Vec::new();
        };
        let auth = OwnedSessionSpillAuthority(self.session_id.clone());
        let tools = SessionSpillTools::for_authorized_session(&snap, store.as_ref(), &auth);
        tools.tool_definitions().unwrap_or_default()
    }

    async fn call_spill(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let store = self
            .spill_store
            .as_ref()
            .ok_or_else(|| CoreError::Tool("spill store unavailable".into()))?;
        let snap = self
            .session_snapshot
            .lock()
            .map_err(|_| CoreError::Tool("session snapshot lock poisoned".into()))?
            .clone();
        let auth = OwnedSessionSpillAuthority(self.session_id.clone());
        let tools = SessionSpillTools::for_authorized_session(&snap, store.as_ref(), &auth);
        tools.call(tool, input_json).await
    }

    async fn call_run_code(
        &self,
        parent_call_id: &str,
        input_json: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RunCodeArgs {
            #[serde(default)]
            program_id: Option<String>,
            source: String,
            #[serde(default)]
            input: Value,
            #[serde(default)]
            allowed_tools: Option<Vec<String>>,
            #[serde(default)]
            max_tool_calls: Option<usize>,
        }

        let ptc = self
            .ptc_runtime
            .as_ref()
            .ok_or_else(|| CoreError::Tool("PTC runtime unavailable".into()))?;
        let args: RunCodeArgs = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid run_code arguments: {e}")))?;

        // Build inner tool catalog (every non-run_code tool, explicitly INCLUDING spill_read & spill_grep!).
        let available: Vec<String> = self
            .list_tools()
            .into_iter()
            .filter(|name| name != RUN_CODE_TOOL)
            .collect();
        let available_set: BTreeSet<&str> = available.iter().map(String::as_str).collect();

        let effective_allowed: Vec<String> = match args.allowed_tools {
            None => available.clone(),
            Some(req) => {
                let mut seen = BTreeSet::new();
                req.into_iter()
                    .filter(|t| available_set.contains(t.as_str()) && seen.insert(t.clone()))
                    .collect()
            }
        };

        let inner_defs: Vec<ToolDefinition> = effective_allowed
            .iter()
            .filter_map(|name| self.tool_definition(name))
            .collect();
        let mut inner_risk = BTreeMap::new();
        let mut inner_safe: Vec<String> = vec![SPILL_READ_TOOL.into(), SPILL_GREP_TOOL.into()];
        for def in &inner_defs {
            let risk = self.risk_for(&def.name);
            if risk.read_only && !inner_safe.contains(&def.name) {
                inner_safe.push(def.name.clone());
            }
            inner_risk.insert(def.name.clone(), risk);
        }
        let inner_safe_refs: Vec<&str> = inner_safe.iter().map(String::as_str).collect();
        let inner_step =
            ToolStep::from_definitions(inner_defs, &inner_safe_refs).with_risk_map(inner_risk);

        let mut quota = PtcQuota::default();
        if let Some(max) = args.max_tool_calls {
            quota.max_tool_calls = max.clamp(1, 64);
        }
        if effective_allowed.is_empty() {
            quota.max_tool_calls = 0;
        }

        let program_id = args
            .program_id
            .unwrap_or_else(|| format!("ptc-{}", uuid::Uuid::new_v4()));
        let effective_parent_call_id = if parent_call_id.trim().is_empty() {
            program_id.clone()
        } else {
            parent_call_id.to_string()
        };
        let req = PtcRequest {
            program_id,
            source: args.source,
            input: args.input,
            allowed_tools: effective_allowed.clone(),
            quota: quota.clone(),
        };

        let effects = PtcEffects::default();
        let dispatch = ToolPtcDispatch::new(
            &self.session_id,
            self.inner_pipeline.as_ref(),
            &inner_step,
            self,
            self.spill_store.as_deref(),
            &effective_allowed,
            quota.max_tool_calls,
        )
        .with_cancel(cancel)
        .with_effects(&effects);

        let outcome = ptc
            .execute(&req, &dispatch)
            .await
            .map_err(|e| effects.finish_error(e))?;
        if !outcome.tool_records.is_empty() {
            if let Ok(mut guard) = self.ptc_audit_records.lock() {
                guard.push((effective_parent_call_id, outcome.tool_records.clone()));
            }
        }
        effects.finish()?;
        serde_json::to_string(&outcome).map_err(|e| CoreError::Tool(e.to_string()))
    }

    /// Dispatch `run_code` through the PTC provider selected at discovery
    /// over `HostEventBus` while enforcing the full `ToolExecutionPipeline`
    /// (approval, Plan Mode, `FsObservationPolicy`, `SpillPolicy`) on every
    /// nested tool call via an ephemeral `ptc.callback.<uuid>` handler.
    async fn call_run_code_via_event_bus(
        &self,
        parent_call_id: &str,
        input_json: &str,
        cancel: Option<&LoopCancellation>,
        requests: &Arc<RequestSnapshot>,
        principal: &PrincipalContext,
    ) -> CoreResult<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RunCodeArgs {
            #[serde(default)]
            program_id: Option<String>,
            source: String,
            #[serde(default)]
            input: Value,
            #[serde(default)]
            allowed_tools: Option<Vec<String>>,
            #[serde(default)]
            max_tool_calls: Option<usize>,
        }

        let args: RunCodeArgs = serde_json::from_str(input_json)
            .map_err(|e| CoreError::Tool(format!("invalid run_code arguments: {e}")))?;

        let available: Vec<String> = self
            .list_tools()
            .into_iter()
            .filter(|name| name != RUN_CODE_TOOL)
            .collect();
        let available_set: BTreeSet<&str> = available.iter().map(String::as_str).collect();
        let effective_allowed: Vec<String> = match args.allowed_tools {
            None => available.clone(),
            Some(req) => {
                let mut seen = BTreeSet::new();
                req.into_iter()
                    .filter(|t| available_set.contains(t.as_str()) && seen.insert(t.clone()))
                    .collect()
            }
        };

        let inner_defs: Vec<ToolDefinition> = effective_allowed
            .iter()
            .filter_map(|name| self.tool_definition(name))
            .collect();
        let mut inner_risk = BTreeMap::new();
        let mut inner_safe: Vec<String> = vec![SPILL_READ_TOOL.into(), SPILL_GREP_TOOL.into()];
        for def in &inner_defs {
            let risk = self.risk_for(&def.name);
            if risk.read_only && !inner_safe.contains(&def.name) {
                inner_safe.push(def.name.clone());
            }
            inner_risk.insert(def.name.clone(), risk);
        }
        let inner_safe_refs: Vec<&str> = inner_safe.iter().map(String::as_str).collect();
        let inner_step = Arc::new(
            ToolStep::from_definitions(inner_defs, &inner_safe_refs).with_risk_map(inner_risk),
        );

        let max_tool_calls = if effective_allowed.is_empty() {
            0
        } else {
            args.max_tool_calls
                .unwrap_or_else(|| PtcQuota::default().max_tool_calls)
                .clamp(1, 64)
        };
        let program_id = args
            .program_id
            .unwrap_or_else(|| format!("ptc-{}", uuid::Uuid::new_v4()));
        let effective_parent_call_id = if parent_call_id.trim().is_empty() {
            program_id.clone()
        } else {
            parent_call_id.to_string()
        };

        let callback_topic = ptc_callback_topic(&uuid::Uuid::new_v4().simple().to_string());
        let binding = requests
            .binding()
            .map_err(|e| CoreError::Tool(e.to_string()))?;
        let topic = tool_invoke_topic(RUN_CODE_TOOL);
        let provider = requests
            .provider_for_callback(&topic, "capability:ptc-wasm", &callback_topic)
            .ok_or_else(|| CoreError::Tool("no authorized PTC provider at discovery".into()))?;
        let callback_requests = requests.clone();
        let callback_host = Arc::new(self.clone());
        let callback_step = Arc::clone(&inner_step);
        let callback_allowed = Arc::new(effective_allowed.clone());
        let callback_cancel = cancel.cloned();
        let call_budget = Arc::new(AtomicUsize::new(0));
        let effects = PtcEffects::default();
        let _effects_guard = PtcEffectsGuard(effects.clone());
        let callback_tracker = effects.clone();
        let callback_turn_quota = crate::runtime::turn_quota::current_turn_quota();

        let callback_guard = binding
            .register_callback(
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                &callback_topic,
                Arc::new(move |env| {
                    let host = Arc::clone(&callback_host);
                    let step = Arc::clone(&callback_step);
                    let allowed = Arc::clone(&callback_allowed);
                    let cancel_owned = callback_cancel.clone();
                    let budget = Arc::clone(&call_budget);
                    let tracker = callback_tracker.clone();
                    let turn_quota = callback_turn_quota.clone();
                    let authorized = env
                        .payload
                        .get("session_id")
                        .is_none_or(|sid| sid.as_str() == Some(host.session_id.as_str()))
                        && callback_requests.accepts_callback(
                            &tool_invoke_topic(RUN_CODE_TOOL),
                            "capability:ptc-wasm",
                            &env,
                        );
                    Box::pin(crate::runtime::turn_quota::scope_turn_quota(
                        turn_quota,
                        async move {
                            if !authorized {
                                return Err(RuntimeError::PermissionDenied {
                                    plugin: env.source_plugin.clone(),
                                    capability: format!("event:request:{}", env.topic),
                                    reason:
                                        "PTC callback does not match the bound provider or caller"
                                            .into(),
                                });
                            }
                            let used = budget.fetch_add(1, Ordering::AcqRel) + 1;
                            if used > max_tool_calls {
                                return Err(RuntimeError::Other(format!(
                                    "PTC_QUOTA: exceeded max_tool_calls ({max_tool_calls})"
                                )));
                            }
                            let nested_call_id = env
                                .payload
                                .get("call_id")
                                .and_then(Value::as_str)
                                .unwrap_or("ptc-nested")
                                .to_string();
                            let nested_tool = env
                                .payload
                                .get("tool")
                                .and_then(Value::as_str)
                                .ok_or_else(|| {
                                    RuntimeError::Other("missing nested tool name".into())
                                })?
                                .to_string();
                            if nested_tool == RUN_CODE_TOOL {
                                return Err(RuntimeError::Other(
                                    "recursive run_code invocation is prohibited".into(),
                                ));
                            }
                            let nested_args = env
                                .payload
                                .get("arguments")
                                .cloned()
                                .unwrap_or_else(|| json!({}));
                            let dispatch = ToolPtcDispatch::new(
                                &host.session_id,
                                host.inner_pipeline.as_ref(),
                                step.as_ref(),
                                host.as_ref(),
                                host.spill_store.as_deref(),
                                allowed.as_slice(),
                                max_tool_calls,
                            )
                            .with_cancel(cancel_owned.as_ref())
                            .with_effects(&tracker);
                            let record = dispatch
                                .invoke_tool(&nested_call_id, &nested_tool, nested_args)
                                .await
                                .map_err(|e| RuntimeError::Other(e.to_string()))?;
                            serde_json::to_value(&record)
                                .map_err(|e| RuntimeError::Other(e.to_string()))
                        },
                    ))
                }),
            )
            .map_err(|e| CoreError::Tool(format!("register PTC callback handler: {e}")))?;

        let invoke_payload = json!({
            "session_id": self.session_id,
            "call_id": effective_parent_call_id,
            "program_id": program_id,
            "arguments": {
                "program_id": program_id,
                "source": args.source,
                "input": args.input,
                "allowed_tools": effective_allowed,
                "max_tool_calls": max_tool_calls,
            },
            "host_allowed_tools": effective_allowed,
            "callback_topic": callback_topic,
            "max_tool_calls": max_tool_calls,
        });

        let token = CancellationToken::new();
        let _cancel_guard = cancel.map(|c| {
            let t = token.clone();
            c.on_cancel_guard(move || t.cancel())
        });

        let req_fut = requests.request_to(
            &provider,
            EventEnvelope::new(
                topic,
                agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID,
                principal,
                invoke_payload,
            ),
        );

        let resp_res: CoreResult<Value> = if cancel.is_some() {
            tokio::select! {
                biased;
                _ = token.cancelled() => {
                    Err(CoreError::Cancelled("TOOL_CANCELLED: 'run_code' cancelled".into()))
                }
                res = req_fut => res.map_err(|e| CoreError::Tool(e.to_string())),
            }
        } else {
            req_fut.await.map_err(|e| CoreError::Tool(e.to_string()))
        };

        // ALWAYS dispose the ephemeral callback topic before returning.
        drop(callback_guard);
        let resp = resp_res.map_err(|e| effects.finish_error(e))?;

        if let Some(err_msg) = resp.get("error").and_then(Value::as_str) {
            return Err(effects.finish_error(CoreError::Tool(err_msg.to_string())));
        }

        let tool_records: Vec<PtcToolCallRecord> = resp
            .get("ptc_records")
            .or_else(|| resp.get("tool_records"))
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();

        if !tool_records.is_empty() {
            if let Ok(mut guard) = self.ptc_audit_records.lock() {
                guard.push((effective_parent_call_id, tool_records.clone()));
            }
        }
        effects.finish()?;

        let outcome = PtcOutcome {
            output: resp.get("output").cloned().unwrap_or(Value::Null),
            output_truncated: resp
                .get("output_truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            tool_calls_used: resp
                .get("tool_calls_used")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(tool_records.len()),
            fuel_used: resp.get("fuel_used").and_then(Value::as_u64).unwrap_or(0),
            tool_records,
            spill_id: resp
                .get("spill_id")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        serde_json::to_string(&outcome).map_err(|e| CoreError::Tool(e.to_string()))
    }
}

#[async_trait]
impl ToolHost for CompositeToolHost {
    fn list_tools(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        let mut names = Vec::new();
        for provider in &self.providers {
            for name in provider.list_tools() {
                if self.permits(&name) && seen.insert(name.clone()) {
                    names.push(name);
                }
            }
        }
        if self.spill_store.is_some() {
            for name in [SPILL_READ_TOOL, SPILL_GREP_TOOL] {
                if self.permits(name) && seen.insert(name.to_string()) {
                    names.push(name.to_string());
                }
            }
        }
        if self.ptc_runtime.is_some()
            && self.permits(RUN_CODE_TOOL)
            && seen.insert(RUN_CODE_TOOL.to_string())
        {
            names.push(RUN_CODE_TOOL.to_string());
        }
        names
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        if !self.permits(name) {
            return None;
        }
        if name == RUN_CODE_TOOL && self.ptc_runtime.is_some() {
            return Some(Self::run_code_definition());
        }
        if matches!(name, SPILL_READ_TOOL | SPILL_GREP_TOOL) && self.spill_store.is_some() {
            return self
                .spill_tool_definitions()
                .into_iter()
                .find(|d| d.name == name);
        }
        for provider in &self.providers {
            if provider.can_dispatch(name) {
                return provider
                    .tool_definition(name)
                    .or_else(|| Some(ToolDefinition::name_only(name)));
            }
        }
        None
    }

    fn dispatch_provider(&self, name: &str) -> String {
        if matches!(name, SPILL_READ_TOOL | SPILL_GREP_TOOL)
            || (name == RUN_CODE_TOOL && self.ptc_runtime.is_some())
        {
            return std::any::type_name::<Self>().to_owned();
        }
        self.providers
            .iter()
            .find(|p| p.can_dispatch(name))
            .map(|p| p.dispatch_provider(name))
            .unwrap_or_default()
    }

    fn guarantees_read_only(&self, name: &str) -> bool {
        if !self.permits(name) || name == RUN_CODE_TOOL {
            return false;
        }
        matches!(name, SPILL_READ_TOOL | SPILL_GREP_TOOL)
            || self
                .providers
                .iter()
                .find(|p| p.can_dispatch(name))
                .is_some_and(|p| p.guarantees_read_only(name))
    }

    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        self.risk_for(name)
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.call_with_content(tool, input_json)
            .await
            .map(|r| r.output_json)
    }

    async fn call_with_content(&self, tool: &str, input_json: &str) -> CoreResult<ToolResult> {
        self.call_with_context("", tool, input_json).await
    }

    async fn call_with_context(
        &self,
        call_id: &str,
        tool: &str,
        input_json: &str,
    ) -> CoreResult<ToolResult> {
        self.call_with_cancel(call_id, tool, input_json, None).await
    }

    async fn call_with_cancel(
        &self,
        call_id: &str,
        tool: &str,
        input_json: &str,
        cancel: Option<&LoopCancellation>,
    ) -> CoreResult<ToolResult> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Err(CoreError::Cancelled(format!(
                "TOOL_CANCELLED: '{tool}' cancelled before composite dispatch"
            )));
        }
        if !self.permits(tool) {
            return Err(CoreError::Tool(format!(
                "tool not permitted by preset: {tool}"
            )));
        }
        crate::runtime::turn_quota::run_tool_work(cancel, async {
            if tool == RUN_CODE_TOOL {
                if self.ptc_runtime.is_some() {
                    return self
                        .call_run_code(call_id, input_json, cancel)
                        .await
                        .map(ToolResult::text);
                }
                if self.has_run_code_provider() {
                    if let Some((bus, principal)) = &self.event_bus {
                        return self
                            .call_run_code_via_event_bus(
                                call_id, input_json, cancel, bus, principal,
                            )
                            .await
                            .map(ToolResult::text);
                    }
                }
                return Err(CoreError::Tool(format!(
                    "tool '{RUN_CODE_TOOL}' is not registered (no active plugin handles it)"
                )));
            }
            if matches!(tool, SPILL_READ_TOOL | SPILL_GREP_TOOL) {
                return self
                    .call_spill(tool, input_json)
                    .await
                    .map(ToolResult::text);
            }
            for provider in &self.providers {
                if provider.can_dispatch(tool) {
                    return provider
                        .call_with_cancel(call_id, tool, input_json, cancel)
                        .await;
                }
            }
            Err(CoreError::Tool(format!("unknown tool: {tool}")))
        })
        .await
    }
}

// Closing the execution-scoped callback prevents new requests. Also finish
// the effects tracker when cancellation drops an in-flight request.
struct PtcEffectsGuard(PtcEffects);
impl Drop for PtcEffectsGuard {
    fn drop(&mut self) {
        let _ = self.0.finish();
    }
}

#[cfg(test)]
#[path = "composite_tools_tests.rs"]
mod tests;
