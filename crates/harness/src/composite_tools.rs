//! Unified `CompositeToolHost` combining built-in, MCP, LSP, orchestration,
//! spill (`spill_read` / `spill_grep`), and QuickJS-NG WASM PTC (`run_code`)
//! tools with exact schema parity and fail-closed allowlisting.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::ptc::{
    PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, ToolPtcDispatch,
};
use agistack_core::agent::session::SessionLog;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::spill_tools::{SessionSpillTools, SpillReadAuthority};
use agistack_core::agent::tool_pipeline::{ToolExecutionPipeline, ToolRiskMetadata, ToolStep};
use agistack_core::ports::{CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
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

    pub fn risk_for(&self, name: &str) -> ToolRiskMetadata {
        if name == RUN_CODE_TOOL && self.ptc_runtime.is_some() {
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
        Ok(ToolStep::from_definitions(defs, &safe_list).with_risk_map(risk_map))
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

        let dispatch = ToolPtcDispatch::new(
            &self.session_id,
            self.inner_pipeline.as_ref(),
            &inner_step,
            self,
            self.spill_store.as_deref(),
            &effective_allowed,
            quota.max_tool_calls,
        )
        .with_cancel(cancel);

        let outcome = ptc.execute(&req, &dispatch).await?;
        if !outcome.tool_records.is_empty() {
            if let Ok(mut guard) = self.ptc_audit_records.lock() {
                guard.push((effective_parent_call_id, outcome.tool_records.clone()));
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
        if tool == RUN_CODE_TOOL {
            return self
                .call_run_code(call_id, input_json, cancel)
                .await
                .map(ToolResult::text);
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::ptc::{PtcOutcome, PtcToolInvoker};

    struct PingHost;
    #[async_trait]
    impl ToolHost for PingHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["ping".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "ping").then(|| ToolDefinition::new("ping", "ping", json!({})))
        }
        fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
            if name == "ping" {
                ToolRiskMetadata::read_only()
            } else {
                ToolRiskMetadata::fail_closed()
            }
        }
        async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
            Ok(r#"{"pong":true}"#.into())
        }
    }

    struct StubPtc;
    #[async_trait]
    impl PtcRuntimePort for StubPtc {
        fn runtime_name(&self) -> &'static str {
            "stub-ptc"
        }

        async fn execute(
            &self,
            _req: &PtcRequest,
            invoker: &dyn PtcToolInvoker,
        ) -> CoreResult<PtcOutcome> {
            let rec = invoker.invoke_tool("sub-1", "ping", json!({})).await?;
            Ok(PtcOutcome {
                output: rec.output.clone(),
                output_truncated: false,
                tool_calls_used: 1,
                fuel_used: 10,
                tool_records: vec![rec],
                spill_id: None,
            })
        }
    }

    #[tokio::test]
    async fn call_with_context_records_llm_call_id_as_ptc_parent_call_id() {
        let host = CompositeToolHost::new(
            "s-ptc",
            SessionLog::new("s-ptc"),
            Arc::new(ToolExecutionPipeline::default()),
        )
        .with_provider(Arc::new(PingHost))
        .with_ptc(Arc::new(StubPtc));

        let step = host.build_tool_step(&[]).unwrap();
        assert_eq!(step.risk_for("ping"), ToolRiskMetadata::read_only());
        assert_eq!(step.risk_for(RUN_CODE_TOOL), ToolRiskMetadata::elevated());

        host.call_with_context(
            "call-llm-99",
            RUN_CODE_TOOL,
            &json!({ "program_id": "prog-alias", "source": "await callTool('ping', {})" })
                .to_string(),
        )
        .await
        .unwrap();

        let records = host.drain_ptc_records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].0, "call-llm-99");
        assert_eq!(records[0].1.len(), 1);
    }
}
