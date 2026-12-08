//! Zero-key recorded-session golden snapshot gate (P3-3).
//!
//! Runs 4 deterministic scenarios through the real Rust core stack
//! (`AgentLoopDriver`, `ToolExecutionPipeline`, declarative `ToolPresenter`,
//! `SessionSpillTools`, two-stage `CompactionSeam`/`CompactionLoopHook`,
//! `Plan::to_team_task_snapshots`, `TeamTaskBoard::detect_write_scope_overlaps`,
//! `SubagentTree::fork` + `execute_child_turn`, `SessionProjectionRegistry`,
//! and `ws_compat`), mocking only the LLM adapter and clock.
//!
//! Run with `UPDATE_SNAPSHOTS=1` to refresh golden fixtures under
//! `agi-stack/crates/core/tests/snapshots/*.golden.json`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{
    AgentLoopDriver, ModelStepOutput, NoopLoopHook, SurfaceModelPort,
};
use agistack_core::agent::plan::{Plan, PlanStep};
use agistack_core::agent::projections::{
    enqueue_session_input, SessionProjectionRegistry, SessionProjectionsSnapshot,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, InboxTarget, MessageSource,
    QueuedInput, SessionEventEnvelope, SessionEventPayload, SessionLog, SessionPersistencePort,
    TokenUsage, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::spill_tools::{SessionSpillTools, SpillReadAuthority};
use agistack_core::agent::subagent::{
    SubagentActivationSpec, SubagentCapabilities, SubagentMode, SubagentTree,
};
use agistack_core::agent::tool_pipeline::{
    SpillPolicyConfig, ToolCardView, ToolExecutionPipeline, ToolPresenter, ToolStep,
};
use agistack_core::agent::{
    project_session_event_to_ws_envelopes, CharEstimateTokenMeter, CompactionLoopHook,
    CompactionPolicy, CompactionSeam, CostBudget, ExtractiveCompactionSummarizer,
    SyncedSessionJournal,
};
use agistack_core::ports::{Clock, CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use futures::executor::block_on;
use serde::Serialize;
use serde_json::{json, Value};

struct StepClock {
    now_ms: AtomicI64,
}

impl StepClock {
    fn starting_at(start_ms: i64) -> Self {
        Self {
            now_ms: AtomicI64::new(start_ms),
        }
    }
}

impl Clock for StepClock {
    fn now_ms(&self) -> i64 {
        self.now_ms.fetch_add(10, Ordering::SeqCst)
    }
}

#[derive(Default)]
struct MemPersistence {
    sessions: Mutex<BTreeMap<String, Vec<SessionEventEnvelope>>>,
}

#[async_trait]
impl SessionPersistencePort for MemPersistence {
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        self.sessions
            .lock()
            .unwrap()
            .entry(session_id.to_owned())
            .or_default()
            .extend_from_slice(events);
        Ok(())
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
        Ok(self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .cloned()
            .unwrap_or_default())
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
        Ok(self.sessions.lock().unwrap().keys().cloned().collect())
    }
}

#[derive(Default)]
struct MemSpill {
    blobs: Mutex<BTreeMap<String, Arc<str>>>,
}

#[async_trait]
impl SpillStorePort for MemSpill {
    async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
        self.blobs
            .lock()
            .unwrap()
            .insert(format!("{session_id}:{spill_id}"), Arc::from(content));
        Ok(())
    }

    async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
        Ok(self
            .blobs
            .lock()
            .unwrap()
            .get(&format!("{session_id}:{spill_id}"))
            .cloned())
    }
}

struct AllowSpill;
#[async_trait]
impl SpillReadAuthority for AllowSpill {
    async fn permits(&self, _session_id: &str, _spill_id: &str) -> CoreResult<bool> {
        Ok(true)
    }
}

struct SnapshotPresenter;
impl ToolPresenter for SnapshotPresenter {
    fn present_result(
        &self,
        name: &str,
        args: &Value,
        output_json: &str,
        _is_error: bool,
    ) -> Option<ToolCardView> {
        let parsed = serde_json::from_str::<Value>(output_json).ok();
        match name {
            "bash" => Some(ToolCardView::Terminal {
                title: "bash".into(),
                command: args
                    .get("command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into(),
                exit_code: Some(0),
            }),
            "spill_grep" => Some(ToolCardView::Search {
                title: "spill_grep".into(),
                query: args
                    .get("pattern")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into(),
                hit_count: parsed
                    .as_ref()
                    .and_then(|v| v.get("matches").and_then(Value::as_array).map(Vec::len))
                    .unwrap_or(1),
            }),
            "edit" => Some(ToolCardView::Diff {
                title: "edit".into(),
                path: args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("file")
                    .into(),
                added_lines: parsed
                    .as_ref()
                    .and_then(|v| v.get("added_lines").and_then(Value::as_u64))
                    .unwrap_or(0) as usize,
                removed_lines: parsed
                    .as_ref()
                    .and_then(|v| v.get("removed_lines").and_then(Value::as_u64))
                    .unwrap_or(0) as usize,
            }),
            _ => Some(ToolCardView::Generic {
                title: name.into(),
                summary: Some(output_json.chars().take(80).collect()),
            }),
        }
    }
}

struct RecordingModel {
    steps: Mutex<VecDeque<CoreResult<ModelStepOutput>>>,
    recorded_requests: Mutex<Vec<Vec<DerivedModelMessage>>>,
}

impl RecordingModel {
    fn new(steps: Vec<CoreResult<ModelStepOutput>>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
            recorded_requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<Vec<DerivedModelMessage>> {
        self.recorded_requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl SurfaceModelPort for RecordingModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.recorded_requests
            .lock()
            .unwrap()
            .push(messages.to_vec());
        self.steps
            .lock()
            .unwrap()
            .pop_front()
            .expect("scripted step available")
    }
}

struct SnapshotTools {
    spill: Arc<MemSpill>,
    session_ref: Arc<Mutex<SessionLog>>,
}

#[async_trait]
impl ToolHost for SnapshotTools {
    fn list_tools(&self) -> Vec<String> {
        vec![
            "bash".into(),
            "edit".into(),
            "read".into(),
            "spill_grep".into(),
        ]
    }

    fn tool_definition(&self, tool: &str) -> Option<ToolDefinition> {
        Some(ToolDefinition::new(tool, "snapshot tool", json!({})))
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        if tool == "spill_grep" {
            let snap = self.session_ref.lock().unwrap().clone();
            let auth = AllowSpill;
            let st = SessionSpillTools::for_authorized_session(&snap, self.spill.as_ref(), &auth);
            return st.call(tool, input_json).await;
        }
        match tool {
            "bash" => {
                let mut lines: Vec<String> =
                    (1..=40).map(|i| format!("build log line {i}")).collect();
                lines.push("ERROR snapshot_gate_marker: assertion failed at line 41".into());
                Ok(lines.join("\n"))
            }
            "edit" => Ok(json!({ "added_lines": 7, "removed_lines": 2 }).to_string()),
            "read" => Ok(json!({ "ok": true, "path": "src/lib.rs" }).to_string()),
            other => Err(CoreError::Tool(format!("unexpected tool {other}"))),
        }
    }
}

#[derive(Serialize)]
struct CanonicalScenarioSnapshot {
    scenario: String,
    request_step_count: usize,
    request_roles_per_step: Vec<Vec<String>>,
    cold_reload_matches: bool,
    ws_event_types: Vec<String>,
    projection: SessionProjectionsSnapshot,
}

fn snapshot_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("snapshots")
}

fn assert_golden_snapshot(name: &str, snapshot: &CanonicalScenarioSnapshot) {
    let dir = snapshot_dir();
    let path = dir.join(format!("{name}.golden.json"));
    let actual = format!(
        "{}\n",
        serde_json::to_string_pretty(snapshot).expect("serialize golden snapshot")
    );
    if std::env::var("UPDATE_SNAPSHOTS").as_deref() == Ok("1") {
        std::fs::create_dir_all(&dir).expect("create snapshot dir");
        std::fs::write(&path, &actual).expect("write golden snapshot");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "Missing golden snapshot {} ({e}). Run UPDATE_SNAPSHOTS=1 cargo test -p agistack-core --test recorded_session_snapshots",
            path.display()
        )
    });
    assert_eq!(
        actual,
        expected,
        "Golden snapshot drift in {}",
        path.display()
    );
}

fn base_header(tools: &[&str]) -> EpochHeader {
    EpochHeader {
        provider: "snapshot-mock".into(),
        model: "deterministic-v1".into(),
        reasoning_effort: None,
        max_tokens: Some(4096),
        tool_names: tools.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn role_summary(requests: &[Vec<DerivedModelMessage>]) -> Vec<Vec<String>> {
    requests
        .iter()
        .map(|msgs| msgs.iter().map(|m| format!("{:?}", m.role)).collect())
        .collect()
}

#[test]
fn snapshot_01_multi_tool_spill_and_cards() {
    block_on(async {
        let clock = StepClock::starting_at(1_700_000_000_000);
        let spill = Arc::new(MemSpill::default());
        let mut session = SessionLog::new("snap-multi-tool");
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: "msg-1".into(),
                content: vec![ContentBlock::Text {
                    text: "Run bash, grep spill, and patch file.".into(),
                }],
                source: MessageSource::User,
            },
            clock.now_ms() as u64,
        )
        .unwrap();

        let session_ref = Arc::new(Mutex::new(session.clone()));
        let tools = SnapshotTools {
            spill: Arc::clone(&spill),
            session_ref: Arc::clone(&session_ref),
        };
        let model = RecordingModel::new(vec![
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "call-bash-1".into(),
                    name: "bash".into(),
                    raw_arguments: json!({ "command": "cargo test" }).to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 120,
                    completion_tokens: 15,
                    cached_tokens: 0,
                }),
            }),
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "call-grep-2".into(),
                    name: "spill_grep".into(),
                    raw_arguments: json!({
                        "spill_id": "spill-call-bash-1",
                        "pattern": "snapshot_gate_marker"
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 180,
                    completion_tokens: 20,
                    cached_tokens: 60,
                }),
            }),
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "call-edit-3".into(),
                    name: "edit".into(),
                    raw_arguments: json!({ "path": "src/lib.rs" }).to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 210,
                    completion_tokens: 18,
                    cached_tokens: 90,
                }),
            }),
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "Fixed assertion in src/lib.rs.".into(),
                }],
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "Fixed assertion in src/lib.rs.".into(),
                }],
                usage: Some(TokenUsage {
                    prompt_tokens: 240,
                    completion_tokens: 12,
                    cached_tokens: 120,
                }),
            }),
        ]);

        struct SnapshotHook {
            session_ref: Arc<Mutex<SessionLog>>,
        }
        #[async_trait]
        impl agistack_core::agent::loop_driver::LoopHookPort for SnapshotHook {
            async fn on_pre_step(
                &self,
                session: &SessionLog,
                _turn: u32,
                _step: u32,
            ) -> agistack_core::agent::loop_driver::PreStepAdmission {
                *self.session_ref.lock().unwrap() = session.clone();
                agistack_core::agent::loop_driver::PreStepAdmission::Enter
            }
        }

        let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig {
            max_inline_bytes: 140,
        });
        pipeline.add_presenter(Arc::new(SnapshotPresenter));
        let defs: Vec<_> = tools
            .list_tools()
            .into_iter()
            .map(|n| ToolDefinition::new(n, "tool", json!({})))
            .collect();
        let step = ToolStep::from_definitions(defs, &["read", "spill_grep"]);
        let hook = SnapshotHook { session_ref };

        let driver = AgentLoopDriver {
            model: &model,
            tools: &tools,
            pipeline: &pipeline,
            spill: Some(spill.as_ref()),
            supervisor: None,
            hooks: &hook,
            clock: &clock,
            max_steps_per_turn: 8,
        };

        let header = base_header(&["bash", "edit", "read", "spill_grep"]);
        let turn = driver
            .run_turn(&mut session, 1, &header, &step, CostBudget::rounds(8))
            .await
            .expect("turn succeeds");
        assert_eq!(turn.reason, TurnEndReason::Completed);

        let mut reg_live = SessionProjectionRegistry::new();
        let proj_live = reg_live.snapshot(&session).unwrap();
        let reloaded =
            SessionLog::from_events("snap-multi-tool", session.events().to_vec(), 0).unwrap();
        let mut reg_cold = SessionProjectionRegistry::new();
        let proj_cold = reg_cold.snapshot(&reloaded).unwrap();

        let ws_event_types: Vec<String> = session
            .events()
            .iter()
            .flat_map(|ev| project_session_event_to_ws_envelopes("snap-multi-tool", ev))
            .map(|ws| ws.event_type)
            .collect();

        let snapshot = CanonicalScenarioSnapshot {
            scenario: "multi_tool_spill_and_cards".into(),
            request_step_count: model.requests().len(),
            request_roles_per_step: role_summary(&model.requests()),
            cold_reload_matches: proj_live == proj_cold,
            ws_event_types,
            projection: proj_live,
        };
        assert!(snapshot.cold_reload_matches);
        assert_golden_snapshot("multi_tool_spill_and_cards", &snapshot);
    });
}

#[test]
fn snapshot_02_compaction_overflow_recovery() {
    block_on(async {
        let clock = Arc::new(StepClock::starting_at(1_700_000_100_000));
        let persistence = Arc::new(MemPersistence::default());
        let spill = Arc::new(MemSpill::default());
        let mut session = SessionLog::new("snap-compaction");
        enqueue_session_input(
            &mut session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: "msg-cmp".into(),
                content: vec![ContentBlock::Text {
                    text: "Inspect logs and recover from overflow.".into(),
                }],
                source: MessageSource::User,
            },
            clock.now_ms() as u64,
        )
        .unwrap();

        let session_ref = Arc::new(Mutex::new(session.clone()));
        let tools = SnapshotTools {
            spill: Arc::clone(&spill),
            session_ref,
        };
        let model = RecordingModel::new(vec![
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c-bash-big".into(),
                    name: "bash".into(),
                    raw_arguments: json!({ "command": "dump huge logs" }).to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage::default()),
            }),
            Err(CoreError::Llm(
                "400 context_length_exceeded: max prompt tokens exceeded".into(),
            )),
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "Recovered cleanly after two-stage compaction.".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 90,
                    completion_tokens: 14,
                    cached_tokens: 0,
                }),
            }),
        ]);

        let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig {
            max_inline_bytes: 16_384,
        });
        pipeline.add_presenter(Arc::new(SnapshotPresenter));
        let defs: Vec<_> = tools
            .list_tools()
            .into_iter()
            .map(|n| ToolDefinition::new(n, "tool", json!({})))
            .collect();
        let step = ToolStep::from_definitions(defs, &["read"]);

        let journal = SyncedSessionJournal::new(
            Arc::clone(&persistence) as Arc<dyn SessionPersistencePort>,
            0,
        );
        let seam = Arc::new(CompactionSeam {
            policy: CompactionPolicy {
                max_context_tokens: 100_000,
                pressure_threshold_tokens: 100_000,
                target_tokens: 40,
                protect_recent_nodes: 0,
                stage1_inline_bytes: 120,
            },
            meter: Arc::new(CharEstimateTokenMeter),
            summarizer: Arc::new(ExtractiveCompactionSummarizer),
            spills: Some(Arc::clone(&spill) as Arc<dyn SpillStorePort>),
            image_authority: None,
            provider: "snapshot-mock".into(),
            model: "deterministic-v1".into(),
            generation_digest: "snapshot-v1".into(),
        });
        let hook = CompactionLoopHook::new(
            NoopLoopHook,
            seam,
            journal.clone(),
            Arc::clone(&clock) as Arc<dyn Clock>,
        );

        let driver = AgentLoopDriver {
            model: &model,
            tools: &tools,
            pipeline: &pipeline,
            spill: Some(spill.as_ref()),
            supervisor: None,
            hooks: &hook,
            clock: clock.as_ref(),
            max_steps_per_turn: 6,
        };

        let header = base_header(&["bash"]);
        let turn = driver
            .run_turn(&mut session, 1, &header, &step, CostBudget::rounds(6))
            .await
            .expect("compaction recovery succeeds");
        assert_eq!(turn.reason, TurnEndReason::Completed);
        journal.flush_pending(&session).await.unwrap();

        let loaded = persistence.load_events("snap-compaction").await.unwrap();
        let reloaded = SessionLog::from_events("snap-compaction", loaded, 0).unwrap();
        let mut reg_live = SessionProjectionRegistry::new();
        let proj_live = reg_live.snapshot(&session).unwrap();
        let mut reg_cold = SessionProjectionRegistry::new();
        let proj_cold = reg_cold.snapshot(&reloaded).unwrap();

        let ws_event_types: Vec<String> = session
            .events()
            .iter()
            .flat_map(|ev| project_session_event_to_ws_envelopes("snap-compaction", ev))
            .map(|ws| ws.event_type)
            .collect();

        let snapshot = CanonicalScenarioSnapshot {
            scenario: "compaction_overflow_recovery".into(),
            request_step_count: model.requests().len(),
            request_roles_per_step: role_summary(&model.requests()),
            cold_reload_matches: proj_live == proj_cold,
            ws_event_types,
            projection: proj_live,
        };
        assert!(snapshot.cold_reload_matches);
        assert_golden_snapshot("compaction_overflow_recovery", &snapshot);
    });
}

#[test]
fn snapshot_03_subagent_fork_and_write_scope_warning() {
    block_on(async {
        let clock = StepClock::starting_at(1_700_000_200_000);
        let mut parent = SessionLog::new("snap-team-lead");
        let mut plan = Plan::new();
        plan.append(PlanStep::new("t-loop", "Update core loop", vec![]))
            .unwrap();
        plan.append(PlanStep::new("t-comp", "Update compaction seam", vec![]))
            .unwrap();
        let mut tasks = plan.to_team_task_snapshots();
        tasks[0].write_scopes = vec!["agi-stack/crates/core/src/agent".into()];
        tasks[1].write_scopes = vec!["agi-stack/crates/core/src/agent/compaction_seam.rs".into()];
        for t in tasks {
            parent
                .append(
                    SessionEventPayload::TeamTaskUpdated { snapshot: t },
                    clock.now_ms() as u64,
                    None,
                    vec![],
                    "snapshot-v1",
                    false,
                )
                .unwrap();
        }

        let mut tree = SubagentTree::new("snap-team-lead").with_capacity_limit(4);
        let boundary_seq = parent.events().last().map_or(0, |e| e.seq);
        let child_path = tree
            .fork(
                &mut parent,
                SubagentActivationSpec {
                    name: "worker-1".into(),
                    label: "Code reviewer".into(),
                    mode: SubagentMode::Fork,
                    parent_path: None,
                    preset_id: Some("builtin:workspace-verifier".into()),
                    boundary_seq: Some(boundary_seq),
                    external_backend: None,
                    capabilities: SubagentCapabilities {
                        allowed_tools: vec!["read".into()],
                        max_steps: 4,
                        writable_scopes: vec![],
                    },
                },
                boundary_seq,
                clock.now_ms() as u64,
            )
            .unwrap();

        let spill = Arc::new(MemSpill::default());
        let tools = SnapshotTools {
            spill: Arc::clone(&spill),
            session_ref: Arc::new(Mutex::new(parent.clone())),
        };
        let child_model = RecordingModel::new(vec![
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "child-read-1".into(),
                    name: "read".into(),
                    raw_arguments: json!({ "path": "src/lib.rs" }).to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 50,
                    completion_tokens: 10,
                    cached_tokens: 0,
                }),
            }),
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "Child review verified.".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 65,
                    completion_tokens: 8,
                    cached_tokens: 20,
                }),
            }),
        ]);

        let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
        pipeline.add_presenter(Arc::new(SnapshotPresenter));
        let defs = vec![ToolDefinition::new("read", "read tool", json!({}))];
        let step = ToolStep::from_definitions(defs, &["read"]);
        let header = base_header(&["read", "edit", "bash"]);
        let settled = tree
            .execute_child_turn(
                "lead",
                &mut parent,
                &child_path,
                vec![ContentBlock::Text {
                    text: "Review src/lib.rs read-only".into(),
                }],
                &header,
                &child_model,
                &tools,
                &pipeline,
                &step,
                Some(spill.as_ref()),
                None,
                &clock,
                CostBudget::rounds(4),
            )
            .await
            .expect("child turn succeeds");
        assert!(settled.summary.contains("Child review verified."));

        let mut reg_live = SessionProjectionRegistry::new();
        let proj_live = reg_live.snapshot(&parent).unwrap();
        let reloaded =
            SessionLog::from_events("snap-team-lead", parent.events().to_vec(), 0).unwrap();
        let mut reg_cold = SessionProjectionRegistry::new();
        let proj_cold = reg_cold.snapshot(&reloaded).unwrap();

        let ws_event_types: Vec<String> = parent
            .events()
            .iter()
            .flat_map(|ev| project_session_event_to_ws_envelopes("snap-team-lead", ev))
            .map(|ws| ws.event_type)
            .collect();

        let snapshot = CanonicalScenarioSnapshot {
            scenario: "subagent_fork_and_write_scope_warning".into(),
            request_step_count: child_model.requests().len(),
            request_roles_per_step: role_summary(&child_model.requests()),
            cold_reload_matches: proj_live == proj_cold,
            ws_event_types,
            projection: proj_live,
        };
        assert!(snapshot.cold_reload_matches);
        assert_eq!(snapshot.projection.write_scope_warnings.len(), 1);
        assert_golden_snapshot("subagent_fork_and_write_scope_warning", &snapshot);
    });
}
