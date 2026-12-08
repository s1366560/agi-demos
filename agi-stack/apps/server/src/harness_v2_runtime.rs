//! Runtime adapters for Cloud Rust Server V2 Agent Harness.
//!
//! Houses the composite `ToolHost` (`run_code` via QuickJS-NG WASM +
//! `spill_read`/`spill_grep` + base server tools), declarative
//! `ServerToolPresenter`, `LlmPortSurfaceAdapter`, and `ServerLoopHook`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agistack_adapters_wasmtime::WasmtimePtcRuntime;
use agistack_core::agent::loop_driver::{
    LoopHookPort, ModelStepOutput, PreStepAdmission, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, SessionLog,
    TokenUsage, ToolCallSpec,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::spill_tools::{SessionSpillTools, SpillReadAuthority};
use agistack_core::agent::tool_pipeline::{
    ToolCardView, ToolExecutionPipeline, ToolPresenter, ToolStep,
};
use agistack_core::agent::types::{AgentAction, Role, TranscriptEntry};
use agistack_core::agent::{
    PtcQuota, PtcRequest, PtcRuntimePort, PtcToolCallRecord, ToolPtcDispatch,
};
use agistack_core::ports::{CoreError, CoreResult, LlmPort, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

pub(crate) const RUN_CODE_TOOL_NAME: &str = "run_code";

/// Pure declarative `ToolPresenter` producing structured `ToolCardView` variants.
pub(crate) struct ServerToolPresenter;

impl ToolPresenter for ServerToolPresenter {
    fn present_result(
        &self,
        name: &str,
        args: &Value,
        output_json: &str,
        _is_error: bool,
    ) -> Option<ToolCardView> {
        let parsed_out = serde_json::from_str::<Value>(output_json).ok();
        match name {
            "edit" | "write" | "write_file" | "edit_file" | "patch" => {
                let path = args
                    .get("path")
                    .or_else(|| args.get("file_path"))
                    .and_then(Value::as_str)
                    .unwrap_or(name)
                    .to_string();
                let added = parsed_out
                    .as_ref()
                    .and_then(|v| v.get("added_lines").and_then(Value::as_u64))
                    .unwrap_or(0) as usize;
                let removed = parsed_out
                    .as_ref()
                    .and_then(|v| v.get("removed_lines").and_then(Value::as_u64))
                    .unwrap_or(0) as usize;
                Some(ToolCardView::Diff {
                    title: name.to_string(),
                    path,
                    added_lines: added,
                    removed_lines: removed,
                })
            }
            "bash" | "shell" | "terminal" | "exec" => {
                let command = args
                    .get("command")
                    .or_else(|| args.get("cmd"))
                    .and_then(Value::as_str)
                    .unwrap_or(name)
                    .to_string();
                let exit_code = parsed_out
                    .as_ref()
                    .and_then(|v| v.get("exit_code").and_then(Value::as_i64))
                    .map(|c| c as i32);
                Some(ToolCardView::Terminal {
                    title: name.to_string(),
                    command,
                    exit_code,
                })
            }
            "grep" | "glob" | "search" | "spill_grep" => {
                let query = args
                    .get("pattern")
                    .or_else(|| args.get("query"))
                    .or_else(|| args.get("q"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let hit_count = parsed_out
                    .as_ref()
                    .and_then(|v| {
                        v.get("matches")
                            .and_then(Value::as_array)
                            .map(Vec::len)
                            .or_else(|| {
                                v.get("hit_count")
                                    .and_then(Value::as_u64)
                                    .map(|n| n as usize)
                            })
                    })
                    .unwrap_or(0);
                Some(ToolCardView::Search {
                    title: name.to_string(),
                    query,
                    hit_count,
                })
            }
            RUN_CODE_TOOL_NAME => {
                let calls = parsed_out
                    .as_ref()
                    .and_then(|v| v.get("tool_calls_used").and_then(Value::as_u64))
                    .unwrap_or(0);
                Some(ToolCardView::Generic {
                    title: "run_code (quickjs-ng)".to_string(),
                    summary: Some(format!("dispatched {calls} inner tool call(s)")),
                })
            }
            _ => Some(ToolCardView::Generic {
                title: name.to_string(),
                summary: Some(output_json.chars().take(160).collect()),
            }),
        }
    }
}

struct AllowAuthorizedScope;

#[async_trait]
impl SpillReadAuthority for AllowAuthorizedScope {
    async fn permits(&self, _session_id: &str, _spill_id: &str) -> CoreResult<bool> {
        Ok(true)
    }
}

#[derive(Deserialize)]
struct RunCodeArgs {
    source: String,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    allowed_tools: Vec<String>,
    #[serde(default)]
    max_tool_calls: Option<usize>,
    #[serde(default)]
    max_wall_ms: Option<u64>,
    #[serde(default)]
    max_memory_bytes: Option<usize>,
}

pub(crate) struct ServerCompositeToolHost {
    pub(crate) session_id: String,
    pub(crate) base: Arc<dyn ToolHost>,
    pub(crate) pipeline: Arc<ToolExecutionPipeline>,
    pub(crate) base_step: ToolStep,
    pub(crate) spill: Option<Arc<dyn SpillStorePort>>,
    pub(crate) ptc_runtime: WasmtimePtcRuntime,
    pub(crate) session_snapshot: Arc<Mutex<SessionLog>>,
    pub(crate) captured_ptc_records: Arc<Mutex<Vec<PtcToolCallRecord>>>,
}

impl ServerCompositeToolHost {
    pub(crate) fn run_code_definition() -> ToolDefinition {
        ToolDefinition::new(
            RUN_CODE_TOOL_NAME,
            "Execute an async ES2023 JavaScript orchestration program in the QuickJS-NG WASM sandbox.",
            json!({
                "type": "object",
                "properties": {
                    "source": { "type": "string", "minLength": 1 },
                    "input": {},
                    "allowed_tools": { "type": "array", "items": { "type": "string" } },
                    "max_tool_calls": { "type": "integer", "minimum": 1, "maximum": 64 },
                    "max_wall_ms": { "type": "integer", "minimum": 100, "maximum": 30000 },
                    "max_memory_bytes": { "type": "integer", "minimum": 1048576, "maximum": 33554432 }
                },
                "required": ["source"]
            }),
        )
    }
}

#[async_trait]
impl ToolHost for ServerCompositeToolHost {
    fn list_tools(&self) -> Vec<String> {
        let mut names = self.base.list_tools();
        for extra in ["spill_read", "spill_grep", RUN_CODE_TOOL_NAME] {
            if !names.iter().any(|n| n == extra) {
                names.push(extra.to_string());
            }
        }
        names
    }

    fn tool_definition(&self, tool: &str) -> Option<ToolDefinition> {
        if tool == RUN_CODE_TOOL_NAME {
            return Some(Self::run_code_definition());
        }
        if tool == "spill_read" || tool == "spill_grep" {
            let spill = self.spill.as_ref()?;
            let snapshot = self.session_snapshot.lock().ok()?.clone();
            let auth = AllowAuthorizedScope;
            let spill_tools =
                SessionSpillTools::for_authorized_session(&snapshot, spill.as_ref(), &auth);
            return spill_tools.tool_definition(tool);
        }
        self.base.tool_definition(tool)
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool == "spill_read" || tool == "spill_grep" {
            let spill = self
                .spill
                .as_ref()
                .ok_or_else(|| CoreError::Tool("spill store unavailable for scope".into()))?;
            let snapshot = self
                .session_snapshot
                .lock()
                .map_err(|_| CoreError::Tool("session snapshot lock poisoned".into()))?
                .clone();
            let auth = AllowAuthorizedScope;
            let spill_tools =
                SessionSpillTools::for_authorized_session(&snapshot, spill.as_ref(), &auth);
            return spill_tools.call(tool, input_json).await;
        }
        if tool == RUN_CODE_TOOL_NAME {
            let args: RunCodeArgs = serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid run_code arguments: {e}")))?;
            let base_names: BTreeSet<String> = self.base.list_tools().into_iter().collect();
            let effective_allowed: Vec<String> = args
                .allowed_tools
                .into_iter()
                .filter(|name| name != RUN_CODE_TOOL_NAME && base_names.contains(name))
                .collect();
            let default_quota = PtcQuota::default();
            let quota = PtcQuota {
                max_tool_calls: args
                    .max_tool_calls
                    .unwrap_or(default_quota.max_tool_calls)
                    .min(64),
                max_wall_ms: args
                    .max_wall_ms
                    .unwrap_or(default_quota.max_wall_ms)
                    .clamp(50, 30_000),
                max_memory_bytes: args
                    .max_memory_bytes
                    .unwrap_or(default_quota.max_memory_bytes)
                    .clamp(2 * 1024 * 1024, 32 * 1024 * 1024),
                ..default_quota
            };
            let dispatch = ToolPtcDispatch::new(
                &self.session_id,
                &self.pipeline,
                &self.base_step,
                self.base.as_ref(),
                self.spill.as_deref(),
                &effective_allowed,
                quota.max_tool_calls,
            );
            let req = PtcRequest {
                program_id: format!("ptc-{}", Uuid::new_v4().simple()),
                source: args.source,
                input: args.input,
                allowed_tools: effective_allowed,
                quota,
            };
            let outcome = self.ptc_runtime.execute(&req, &dispatch).await?;
            if let Ok(mut captured) = self.captured_ptc_records.lock() {
                captured.extend(outcome.tool_records.clone());
            }
            return Ok(json!({
                "output": outcome.output,
                "output_truncated": outcome.output_truncated,
                "tool_calls_used": outcome.tool_calls_used,
                "fuel_used": outcome.fuel_used,
            })
            .to_string());
        }
        self.base.call(tool, input_json).await
    }
}

/// Bridges `agistack-server`'s `Arc<dyn LlmPort>` into `SurfaceModelPort`.
pub(crate) struct LlmPortSurfaceAdapter {
    llm: Arc<dyn LlmPort>,
    tool_defs: Vec<ToolDefinition>,
    call_seq: AtomicU64,
}

impl LlmPortSurfaceAdapter {
    pub(crate) fn new(llm: Arc<dyn LlmPort>, tool_defs: Vec<ToolDefinition>) -> Self {
        Self {
            llm,
            tool_defs,
            call_seq: AtomicU64::new(1),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for LlmPortSurfaceAdapter {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let goal = messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::User)
            .map(|m| content_blocks_to_string(&m.content))
            .unwrap_or_default();

        let mut transcript = Vec::with_capacity(messages.len());
        let mut msg_round: u64 = 1;
        for msg in messages {
            let role = match msg.role {
                DerivedRole::System => Role::Thought,
                DerivedRole::User => Role::Human,
                DerivedRole::Assistant => {
                    msg_round += 1;
                    Role::Answer
                }
                DerivedRole::Tool => Role::Observation,
            };
            transcript.push(TranscriptEntry::new(
                msg_round,
                role,
                content_blocks_to_string(&msg.content),
            ));
        }
        let round = messages
            .iter()
            .filter(|m| m.role == DerivedRole::Assistant)
            .count() as u64;

        let streamed = Arc::new(Mutex::new(Vec::<CompactStreamFrame>::new()));
        let streamed_cb = Arc::clone(&streamed);
        let action = self
            .llm
            .decide_with_tools_stream(&goal, round, &transcript, &self.tool_defs, &move |delta| {
                if !delta.is_empty() {
                    if let Ok(mut frames) = streamed_cb.lock() {
                        frames.push(CompactStreamFrame::TextDelta {
                            text: delta.to_string(),
                        });
                    }
                }
            })
            .await?;

        let frames = streamed.lock().map(|g| g.clone()).unwrap_or_default();
        match action {
            AgentAction::CallTool { tool, input_json } => {
                let id = self.call_seq.fetch_add(1, Ordering::Relaxed);
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: format!("call-{id}"),
                        name: tool,
                        raw_arguments: input_json,
                    }],
                    stream: frames,
                    usage: Some(TokenUsage::default()),
                })
            }
            AgentAction::Finish { answer } => {
                let stream = if frames.is_empty() && !answer.is_empty() {
                    vec![CompactStreamFrame::TextDelta {
                        text: answer.clone(),
                    }]
                } else {
                    frames
                };
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text { text: answer }],
                    tool_calls: vec![],
                    stream,
                    usage: Some(TokenUsage::default()),
                })
            }
            AgentAction::RequestHuman { request } => Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: request.prompt,
                }],
                tool_calls: vec![],
                stream: frames,
                usage: Some(TokenUsage::default()),
            }),
        }
    }
}

pub(crate) struct ServerLoopHook {
    pub(crate) session_snapshot: Arc<Mutex<SessionLog>>,
}

#[async_trait]
impl LoopHookPort for ServerLoopHook {
    async fn on_pre_step(&self, session: &SessionLog, _turn: u32, _step: u32) -> PreStepAdmission {
        if let Ok(mut guard) = self.session_snapshot.lock() {
            *guard = session.clone();
        }
        PreStepAdmission::Enter
    }
}

pub(crate) fn collect_tool_definitions(host: &dyn ToolHost) -> Vec<ToolDefinition> {
    host.list_tools()
        .into_iter()
        .map(|name| {
            host.tool_definition(&name)
                .unwrap_or_else(|| ToolDefinition::new(name, "server tool", json!({})))
        })
        .collect()
}

pub(crate) fn content_blocks_to_string(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}
