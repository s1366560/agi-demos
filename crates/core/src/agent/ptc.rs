//! Programmatic Tool Calling (PTC) contracts and pipeline dispatch (ADR-0014).
//!
//! Lets multi-step data transformations run inside an isolated runtime with
//! explicit fuel, tool-call, memory, and output ceilings while routing every
//! inner tool call through the same monotonic `ToolGuard` / `PreExecutePolicy`
//! and `SpillStorePort` checks as normal turns.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent::loop_driver::LoopCancellation;
use crate::agent::session::{ContentBlock, SessionEventPayload, SessionLog, ToolCallSpec};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{
    ToolCallContext, ToolExecutionPipeline, ToolExecutionToken, ToolRiskMetadata, ToolStep,
};
use crate::ports::{CoreError, CoreResult, ToolHost};

const fn default_max_wall_ms() -> u64 {
    15_000
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PtcFailureKind {
    Exception,
    Timeout,
    Abort,
    WorkerExit,
    InvalidOutput,
    OutputLimit,
    Protocol,
    SandboxUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtcRunFailure {
    pub kind: PtcFailureKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtcQuota {
    pub max_fuel: u64,
    pub max_tool_calls: usize,
    pub max_memory_bytes: usize,
    pub max_output_bytes: usize,
    #[serde(default = "default_max_wall_ms")]
    pub max_wall_ms: u64,
}

impl Default for PtcQuota {
    fn default() -> Self {
        Self {
            max_fuel: 100_000_000,
            max_tool_calls: 32,
            max_memory_bytes: 16 * 1024 * 1024,
            max_output_bytes: 64 * 1024,
            max_wall_ms: default_max_wall_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PtcRequest {
    pub program_id: String,
    pub source: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub quota: PtcQuota,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PtcToolCallRecord {
    pub call_id: String,
    pub tool: String,
    pub arguments: Value,
    pub output: Value,
    pub is_error: bool,
    pub result_preview: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PtcOutcome {
    pub output: Value,
    pub output_truncated: bool,
    pub tool_calls_used: usize,
    pub fuel_used: u64,
    pub tool_records: Vec<PtcToolCallRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spill_id: Option<String>,
}

#[async_trait]
pub trait PtcToolInvoker: Send + Sync {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord>;
}

#[async_trait]
pub trait PtcRuntimePort: Send + Sync {
    fn runtime_name(&self) -> &'static str;

    async fn execute(
        &self,
        request: &PtcRequest,
        invoker: &dyn PtcToolInvoker,
    ) -> CoreResult<PtcOutcome>;
}

/// One program's host-observed effects, independent of guest output and audit records.
#[derive(Clone, Default)]
pub struct PtcEffects {
    state: Arc<Mutex<EffectState>>,
    writes: Arc<futures::lock::Mutex<()>>,
}

#[derive(Default)]
struct EffectState {
    pending: bool,
    unknown: bool,
    closed: bool,
    mutating_started: bool,
}

impl PtcEffects {
    // Promise.all can enqueue writes before the first receipt arrives. Wait
    // for that receipt before checking admission, even across callback hosts.
    async fn begin(&self) -> Option<PendingCall<'_>> {
        let slot = self.writes.lock().await;
        let mut state = self.state.lock().expect("PTC effects");
        if state.closed || state.unknown {
            return None;
        }
        state.pending = true;
        state.mutating_started = true;
        Some(PendingCall {
            effects: self,
            _slot: slot,
            confirmed: false,
        })
    }

    /// Close admission before accepting the program's result. A pending write
    /// can outlive the guest if its promise was never awaited.
    pub fn finish(&self) -> CoreResult<()> {
        let mut state = self.state.lock().expect("PTC effects");
        state.closed = true;
        if state.unknown || state.pending {
            return Err(CoreError::Tool(
                "PTC_OUTCOME_UNKNOWN: check the nested tool's effect before continuing".into(),
            ));
        }
        Ok(())
    }

    /// Finalize effect tracking after the PTC program exited with `err`.
    /// When no nested mutating tool call was started, pure JS/Wasm failures
    /// (such as `PTC_TIMEOUT`, `PTC_FUEL_EXHAUSTED`, or `PTC_TOOL_NOT_ALLOWED`)
    /// cannot have caused unknown external side effects and downgrade to
    /// `CoreError::ToolRejected` so the agent turn can recover cleanly.
    pub fn finish_error(&self, err: CoreError) -> CoreError {
        let mut state = self.state.lock().expect("PTC effects");
        state.closed = true;
        if state.unknown || state.pending || state.mutating_started {
            return err;
        }
        match err {
            CoreError::Tool(msg) => CoreError::ToolRejected(msg),
            other => other,
        }
    }
}

struct PendingCall<'a> {
    effects: &'a PtcEffects,
    _slot: futures::lock::MutexGuard<'a, ()>,
    confirmed: bool,
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        let mut state = self.effects.state.lock().expect("PTC effects");
        state.pending = false;
        state.unknown |= !self.confirmed;
    }
}

/// Bridges PTC inner tool calls through `ToolExecutionPipeline` so monotonic
/// `ToolGuard`s, `PreExecutePolicy`, and spill-on-write apply uniformly.
pub struct ToolPtcDispatch<'a> {
    session_id: &'a str,
    pipeline: &'a ToolExecutionPipeline,
    step: &'a ToolStep,
    host: &'a dyn ToolHost,
    spill: Option<&'a dyn SpillStorePort>,
    allowed_tools: BTreeSet<String>,
    max_tool_calls: usize,
    parent_token: Option<ToolExecutionToken>,
    cancel: Option<&'a LoopCancellation>,
    effects: Option<&'a PtcEffects>,
    calls_used: AtomicUsize,
    seq: AtomicU64,
}

impl<'a> ToolPtcDispatch<'a> {
    pub fn new(
        session_id: &'a str,
        pipeline: &'a ToolExecutionPipeline,
        step: &'a ToolStep,
        host: &'a dyn ToolHost,
        spill: Option<&'a dyn SpillStorePort>,
        allowed_tools: &[String],
        max_tool_calls: usize,
    ) -> Self {
        Self {
            session_id,
            pipeline,
            step,
            host,
            spill,
            allowed_tools: allowed_tools.iter().cloned().collect(),
            max_tool_calls,
            parent_token: None,
            cancel: None,
            effects: None,
            calls_used: AtomicUsize::new(0),
            seq: AtomicU64::new(1),
        }
    }

    pub fn with_parent_token(mut self, token: ToolExecutionToken) -> Self {
        self.parent_token = Some(token);
        self
    }

    pub fn with_cancel(mut self, cancel: Option<&'a LoopCancellation>) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn with_effects(mut self, effects: &'a PtcEffects) -> Self {
        self.effects = Some(effects);
        self
    }

    pub fn next_call_id(&self, prefix: &str) -> String {
        let id = self.seq.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-ptc-{id}")
    }
}

#[async_trait]
impl<'a> PtcToolInvoker for ToolPtcDispatch<'a> {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord> {
        // Strict fail-closed: an empty allowlist denies every tool call.
        if !self.allowed_tools.contains(tool) {
            return Err(CoreError::Tool(format!("PTC_TOOL_NOT_ALLOWED: {tool}")));
        }
        let prior = self.calls_used.fetch_add(1, Ordering::Relaxed);
        if prior >= self.max_tool_calls {
            return Err(CoreError::Tool(format!(
                "PTC_TOOL_CALL_LIMIT: exceeded max_tool_calls={}",
                self.max_tool_calls
            )));
        }

        let spec = ToolCallSpec {
            call_id: if call_id.is_empty() {
                self.next_call_id(self.session_id)
            } else {
                call_id.to_string()
            },
            name: tool.to_string(),
            raw_arguments: arguments.to_string(),
        };
        let effects = self.effects.filter(|_| {
            self.step.risk_for(tool) != ToolRiskMetadata::read_only()
                || !self.host.guarantees_read_only(tool)
        });
        let mut pending = match effects {
            Some(tracker) => tracker.begin().await,
            None => None,
        };
        let blocked = (effects.is_some() && pending.is_none()).then_some("TOOL_BATCH_SKIPPED");
        let outcome = self
            .pipeline
            .execute_with_recovery(
                ToolCallContext {
                    session_id: self.session_id,
                    step: self.step,
                    host: self.host,
                    spill: self.spill,
                    parent_token: self.parent_token,
                    cancel: self.cancel,
                },
                &spec,
                blocked,
            )
            .await;
        if let Some(guard) = &mut pending {
            guard.confirmed = !outcome.error.as_ref().is_some_and(|e| e.outcome_unknown());
        }
        drop(pending);

        let (output, preview) = outcome_to_value(&outcome.content);
        if outcome.is_error {
            let reason = outcome
                .error
                .as_ref()
                .and_then(|e| e.reason.clone())
                .unwrap_or_else(|| preview.clone());
            return Err(CoreError::Tool(reason));
        }

        Ok(PtcToolCallRecord {
            call_id: spec.call_id,
            tool: tool.to_string(),
            arguments,
            output,
            is_error: outcome.is_error,
            result_preview: preview,
        })
    }
}

fn outcome_to_value(blocks: &[ContentBlock]) -> (Value, String) {
    if let Some(first) = blocks.first() {
        match first {
            ContentBlock::Text { text } => {
                let val = serde_json::from_str::<Value>(text)
                    .unwrap_or_else(|_| Value::String(text.clone()));
                (val, text.chars().take(160).collect())
            }
            ContentBlock::SpillPreview {
                spill_id,
                preview,
                total_lines,
                total_bytes,
            } => (
                json!({
                    "spill_id": spill_id,
                    "preview": preview,
                    "total_lines": total_lines,
                    "total_bytes": total_bytes,
                }),
                preview.chars().take(160).collect(),
            ),
            other => {
                let serialized = serde_json::to_value(other).unwrap_or(Value::Null);
                let text = serialized.to_string();
                (serialized, text.chars().take(160).collect())
            }
        }
    } else {
        (Value::Null, String::new())
    }
}

pub fn cap_ptc_output(output: Value, max_output_bytes: usize) -> (Value, bool) {
    let serialized = serde_json::to_string(&output).unwrap_or_else(|_| "null".to_string());
    if max_output_bytes == 0 || serialized.len() <= max_output_bytes {
        return (output, false);
    }
    let keep = max_output_bytes.min(serialized.len());
    let preview: String = serialized.chars().take(keep / 2).collect();
    (
        json!({
            "truncated": true,
            "total_bytes": serialized.len(),
            "max_output_bytes": max_output_bytes,
            "preview": preview,
        }),
        true,
    )
}

/// Append durable `tool_ptc_dispatch` audit events for every nested PTC tool
/// invocation so projections and replay preserve inner tool telemetry (ADR-0014).
pub fn record_ptc_dispatches(
    session: &mut SessionLog,
    parent_call_id: &str,
    records: &[PtcToolCallRecord],
    timestamp_ms: u64,
    generation_digest: &str,
) -> CoreResult<()> {
    for rec in records {
        session.append(
            SessionEventPayload::ToolPtcDispatch {
                parent_call_id: parent_call_id.to_string(),
                sub_call_id: rec.call_id.clone(),
                name: rec.tool.clone(),
                is_error: rec.is_error,
                content: vec![ContentBlock::Text {
                    text: rec.result_preview.clone(),
                }],
            },
            timestamp_ms,
            None,
            vec![],
            generation_digest,
            false,
        )?;
    }
    Ok(())
}
