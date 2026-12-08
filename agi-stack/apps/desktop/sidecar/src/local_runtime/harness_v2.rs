//! Desktop Sidecar V2 Agent Harness (ADR-0013..0018).
//!
//! Unifies the real Rust agent core inside the Desktop Sidecar:
//! - `SqliteSessionPersistence` (`agistack_session_surface_v1`)
//! - `SqliteSpillStore` (`agistack_spill_v1`) + `SessionSpillTools` (`spill_read` / `spill_grep`)
//! - `WasmtimePtcRuntime` (`quickjs-ng-ptc.wasm`) exposed as the `run_code` tool
//! - Incremental `SessionProjectionRegistry` watermark cache per session
//! - `SidecarToolPresenter` emitting declarative `ToolCardView` variants
//! - `AgentLoopDriver` broadcasting live `AssistantStreamFrame` + `SessionProjectionsSnapshot`

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use agistack_adapters_device::{SqliteSessionPersistence, SqliteSpillStore};
use agistack_adapters_mem::SystemClock;
use agistack_adapters_wasmtime::WasmtimePtcRuntime;
use agistack_core::agent::loop_driver::{
    AgentLoopDriver, LoopHookPort, LoopTurnResult, ModelStepOutput, PreStepAdmission,
    SurfaceModelPort,
};
use agistack_core::agent::projections::{
    enqueue_session_input, AssistantStreamFrame, SessionProjectionRegistry,
    SessionProjectionsSnapshot,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, InboxTarget,
    MessageSource, QueuedInput, SessionLog, SessionPersistencePort, TokenUsage, ToolCallSpec,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::spill_tools::{SessionSpillTools, SpillReadAuthority};
use agistack_core::agent::tool_pipeline::{
    SpillPolicyConfig, ToolCardView, ToolExecutionPipeline, ToolPresenter, ToolStep,
};
use agistack_core::agent::types::{AgentAction, Role, TranscriptEntry};
use agistack_core::agent::{
    project_session_event_to_ws_envelopes, project_stream_frame_to_ws_envelope,
    record_ptc_dispatches, CharEstimateTokenMeter, CompactionLoopHook, CompactionPolicy,
    CompactionSeam, CostBudget, ExtractiveCompactionSummarizer, PtcQuota, PtcRequest,
    PtcRuntimePort, PtcToolCallRecord, SyncedSessionJournal, ToolPtcDispatch,
};
use agistack_core::ports::{Clock, CoreError, CoreResult, LlmPort, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

pub(super) const RUN_CODE_TOOL_NAME: &str = "run_code";
const DEFAULT_SPILL_SCOPE_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct SidecarTurnResult {
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: agistack_core::TurnEndReason,
    pub final_text: Option<String>,
    pub projection: SessionProjectionsSnapshot,
}

/// Pure declarative `ToolPresenter` producing structured `ToolCardView` variants
/// from structural tool names and parsed argument/result payloads.
pub(super) struct SidecarToolPresenter;

impl ToolPresenter for SidecarToolPresenter {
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

/// Composite `ToolHost` wiring base workspace tools alongside `spill_read`,
/// `spill_grep`, and `run_code` (backed by real `WasmtimePtcRuntime`).
struct SidecarCompositeToolHost {
    session_id: String,
    base: Arc<dyn ToolHost>,
    pipeline: Arc<ToolExecutionPipeline>,
    base_step: ToolStep,
    spill: Arc<dyn SpillStorePort>,
    ptc_runtime: WasmtimePtcRuntime,
    session_snapshot: Arc<Mutex<SessionLog>>,
    captured_ptc_records: Arc<Mutex<Vec<PtcToolCallRecord>>>,
}

impl SidecarCompositeToolHost {
    fn run_code_definition() -> ToolDefinition {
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
impl ToolHost for SidecarCompositeToolHost {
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
            let snapshot = self.session_snapshot.lock().ok()?.clone();
            let auth = AllowAuthorizedScope;
            let spill_tools =
                SessionSpillTools::for_authorized_session(&snapshot, self.spill.as_ref(), &auth);
            return spill_tools.tool_definition(tool);
        }
        self.base.tool_definition(tool)
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool == "spill_read" || tool == "spill_grep" {
            let snapshot = self
                .session_snapshot
                .lock()
                .map_err(|_| CoreError::Tool("session snapshot lock poisoned".into()))?
                .clone();
            let auth = AllowAuthorizedScope;
            let spill_tools =
                SessionSpillTools::for_authorized_session(&snapshot, self.spill.as_ref(), &auth);
            return spill_tools.call(tool, input_json).await;
        }
        if tool == RUN_CODE_TOOL_NAME {
            let args: RunCodeArgs = serde_json::from_str(input_json)
                .map_err(|e| CoreError::Tool(format!("invalid run_code arguments: {e}")))?;
            let base_names: BTreeSet<String> = self.base.list_tools().into_iter().collect();
            // Fail-closed: only explicitly requested tools present in the base host
            // (and never recursive `run_code`) are admitted into the PTC sandbox.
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
                Some(self.spill.as_ref()),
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

/// Bridges Sidecar's `Arc<dyn LlmPort>` into `AgentLoopDriver`'s `SurfaceModelPort`.
pub(super) struct LlmPortSurfaceAdapter {
    llm: Arc<dyn LlmPort>,
    tool_defs: Vec<ToolDefinition>,
    call_seq: AtomicU64,
}

impl LlmPortSurfaceAdapter {
    pub(super) fn new(llm: Arc<dyn LlmPort>, tool_defs: Vec<ToolDefinition>) -> Self {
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

fn content_blocks_to_string(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            ContentBlock::SpillPreview { preview, .. } => Some(preview.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

struct SidecarLoopHook {
    session_id: String,
    events: broadcast::Sender<Value>,
    session_snapshot: Arc<Mutex<SessionLog>>,
    frame_seq: AtomicU64,
    clock: Arc<SystemClock>,
}

#[async_trait]
impl LoopHookPort for SidecarLoopHook {
    async fn on_pre_step(&self, session: &SessionLog, _turn: u32, _step: u32) -> PreStepAdmission {
        if let Ok(mut guard) = self.session_snapshot.lock() {
            *guard = session.clone();
        }
        PreStepAdmission::Enter
    }

    fn on_stream_frame(&self, frame: &AssistantStreamFrame) {
        let seq = self.frame_seq.fetch_add(1, Ordering::Relaxed);
        let ts = self.clock.now_ms().max(0) as u64;
        let ws = project_stream_frame_to_ws_envelope(&self.session_id, seq, ts, frame);
        let _ = self.events.send(json!({
            "type": ws.event_type,
            "conversation_id": self.session_id,
            "event_id": ws.event_id,
            "data": ws.payload,
            "assistant_stream_frame": frame,
        }));
    }
}

/// Unified Desktop Sidecar V2 Agent Harness backed by durable SQLite stores,
/// incremental `SessionProjectionRegistry`, and real QuickJS-NG WASM PTC.
pub(super) struct SidecarHarnessV2 {
    persistence: Arc<SqliteSessionPersistence>,
    spill_store: Arc<SqliteSpillStore>,
    projections: Mutex<HashMap<String, SessionProjectionRegistry>>,
    ptc_runtime: WasmtimePtcRuntime,
    compaction_policy: CompactionPolicy,
    events: broadcast::Sender<Value>,
    clock: Arc<SystemClock>,
}

impl SidecarHarnessV2 {
    pub(super) fn open(
        db_path: &Path,
        tenant: &str,
        project: &str,
        account: &str,
        events: broadcast::Sender<Value>,
    ) -> CoreResult<Self> {
        let persistence = Arc::new(SqliteSessionPersistence::open(db_path)?);
        let spill_store = Arc::new(SqliteSpillStore::open_for_authorized_scope(
            db_path,
            tenant,
            project,
            account,
            DEFAULT_SPILL_SCOPE_BYTES,
        )?);
        Ok(Self {
            persistence,
            spill_store,
            projections: Mutex::new(HashMap::new()),
            ptc_runtime: WasmtimePtcRuntime::new(),
            compaction_policy: CompactionPolicy::default(),
            events,
            clock: Arc::new(SystemClock),
        })
    }

    #[cfg(test)]
    pub(super) fn with_compaction_policy(mut self, policy: CompactionPolicy) -> Self {
        self.compaction_policy = policy;
        self
    }

    pub(super) fn open_in_memory(events: broadcast::Sender<Value>) -> CoreResult<Self> {
        Self::open(
            Path::new(":memory:"),
            "local-tenant",
            "local-project",
            "local-account",
            events,
        )
    }

    pub(super) async fn load_projection(
        &self,
        session_id: &str,
    ) -> CoreResult<SessionProjectionsSnapshot> {
        let events = self.persistence.load_events(session_id).await?;
        let log = SessionLog::from_events(session_id, events, 0)?;
        self.project_and_cache(&log)
    }

    fn project_and_cache(&self, session: &SessionLog) -> CoreResult<SessionProjectionsSnapshot> {
        let mut guard = self
            .projections
            .lock()
            .map_err(|_| CoreError::Storage("projection registry lock poisoned".into()))?;
        let registry = guard
            .entry(session.id().to_string())
            .or_insert_with(SessionProjectionRegistry::new);
        registry.snapshot(session)
    }

    pub(super) async fn run_turn(
        &self,
        session_id: &str,
        user_message: &str,
        llm: Arc<dyn LlmPort>,
        base_tools: Arc<dyn ToolHost>,
        header: EpochHeader,
        budget: CostBudget,
    ) -> CoreResult<SidecarTurnResult> {
        let tool_defs = collect_tool_definitions(base_tools.as_ref());
        let adapter = LlmPortSurfaceAdapter::new(llm, tool_defs);
        self.run_turn_with_model(
            session_id,
            user_message,
            &adapter,
            base_tools,
            header,
            budget,
            SpillPolicyConfig::default(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn run_turn_with_model(
        &self,
        session_id: &str,
        user_message: &str,
        model: &dyn SurfaceModelPort,
        base_tools: Arc<dyn ToolHost>,
        header: EpochHeader,
        budget: CostBudget,
        spill_policy: SpillPolicyConfig,
    ) -> CoreResult<SidecarTurnResult> {
        let existing = self.persistence.load_events(session_id).await?;
        let persisted_len = existing.len();
        let mut session = if existing.is_empty() {
            SessionLog::new(session_id)
        } else {
            SessionLog::from_events(session_id, existing, 0)?
        };
        let next_turn = self.project_and_cache(&session)?.current_turn + 1;

        let now = self.clock.now_ms().max(0) as u64;
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: format!("msg-{}", Uuid::new_v4().simple()),
                content: vec![ContentBlock::Text {
                    text: user_message.to_string(),
                }],
                source: MessageSource::User,
            },
            now,
        )?;

        let mut pipeline = ToolExecutionPipeline::new(spill_policy);
        pipeline.add_presenter(Arc::new(SidecarToolPresenter));
        let pipeline = Arc::new(pipeline);

        let base_defs = collect_tool_definitions(base_tools.as_ref());
        let base_step = ToolStep::from_definitions(
            base_defs.clone(),
            &["read", "read_file", "grep", "glob", "list_dir", "search"],
        );
        let mut all_defs = base_defs;
        all_defs.push(SidecarCompositeToolHost::run_code_definition());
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
        let composite_tools = SidecarCompositeToolHost {
            session_id: session_id.to_string(),
            base: base_tools,
            pipeline: Arc::clone(&pipeline),
            base_step,
            spill: Arc::clone(&self.spill_store) as Arc<dyn SpillStorePort>,
            ptc_runtime: self.ptc_runtime.clone(),
            session_snapshot: Arc::clone(&session_snapshot),
            captured_ptc_records: Arc::clone(&captured_ptc_records),
        };
        let inner_hook = SidecarLoopHook {
            session_id: session_id.to_string(),
            events: self.events.clone(),
            session_snapshot,
            frame_seq: AtomicU64::new(1),
            clock: Arc::clone(&self.clock),
        };
        let journal = SyncedSessionJournal::new(
            Arc::clone(&self.persistence) as Arc<dyn SessionPersistencePort>,
            persisted_len,
        );
        let compaction_seam = Arc::new(CompactionSeam {
            policy: self.compaction_policy.clone(),
            meter: Arc::new(CharEstimateTokenMeter),
            summarizer: Arc::new(ExtractiveCompactionSummarizer),
            spills: Some(Arc::clone(&self.spill_store) as Arc<dyn SpillStorePort>),
            image_authority: None,
            provider: header.provider.clone(),
            model: header.model.clone(),
            generation_digest: "sidecar-v2".to_string(),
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
            spill: Some(self.spill_store.as_ref()),
            supervisor: None,
            hooks: &hook,
            clock: self.clock.as_ref(),
            max_steps_per_turn: 12,
        };

        let mut turn_res: LoopTurnResult = driver
            .run_turn(&mut session, next_turn, &header, &full_step, budget)
            .await?;

        // Attach durable `ToolPtcDispatch` audit records to the parent `run_code` call.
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
            record_ptc_dispatches(
                &mut session,
                &parent_call_id,
                &ptc_records,
                ts,
                "sidecar-v2",
            )?;
        }

        journal.flush_pending(&session).await?;
        let delta = &session.events()[persisted_len..];

        for ev in delta {
            for ws in project_session_event_to_ws_envelopes(session_id, ev) {
                let _ = self.events.send(json!({
                    "type": ws.event_type,
                    "conversation_id": session_id,
                    "event_id": ws.event_id,
                    "data": ws.payload,
                }));
            }
        }

        let projection = self.project_and_cache(&session)?;
        let _ = self.events.send(json!({
            "type": "session_projection_snapshot",
            "conversation_id": session_id,
            "data": projection,
        }));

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

        Ok(SidecarTurnResult {
            turn: turn_res.turn,
            steps_executed: turn_res.steps_executed,
            reason: turn_res.reason,
            final_text: turn_res.final_text,
            projection,
        })
    }
}

fn collect_tool_definitions(host: &dyn ToolHost) -> Vec<ToolDefinition> {
    host.list_tools()
        .into_iter()
        .map(|name| {
            host.tool_definition(&name)
                .unwrap_or_else(|| ToolDefinition::new(name, "workspace tool", json!({})))
        })
        .collect()
}
