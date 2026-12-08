//! Unified `CompositeToolHost` combining built-in, MCP, LSP, orchestration,
//! spill (`spill_read` / `spill_grep`), and QuickJS-NG WASM PTC (`run_code`)
//! tools with exact schema parity and fail-closed allowlisting.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use memstack_core::agent::ptc::{
    PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, ToolPtcDispatch,
};
use memstack_core::agent::session::SessionLog;
use memstack_core::agent::spill::SpillStorePort;
use memstack_core::agent::spill_tools::{SessionSpillTools, SpillReadAuthority};
use memstack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
use memstack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use memstack_core::tool_definition::ToolDefinition;
use serde::Deserialize;
use serde_json::{json, Value};

pub const RUN_CODE_TOOL: &str = "run_code";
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
/// schemas and `run_code` WASM PTC dispatch.
pub struct CompositeToolHost {
    session_id: String,
    providers: Vec<Arc<dyn ToolHost>>,
    spill_store: Option<Arc<dyn SpillStorePort>>,
    ptc_runtime: Option<Arc<dyn PtcRuntimePort>>,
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

    /// Build the exact `ToolStep` advertised to the model for one step, with
    /// read-only concurrency flags for safe parallel batching.
    pub fn build_tool_step(&self, concurrency_safe_tools: &[&str]) -> CoreResult<ToolStep> {
        let defs = self.tool_definitions()?;
        let mut safe_list: Vec<&str> = concurrency_safe_tools.to_vec();
        safe_list.push(SPILL_READ_TOOL);
        safe_list.push(SPILL_GREP_TOOL);
        Ok(ToolStep::from_definitions(defs, &safe_list))
    }

    fn run_code_definition() -> ToolDefinition {
        ToolDefinition::new(
            RUN_CODE_TOOL,
            "Execute an async JavaScript (ES2023) transformation program inside a zero-ambient-authority QuickJS-NG WASM sandbox with `callTool(name, args)` access to permitted tools (including `spill_read` and `spill_grep`).",
            json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["source"],
                "properties": {
                    "program_id": { "type": "string", "minLength": 1 },
                    "source": { "type": "string", "minLength": 1 },
                    "input": {},
                    "allowed_tools": {
                        "type": "array",
                        "items": { "type": "string" }
                    },
                    "max_tool_calls": { "type": "integer", "minimum": 1, "maximum": 64 }
                }
            }),
        )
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

    async fn call_run_code(&self, input_json: &str) -> CoreResult<String> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RunCodeArgs {
            #[serde(default)]
            program_id: Option<String>,
            source: String,
            #[serde(default)]
            input: Value,
            #[serde(default)]
            allowed_tools: Vec<String>,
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

        let effective_allowed: Vec<String> = if args.allowed_tools.is_empty() {
            available.clone()
        } else {
            args.allowed_tools
                .into_iter()
                .filter(|t| available_set.contains(t.as_str()))
                .collect()
        };

        let inner_defs: Vec<ToolDefinition> = effective_allowed
            .iter()
            .filter_map(|name| self.tool_definition(name))
            .collect();
        let inner_step =
            ToolStep::from_definitions(inner_defs, &[SPILL_READ_TOOL, SPILL_GREP_TOOL]);

        let mut quota = PtcQuota::default();
        if let Some(max) = args.max_tool_calls {
            quota.max_tool_calls = max.clamp(1, 64);
        }

        let program_id = args
            .program_id
            .unwrap_or_else(|| format!("ptc-{}", uuid::Uuid::new_v4()));
        let req = PtcRequest {
            program_id: program_id.clone(),
            source: args.source,
            input: args.input,
            allowed_tools: effective_allowed.clone(),
            quota: quota.clone(),
        };

        let dispatch = ToolPtcDispatch::new(
            &self.session_id,
            self.inner_pipeline.as_ref(),
            &inner_step,
            self,
            self.spill_store.as_deref(),
            &effective_allowed,
            quota.max_tool_calls,
        );

        let outcome = ptc.execute(&req, &dispatch).await?;
        if !outcome.tool_records.is_empty() {
            if let Ok(mut guard) = self.ptc_audit_records.lock() {
                guard.push((program_id, outcome.tool_records.clone()));
            }
        }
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

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        self.call_with_content(tool, input_json)
            .await
            .map(|r| r.output_json)
    }

    async fn call_with_content(&self, tool: &str, input_json: &str) -> CoreResult<ToolResult> {
        if !self.permits(tool) {
            return Err(CoreError::Tool(format!(
                "tool not permitted by preset: {tool}"
            )));
        }
        if tool == RUN_CODE_TOOL {
            return self.call_run_code(input_json).await.map(ToolResult::text);
        }
        if matches!(tool, SPILL_READ_TOOL | SPILL_GREP_TOOL) {
            return self
                .call_spill(tool, input_json)
                .await
                .map(ToolResult::text);
        }
        for provider in &self.providers {
            if provider.can_dispatch(tool) {
                return provider.call_with_content(tool, input_json).await;
            }
        }
        Err(CoreError::Tool(format!("unknown tool: {tool}")))
    }
}
