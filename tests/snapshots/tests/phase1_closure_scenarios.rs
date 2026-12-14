//! Phase 1 (v0.3) recorded end-to-end closure scenarios verifying:
//! - HITL approval suspend & resume (`PermissionPresetPolicy` + `ApprovalLedger`)
//! - Live `Volatile` timeout middleware & non-blocking repeat-tool reminders
//! - Zero-copy SQLite `spawn_subagent` & `team_task_*` DAG tools
//! - Live `Volatile` model rebind + Agent-First `LlmSupervisor` doom-loop verdict
//! - Persistent SQLite `ScheduleService` + background Tokio ticker across restart
//! - Strict in-step `ToolPtcDispatch` ordering before `StepEnd` / `TurnEnd`

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_core::agent::loop_driver::{ModelStepOutput, ModelStepRequest, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload,
    SessionPersistencePort, StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_harness::{
    ApprovalDecision, HarnessConfig, HarnessRuntime, ManagedSchedule, PermissionPreset,
    SchedulePersistencePort, ScheduleService,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_schedule::ScheduleSpec;
use agistack_storage_sqlite::{SqliteScheduleStore, SqliteStore, StoredScheduleRow};
use agistack_tools_builtin::BuiltinToolsHost;
use async_trait::async_trait;
use chrono::Utc;
use serde_json::json;
use tempfile::tempdir;

struct ScriptedModel {
    steps: Vec<ModelStepOutput>,
    cursor: AtomicUsize,
}

impl ScriptedModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps,
            cursor: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let idx = self.cursor.fetch_add(1, Ordering::SeqCst);
        Ok(self.steps.get(idx).cloned().unwrap_or(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "done".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        }))
    }
}

struct SqliteSchedulePortAdapter(SqliteScheduleStore);

impl SchedulePersistencePort for SqliteSchedulePortAdapter {
    fn save_schedule(&self, record: &ManagedSchedule) -> CoreResult<()> {
        let now_ms = Utc::now().timestamp_millis();
        let payload_json = serde_json::to_string(&json!({
            "prompt": record.prompt,
            "spec": record.spec,
        }))
        .map_err(|e| CoreError::Storage(e.to_string()))?;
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
        let mut out = Vec::new();
        for row in self.0.list_all()? {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&row.payload_json) {
                if let (Some(prompt), Ok(spec)) = (
                    val.get("prompt").and_then(|v| v.as_str()),
                    serde_json::from_value::<ScheduleSpec>(val["spec"].clone()),
                ) {
                    out.push(ManagedSchedule {
                        id: row.id,
                        scope_id: row.scope_id,
                        title: row.title,
                        prompt: prompt.to_string(),
                        spec,
                        next_fire_at_ms: row.next_fire_at_ms,
                        active: row.active,
                    });
                }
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

#[tokio::test]
async fn snapshot_04_hitl_approval_suspend_and_resume() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("snap4.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store.sessions());
    let builtin = Arc::new(
        BuiltinToolsHost::new(dir.path(), "default").with_sandbox_mode(
            if agistack_tools_builtin::os_confinement_available() {
                agistack_core::SandboxMode::WorkspaceWrite
            } else {
                agistack_core::SandboxMode::DangerFullAccess
            },
        ),
    );

    let bash_args = json!({ "command": "echo hitl_verified" }).to_string();
    let model = Arc::new(ScriptedModel::new(vec![
        // Step 1: attempts bash under workspace_write -> suspends inline in ApprovalBroker.
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-bash-hitl".into(),
                name: "bash".into(),
                raw_arguments: bash_args,
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        // Step 2 (same turn, after inline ApproveOnce executes c-bash-hitl): concludes cleanly.
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Bash ran after human approval.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::WorkspaceWrite,
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model)
        .with_tool_provider(builtin)
        .into_arc();
    harness
        .create_session_header("snap-hitl", None, None, None)
        .await
        .unwrap();

    let h_turn = Arc::clone(&harness);
    let turn_handle = tokio::spawn(async move {
        h_turn
            .send_message_with_attachments_for_tenant(
                "snap-hitl",
                "default",
                "Run shell command",
                None,
                &[],
            )
            .await
    });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let pending = loop {
        let p = harness.list_pending_approvals("snap-hitl");
        if !p.is_empty() {
            break p;
        }
        assert!(tokio::time::Instant::now() < deadline, "approval timed out");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].call_id, "c-bash-hitl");
    assert_eq!(pending[0].tool_name, "bash");

    harness
        .resolve_approval("snap-hitl", "c-bash-hitl", ApprovalDecision::ApproveOnce)
        .await
        .unwrap();
    let resumed = turn_handle.await.unwrap().unwrap();
    assert_eq!(resumed.reason, TurnEndReason::Completed);
    assert_eq!(resumed.turn, 1, "inline approval resumes exact same turn");
    assert_eq!(
        resumed.final_text.as_deref(),
        Some("Bash ran after human approval.")
    );
    assert!(harness.list_pending_approvals("snap-hitl").is_empty());

    let snap_after = harness.snapshot("snap-hitl").await.unwrap();
    assert!(snap_after.pending_hitl_calls.is_empty());
    assert_eq!(
        snap_after.last_turn_end_reason,
        Some(TurnEndReason::Completed)
    );

    let log = harness.load_session("snap-hitl").await.unwrap();
    let saw_bash_output = log.events().iter().any(|ev| {
        matches!(
            &ev.payload,
            SessionEventPayload::ToolResult {
                call_id,
                is_error: false,
                content,
                ..
            } if call_id == "c-bash-hitl" && format!("{content:?}").contains("hitl_verified")
        )
    });
    assert!(saw_bash_output, "approved bash call must emit stdout");
}

struct SlowAndPingHost;

#[async_trait]
impl ToolHost for SlowAndPingHost {
    fn tool_risk(&self, _: &str) -> agistack_core::agent::tool_pipeline::ToolRiskMetadata {
        agistack_core::agent::tool_pipeline::ToolRiskMetadata::read_only()
    }

    // This fixture only sleeps and echoes. A timed-out unclassified tool would
    // instead require reconciliation before the loop may continue.
    fn guarantees_read_only(&self, name: &str) -> bool {
        matches!(name, "slow" | "ping")
    }

    fn list_tools(&self) -> Vec<String> {
        vec!["slow".into(), "ping".into()]
    }

    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        match name {
            "slow" => Some(ToolDefinition::new(
                "slow",
                "Sleeps beyond budget",
                json!({}),
            )),
            "ping" => Some(ToolDefinition::new("ping", "Returns pong", json!({}))),
            _ => None,
        }
    }

    async fn call(&self, tool: &str, _input_json: &str) -> CoreResult<String> {
        if tool == "slow" {
            tokio::time::sleep(Duration::from_millis(260)).await;
        }
        Ok(format!("ok:{tool}"))
    }
}

#[tokio::test]
async fn snapshot_05_timeout_middleware_and_repeat_tool_reminder() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("snap5.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store.sessions());

    let mk_tool = |id: &str, name: &str, raw: &str| ModelStepOutput {
        content: vec![],
        tool_calls: vec![ToolCallSpec {
            call_id: id.into(),
            name: name.into(),
            raw_arguments: raw.into(),
        }],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    };
    let model = Arc::new(ScriptedModel::new(vec![
        mk_tool("c-slow", "slow", "{}"),
        mk_tool("c-ping-1", "ping", r#"{"k":1}"#),
        mk_tool("c-ping-2", "ping", r#"{"k":1}"#),
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Recovered from timeout and repeat nudge.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let cfg = HarnessConfig {
        default_tool_timeout_ms: 80,
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model)
        .with_tool_provider(Arc::new(SlowAndPingHost))
        .into_arc();

    let res = harness
        .send_message("snap-guard", "Exercise timeout and repeat guard", None)
        .await
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);

    let log = harness.load_session("snap-guard").await.unwrap();
    let has_timeout = log.events().iter().any(|ev| {
        matches!(
            &ev.payload,
            SessionEventPayload::ToolResult { call_id, is_error: true, content, .. }
            if call_id == "c-slow" && format!("{content:?}").contains("TOOL_TIMEOUT")
        )
    });
    assert!(has_timeout, "slow tool must fail with TOOL_TIMEOUT");

    let has_reminder = log.events().iter().any(|ev| {
        matches!(
            &ev.payload,
            SessionEventPayload::ToolResult { call_id, content, .. }
            if call_id == "c-ping-2" && format!("{content:?}").contains("<system-reminder>")
        )
    });
    assert!(
        has_reminder,
        "second identical ping must include system-reminder"
    );
}

#[tokio::test]
async fn snapshot_06_subagent_zero_copy_spawn_and_team_dag_tools() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("snap6.db")).unwrap();
    let sessions_concrete = store.sessions();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sessions_concrete.clone());

    let model = Arc::new(ScriptedModel::new(vec![
        // Parent Turn 1: establishes closed turn boundary in SQLite.
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Parent baseline ready.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
        // Parent Turn 2 Step 1: creates team task + spawns zero-copy subagent.
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![
                ToolCallSpec {
                    call_id: "c-task-create".into(),
                    name: "team_task_create".into(),
                    raw_arguments: json!({
                        "id": "dag-1",
                        "subject": "Audit crate",
                        "description": "Verify modules",
                        "write_scopes": ["crates/harness"]
                    })
                    .to_string(),
                },
                ToolCallSpec {
                    call_id: "c-spawn".into(),
                    name: "spawn_subagent".into(),
                    raw_arguments: json!({
                        "prompt": "Summarize workspace status",
                        "role": "auditor"
                    })
                    .to_string(),
                },
            ],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        // Child subagent turn (consumes step index 2): completes cleanly.
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Subagent audit complete.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
        // Parent Turn 2 Step 2 (consumes step index 3): updates task to in_progress.
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-task-upd".into(),
                name: "team_task_update".into(),
                raw_arguments: json!({
                    "id": "dag-1",
                    "expected_revision": 1,
                    "status": "in_progress",
                    "owner_id": "agent-1",
                    "owner_name": "Auditor"
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        // Parent Turn 2 Step 3: finishes cleanly.
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "Team task tracked and subagent finished.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model).into_arc();

    let t1 = harness
        .send_message("parent-s6", "Initialize parent", None)
        .await
        .unwrap();
    assert_eq!(t1.reason, TurnEndReason::Completed);

    let t2 = harness
        .send_message("parent-s6", "Coordinate task and subagent", None)
        .await
        .unwrap();
    assert_eq!(t2.reason, TurnEndReason::Completed);

    let snap = harness.snapshot("parent-s6").await.unwrap();
    assert_eq!(snap.team_tasks.len(), 1);
    assert_eq!(snap.team_tasks[0].id, "dag-1");
    assert_eq!(snap.team_tasks[0].revision, 2);

    let parent_log = harness.load_session("parent-s6").await.unwrap();
    let child_id = parent_log
        .events()
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::SubagentCatalogAdded { entry } => {
                Some(entry.child_session_id.clone())
            }
            _ => None,
        })
        .expect("SubagentCatalogAdded must be recorded in parent log");

    let child_header = sessions_concrete
        .read_header(&child_id)
        .unwrap()
        .expect("child header persisted in SQLite");
    assert_eq!(child_header.parent_session_id.as_deref(), Some("parent-s6"));
    assert!(
        child_header.inherited_event_count > 0,
        "subagent fork must use O(1) zero-copy inherited prefix"
    );
}

struct DoomLoopAndSupervisorModel {
    calls: AtomicUsize,
}

#[async_trait]
impl SurfaceModelPort for DoomLoopAndSupervisorModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "unused".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }

    async fn stream_step(
        &self,
        req: &ModelStepRequest<'_>,
        _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        _cancel: Option<&agistack_core::agent::loop_driver::LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        // When invoked by LlmSupervisor, emit structured submit_supervisor_verdict tool call.
        if req
            .tools
            .iter()
            .any(|t| t.name == "submit_supervisor_verdict")
        {
            return Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "sup-1".into(),
                    name: "submit_supervisor_verdict".into(),
                    raw_arguments: json!({
                        "health": "looping",
                        "next": "escalate",
                        "rationale": "repeated identical ping 3 times without progress"
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            });
        }
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: format!("loop-{n}"),
                name: "ping".into(),
                raw_arguments: r#"{"same":true}"#.into(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        })
    }
}

#[tokio::test]
async fn snapshot_07_live_volatile_model_rebind_and_llm_supervisor() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("snap7.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store.sessions());

    let model_a = Arc::new(ScriptedModel::new(vec![ModelStepOutput {
        content: vec![ContentBlock::Text {
            text: "from-model-a".into(),
        }],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::EndTurn),
        resolved_route: None,
    }]));

    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model_a)
        .with_tool_provider(Arc::new(SlowAndPingHost))
        .into_arc();

    let r1 = harness
        .send_message("snap-rebind", "Hello A", None)
        .await
        .unwrap();
    assert_eq!(r1.final_text.as_deref(), Some("from-model-a"));

    // Hot-swap model live + automatically attach Agent-First LlmSupervisor!
    let model_b = Arc::new(DoomLoopAndSupervisorModel {
        calls: AtomicUsize::new(0),
    });
    harness.rebind_model("anthropic", "claude-live", model_b, true);
    assert_eq!(
        harness.current_provider_model(),
        ("anthropic".to_string(), "claude-live".to_string())
    );

    let r2 = harness
        .send_message("snap-rebind", "Trigger doom loop", None)
        .await
        .unwrap();
    assert_eq!(
        r2.reason,
        TurnEndReason::Aborted,
        "LlmSupervisor must halt repeated doom loop with Aborted"
    );
}

#[tokio::test]
async fn snapshot_08_persistent_sqlite_schedule_background_tick() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("snap8.db");

    // 1. Create a schedule in SQLite and drop the first service (simulating host restart).
    {
        let store = SqliteStore::open(&db_path).unwrap();
        let svc = ScheduleService::with_persistence(Arc::new(SqliteSchedulePortAdapter(
            store.schedules(),
        )))
        .unwrap();
        let created = svc
            .create(
                "sched-sess",
                "Nightly Check".into(),
                "Run diagnostics now".into(),
                ScheduleSpec::After {
                    after_seconds: 1,
                    created_at_utc: Utc::now(),
                },
            )
            .unwrap();
        assert!(created.active && created.next_fire_at_ms.is_some());
    }

    // 2. Reopen SQLite + mount reloaded ScheduleService + start background ticker.
    let store2 = SqliteStore::open(&db_path).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store2.sessions());
    let reloaded_svc =
        ScheduleService::with_persistence(Arc::new(SqliteSchedulePortAdapter(store2.schedules())))
            .unwrap();
    let model = Arc::new(ScriptedModel::new(vec![ModelStepOutput {
        content: vec![ContentBlock::Text {
            text: "Diagnostics healthy.".into(),
        }],
        tool_calls: vec![],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::EndTurn),
        resolved_route: None,
    }]));

    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model).into_arc();

    let h_tick = Arc::clone(&harness);
    let ticker = tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        loop {
            interval.tick().await;
            let now_ms = Utc::now().timestamp_millis();
            for sched in reloaded_svc.due_schedules(now_ms) {
                if reloaded_svc.mark_fired(&sched.id, now_ms).is_none() {
                    continue;
                }
                let prompt = format!("[Scheduled Trigger: {}]\n{}", sched.title, sched.prompt);
                let _ = h_tick.send_message(&sched.scope_id, &prompt, None).await;
            }
        }
    });

    let mut fired = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(log) = harness.load_session("sched-sess").await {
            if log.events().iter().any(|ev| {
                matches!(
                    &ev.payload,
                    SessionEventPayload::TurnEnd {
                        reason: TurnEndReason::Completed,
                        ..
                    }
                )
            }) {
                fired = true;
                break;
            }
        }
    }
    ticker.abort();
    assert!(
        fired,
        "background scheduler ticker must auto-fire persisted SQLite schedule"
    );

    // Verify one-shot schedule is now inactive in SQLite.
    let rows = store2.schedules().list_all().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].active);
}

#[tokio::test]
async fn snapshot_09_ptc_audit_recorded_before_turn_end() {
    let dir = tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("snap9.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(store.sessions());

    let model = Arc::new(ScriptedModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-ptc-order".into(),
                name: "run_code".into(),
                raw_arguments: json!({
                    "program_id": "order-check",
                    "source": "const out = await tools.ping({}); return { out };"
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: None,
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "PTC audit verified in-step.".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
    ]));

    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        default_tool_timeout_ms: 120_000,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model)
        .with_tool_provider(Arc::new(SlowAndPingHost))
        .with_ptc(Arc::new(WasmtimePtcRuntime::new()))
        .into_arc();

    let res = harness
        .send_message("snap-ptc-order", "Run PTC", None)
        .await
        .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);

    let log = harness.load_session("snap-ptc-order").await.unwrap();
    let ptc_seq = log
        .events()
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::ToolPtcDispatch { parent_call_id, .. }
                if parent_call_id == "c-ptc-order" =>
            {
                Some(ev.seq)
            }
            _ => None,
        })
        .expect("ToolPtcDispatch must correlate with LLM ToolCall.call_id");
    let first_step_end = log
        .events()
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::StepEnd { turn: 1, step: 1 } => Some(ev.seq),
            _ => None,
        })
        .expect("StepEnd(1, 1) must exist");
    let turn_end = log
        .events()
        .iter()
        .find_map(|ev| match &ev.payload {
            SessionEventPayload::TurnEnd { turn: 1, .. } => Some(ev.seq),
            _ => None,
        })
        .expect("TurnEnd(1) must exist");

    assert!(
        ptc_seq < first_step_end && ptc_seq < turn_end,
        "ToolPtcDispatch (seq={ptc_seq}) must appear strictly before StepEnd (seq={first_step_end}) and TurnEnd (seq={turn_end})"
    );

    let snap = harness.snapshot("snap-ptc-order").await.unwrap();
    let ptc_card = snap
        .tool_cards
        .iter()
        .find(|c| c.call_id == "c-ptc-order")
        .expect("run_code tool card must exist in projection");
    assert_eq!(
        ptc_card.ptc_dispatches.len(),
        1,
        "projected tool_card.ptc_dispatches must attach ToolPtcDispatch under c-ptc-order"
    );
    assert_eq!(ptc_card.ptc_dispatches[0].name, "ping");
}
