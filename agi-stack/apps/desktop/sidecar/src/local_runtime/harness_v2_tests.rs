//! Executable end-to-end vertical-slice tests for `SidecarHarnessV2`:
//! `AgentLoopDriver` -> `SqliteSessionPersistence` -> `SqliteSpillStore` (`spill_grep`)
//! -> real `WasmtimePtcRuntime` (`quickjs-ng-ptc.wasm` via `run_code`)
//! -> incremental `SessionProjectionRegistry` -> HTTP routes & cold reload parity.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_adapters_mem::ScriptedLlm;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, TokenUsage, ToolCallSpec,
    TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolCardView};
use agistack_core::agent::{CostBudget, ToolCardStatus};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use tokio::sync::broadcast;
use tower::ServiceExt;
use uuid::Uuid;

use super::harness_v2::{SidecarHarnessV2, RUN_CODE_TOOL_NAME};
use super::{harness_v2_routes, LocalRuntimeState, LocalToolHost};
use agistack_adapters_device::SqliteCheckpointStore;
use agistack_core::agent::types::AgentAction;

struct VerticalSliceTools;

#[async_trait]
impl ToolHost for VerticalSliceTools {
    fn list_tools(&self) -> Vec<String> {
        vec!["bash".into(), "read".into()]
    }

    fn tool_definition(&self, tool: &str) -> Option<ToolDefinition> {
        Some(ToolDefinition::new(
            tool,
            "vertical slice test tool",
            json!({}),
        ))
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        match tool {
            "bash" => {
                let mut lines: Vec<String> = (1..=45).map(|i| format!("log line {i}")).collect();
                lines.push("TRACEBACK: sidecar_v2_gate:77".into());
                Ok(json!({
                    "exit_code": 0,
                    "stdout": lines.join("\n"),
                })
                .to_string())
            }
            "read" => {
                let args: serde_json::Value =
                    serde_json::from_str(input_json).unwrap_or_else(|_| json!({}));
                Ok(json!({
                    "path": args["path"],
                    "lines": 12,
                })
                .to_string())
            }
            _ => Ok(json!({ "ok": true }).to_string()),
        }
    }
}

struct MultiStepVerticalModel {
    step: AtomicUsize,
}

#[async_trait]
impl SurfaceModelPort for MultiStepVerticalModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let idx = self.step.fetch_add(1, Ordering::SeqCst);
        match idx {
            // Step 1: run bash producing oversized output -> triggers SqliteSpillStore spill.
            0 => Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c-bash-1".into(),
                    name: "bash".into(),
                    raw_arguments: json!({ "command": "cargo test" }).to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 100,
                    completion_tokens: 20,
                    cached_tokens: 0,
                }),
            }),
            // Step 2: grep the spilled output via SessionSpillTools (`spill_grep`).
            1 => Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c-spill-2".into(),
                    name: "spill_grep".into(),
                    raw_arguments: json!({
                        "spill_id": "spill-c-bash-1",
                        "pattern": "sidecar_v2_gate"
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 140,
                    completion_tokens: 25,
                    cached_tokens: 40,
                }),
            }),
            // Step 3: run ES2023 Promise.all inside real quickjs-ng-ptc.wasm via `run_code`.
            2 => {
                // Verify spill_grep returned the traceback line in the tool observation.
                let saw_traceback = messages.iter().any(|m| {
                    m.content.iter().any(|b| match b {
                        ContentBlock::Text { text } => text.contains("sidecar_v2_gate"),
                        _ => false,
                    })
                });
                assert!(
                    saw_traceback,
                    "step 2 spill_grep must surface spilled traceback"
                );
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-ptc-3".into(),
                        name: RUN_CODE_TOOL_NAME.into(),
                        raw_arguments: json!({
                            "source": "const batch = await Promise.all([tools.read({ path: 'a.rs' }), tools.read({ path: 'b.rs' })]); return { files: batch.map(b => b.path), totalLines: batch.reduce((s, b) => s + b.lines, 0) };",
                            "allowed_tools": ["read"]
                        })
                        .to_string(),
                    }],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 180,
                        completion_tokens: 35,
                        cached_tokens: 80,
                    }),
                })
            }
            // Step 4: verify run_code result and stream final answer.
            _ => {
                let saw_ptc = messages.iter().any(|m| {
                    m.content.iter().any(|b| match b {
                        ContentBlock::Text { text } => text.contains("\"totalLines\":24"),
                        _ => false,
                    })
                });
                assert!(
                    saw_ptc,
                    "step 3 quickjs-ng run_code result must reach step 4"
                );
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "Sidecar V2 slice verified: spill + quickjs-ng PTC complete.".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![
                        CompactStreamFrame::TextDelta {
                            text: "Sidecar V2 slice verified: ".into(),
                        },
                        CompactStreamFrame::TextDelta {
                            text: "spill + quickjs-ng PTC complete.".into(),
                        },
                    ],
                    usage: Some(TokenUsage {
                        prompt_tokens: 200,
                        completion_tokens: 18,
                        cached_tokens: 100,
                    }),
                })
            }
        }
    }
}

#[tokio::test]
async fn sidecar_harness_v2_vertical_slice_spill_ptc_projection_and_cold_reload() {
    let dir = std::env::temp_dir().join(format!("agistack-harness-v2-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("session-surface-v2.db");

    let (tx, mut rx) = broadcast::channel(128);
    let harness = SidecarHarnessV2::open(
        &db_path,
        "local-tenant",
        "local-project",
        "local-account",
        tx.clone(),
    )
    .expect("open file-backed SidecarHarnessV2");

    let model = MultiStepVerticalModel {
        step: AtomicUsize::new(0),
    };
    let tools: Arc<dyn ToolHost> = Arc::new(VerticalSliceTools);
    let header = EpochHeader {
        provider: "sidecar-v2".into(),
        model: "vertical-slice-test".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["bash".into(), "read".into()],
    };

    let result = harness
        .run_turn_with_model(
            "conv-slice-1",
            "Run tests, inspect spilled traceback, and aggregate files via PTC.",
            &model,
            tools,
            header,
            CostBudget::rounds(10),
            SpillPolicyConfig {
                max_inline_bytes: 160,
            },
        )
        .await
        .expect("run vertical slice turn");

    assert_eq!(result.turn, 1);
    assert_eq!(result.steps_executed, 4);
    assert_eq!(result.reason, TurnEndReason::Completed);
    assert_eq!(
        result.final_text.as_deref(),
        Some("Sidecar V2 slice verified: spill + quickjs-ng PTC complete.")
    );

    // Declarative ToolCardViews emitted for Terminal, Search, and QuickJS PTC!
    let cards = &result.projection.tool_cards;
    assert_eq!(cards.len(), 3);
    assert!(matches!(
        cards[0].view,
        Some(ToolCardView::Terminal { ref command, .. }) if command == "cargo test"
    ));
    assert_eq!(cards[0].status, ToolCardStatus::Succeeded);
    assert!(matches!(
        cards[1].view,
        Some(ToolCardView::Search { ref query, .. }) if query == "sidecar_v2_gate"
    ));
    assert_eq!(cards[2].name, RUN_CODE_TOOL_NAME);
    assert_eq!(
        cards[2].ptc_dispatches.len(),
        2,
        "run_code card must embed nested QuickJS-NG PTC tool dispatches"
    );
    assert!(result.projection.total_usage.prompt_tokens >= 620);

    // Live broadcast bus received streaming deltas and projection snapshot.
    let mut emitted_types = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let Some(t) = ev.get("type").and_then(|v| v.as_str()) {
            emitted_types.push(t.to_string());
        }
    }
    assert!(emitted_types.iter().any(|t| t == "text_delta"));
    assert!(emitted_types.iter().any(|t| t == "act"));
    assert!(emitted_types.iter().any(|t| t == "observe"));
    assert!(emitted_types
        .iter()
        .any(|t| t == "session_projection_snapshot"));

    // Cold reload from a brand-new SidecarHarnessV2 on the same SQLite DB must
    // yield a byte-for-byte identical SessionProjectionsSnapshot!
    drop(harness);
    let (tx2, _) = broadcast::channel(16);
    let reopened = SidecarHarnessV2::open(
        &db_path,
        "local-tenant",
        "local-project",
        "local-account",
        tx2,
    )
    .expect("reopen SidecarHarnessV2");
    let reloaded_projection = reopened
        .load_projection("conv-slice-1")
        .await
        .expect("cold-reload projection");
    assert_eq!(result.projection, reloaded_projection);

    let _ = std::fs::remove_dir_all(&dir);
}

struct DowngradeDuringModel {
    state: std::sync::Weak<LocalRuntimeState>,
    tenant: String,
}

#[async_trait]
impl agistack_core::ports::LlmPort for DowngradeDuringModel {
    async fn extract_memory(
        &self,
        _: &agistack_core::Episode,
    ) -> CoreResult<agistack_core::ports::MemoryDraft> {
        unreachable!("no memory extraction in this fixture")
    }

    async fn decide(
        &self,
        _: &str,
        _: u64,
        _: &[agistack_core::agent::types::TranscriptEntry],
        tools: &[String],
    ) -> CoreResult<AgentAction> {
        assert!(
            tools.is_empty(),
            "unapproved plan must not advertise workspace tools"
        );
        self.state
            .upgrade()
            .unwrap()
            .session_store
            .connection()
            .unwrap()
            .execute(
                "UPDATE desktop_tenant_memberships SET role='viewer'
             WHERE user_id='local-user' AND tenant_id=?1",
                [&self.tenant],
            )
            .unwrap();
        Ok(AgentAction::Finish {
            answer: "late provider response".into(),
        })
    }
}

#[tokio::test]
async fn sidecar_harness_v2_http_routes_expose_projection_and_v2_turn() {
    let dir = std::env::temp_dir().join(format!("agistack-harness-http-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    std::fs::write(dir.join("hello.txt"), "hello sidecar v2\n").expect("write fixture");

    let checkpoint_db = dir.join("checkpoints.db");
    let session_db = dir.join("sessions.db");
    let checkpoints = Arc::new(
        SqliteCheckpointStore::open(&checkpoint_db.to_string_lossy()).expect("checkpoints"),
    );
    let tool_host = LocalToolHost::new(&dir).expect("local tool host");
    let session_store = super::DesktopSessionStore::open(&session_db).expect("session store");
    let state = Arc::new(
        LocalRuntimeState::new(
            dir.clone(),
            tool_host,
            checkpoints,
            "test-token".into(),
            session_store,
        )
        .expect("state"),
    );
    *state.test_llm_override.lock().unwrap() =
        Some(Arc::new(ScriptedLlm::new(vec![AgentAction::Finish {
            answer: "HTTP V2 turn ok".into(),
        }])));

    let v2_db = dir.join("v2-sessions.db");
    let reopen = || {
        Arc::new(
            SidecarHarnessV2::open(
                &v2_db,
                "local-test",
                "local-test",
                "local-test",
                state.events.clone(),
            )
            .unwrap(),
        )
    };
    *state.harness_v2.lock().unwrap() = reopen();
    let now = chrono::Utc::now().timestamp_millis();
    let primary = state
        .session_store
        .create_local_session("v2-fixture-primary".into(), false, now)
        .unwrap();
    let peer = state
        .session_store
        .create_local_session("v2-fixture-peer".into(), false, now)
        .unwrap();
    let workspace = primary.context;
    {
        let db = state.session_store.connection().unwrap();
        db.execute_batch(
            "INSERT INTO desktop_users SELECT 'fixture-peer','peer@example.test','Peer',
               auth_method,status,created_at_ms,updated_at_ms FROM desktop_users WHERE id='local-user';
             INSERT INTO desktop_tenant_memberships SELECT 'fixture-peer',tenant_id,'viewer',status,
               created_at_ms FROM desktop_tenant_memberships WHERE user_id='local-user';
             INSERT INTO desktop_workspace_contexts SELECT 'fixture-peer',tenant_id,project_id,revision,
               updated_at_ms FROM desktop_workspace_contexts WHERE user_id='local-user';",
        ).unwrap();
        db.execute(
            "UPDATE desktop_user_sessions SET user_id='fixture-peer' WHERE id=?1",
            [&peer.session.session_id],
        )
        .unwrap();
    }
    let mut conversation = super::LocalConversation {
        id: "conv-http-v2".into(),
        project_id: workspace.project_id.clone(),
        tenant_id: workspace.tenant_id.clone(),
        title: "Scoped V2 fixture".into(),
        workspace_id: None,
        capability_mode: super::ConversationCapabilityMode::Work,
        current_mode: super::ConversationRunMode::Plan,
        created_at: super::now_iso(),
        updated_at: super::now_iso(),
    };
    state
        .session_store
        .insert_conversation(&conversation)
        .unwrap();
    conversation.id = "fixture-other-project".into();
    conversation.project_id = "other-project".into();
    state
        .session_store
        .insert_conversation(&conversation)
        .unwrap();
    let router = harness_v2_routes::router()
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            super::require_user_session,
        ))
        .with_state(Arc::clone(&state));
    let mut shared_events = state.events.subscribe();
    let mut build = conversation.clone();
    build.id = "fixture-approved-run-only".into();
    build.project_id = workspace.project_id;
    build.current_mode = super::ConversationRunMode::Build;
    state.session_store.insert_conversation(&build).unwrap();

    for (verb, id, token, body, expected) in [
        ("GET", "conv-http-v2", None, None, StatusCode::UNAUTHORIZED),
        (
            "GET",
            "missing-v2-conversation",
            Some("v2-fixture-primary"),
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            "GET",
            "fixture-other-project",
            Some("v2-fixture-primary"),
            None,
            StatusCode::FORBIDDEN,
        ),
        (
            "POST",
            "fixture-other-project",
            Some("v2-fixture-primary"),
            Some(json!({"message":"fixture"})),
            StatusCode::FORBIDDEN,
        ),
        (
            "POST",
            "conv-http-v2",
            Some("v2-fixture-primary"),
            Some(json!({"message":"fixture","tenant_id":"other-tenant"})),
            StatusCode::FORBIDDEN,
        ),
        (
            "POST",
            "conv-http-v2",
            Some("v2-fixture-peer"),
            Some(json!({"message":"fixture"})),
            StatusCode::FORBIDDEN,
        ),
        (
            "POST",
            "fixture-approved-run-only",
            Some("v2-fixture-primary"),
            Some(json!({"message":"fixture"})),
            StatusCode::CONFLICT,
        ),
    ] {
        let suffix = if verb == "POST" {
            "v2-turn"
        } else {
            "projection"
        };
        let mut req = Request::builder()
            .method(verb)
            .uri(format!("/api/v1/agent/conversations/{id}/{suffix}"));
        if let Some(token) = token {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let response = router
            .clone()
            .oneshot(
                req.body(body.map(|v| Body::from(v.to_string())).unwrap_or_default())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected, "{verb} {id}");
    }
    let turn_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations/conv-http-v2/v2-turn")
                .header("authorization", "Bearer v2-fixture-primary")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "message": "Say hello from V2 harness" }).to_string(),
                ))
                .unwrap(),
        )
        .await
        .expect("v2-turn response");
    assert_eq!(turn_resp.status(), StatusCode::OK);
    let turn_bytes = axum::body::to_bytes(turn_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let turn_json: serde_json::Value = serde_json::from_slice(&turn_bytes).unwrap();
    assert_eq!(turn_json["final_text"], "HTTP V2 turn ok");
    assert_eq!(turn_json["projection"]["session_id"], "conv-http-v2");
    assert_eq!(turn_json["projection"]["current_turn"], 1);

    *state.harness_v2.lock().unwrap() = reopen();
    let proj_resp = router
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/agent/conversations/conv-http-v2/projection")
                .header("authorization", "Bearer v2-fixture-primary")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .expect("projection response");
    assert_eq!(proj_resp.status(), StatusCode::OK);
    let proj_bytes = axum::body::to_bytes(proj_resp.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let proj_json: serde_json::Value = serde_json::from_slice(&proj_bytes).unwrap();
    assert_eq!(proj_json, turn_json["projection"]);

    let peer_projection = router
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/conversations/conv-http-v2/projection")
                .header("authorization", "Bearer v2-fixture-peer")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(peer_projection.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(peer_projection.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let peer_json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(peer_json["session_id"], "conv-http-v2");
    assert_eq!(peer_json["event_count"], 0);
    assert!(!turn_json.to_string().contains("desktop-v2-scope:"));
    assert!(matches!(
        shared_events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));

    *state.test_llm_override.lock().unwrap() = Some(Arc::new(DowngradeDuringModel {
        state: Arc::downgrade(&state),
        tenant: workspace.tenant_id,
    }));
    let denied = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations/conv-http-v2/v2-turn")
                .header("authorization", "Bearer v2-fixture-primary")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"message":"synthetic model completion"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let bytes = axum::body::to_bytes(denied.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("late provider response"));
    let terminal = router
        .oneshot(
            Request::builder()
                .uri("/api/v1/agent/conversations/conv-http-v2/projection")
                .header("authorization", "Bearer v2-fixture-primary")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(terminal.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(terminal.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["current_turn"], 2);
    assert_eq!(
        value["last_turn_end_reason"],
        serde_json::to_value(TurnEndReason::Error).unwrap()
    );
    assert!(!value.to_string().contains("late provider response"));
    assert!(matches!(
        shared_events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

struct OverflowRecoveringModel {
    calls: AtomicUsize,
}

#[async_trait]
impl SurfaceModelPort for OverflowRecoveringModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        match idx {
            0 => Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "c-big-1".into(),
                    name: "bash".into(),
                    raw_arguments: json!({ "command": "dump logs" }).to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage::default()),
            }),
            // Step 2 first attempt simulates provider context_length_exceeded error!
            1 => Err(agistack_core::CoreError::Llm(
                "400 context_length_exceeded: maximum context length reached".into(),
            )),
            // Retry after CompactionSeam Stage-1 + Stage-2 advances surface must succeed!
            _ => {
                let compacted = messages.iter().any(|m| {
                    m.content.iter().any(|b| match b {
                        ContentBlock::Text { text } => text.contains("Compacted history summary"),
                        ContentBlock::SpillPreview { .. } => true,
                        _ => false,
                    })
                });
                assert!(
                    compacted,
                    "overflow recovery retry must receive Stage-1/Stage-2 compacted surface"
                );
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "Recovered from overflow via two-stage compaction.".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: Some(TokenUsage::default()),
                })
            }
        }
    }
}

#[tokio::test]
async fn sidecar_harness_v2_recovers_from_context_overflow_via_two_stage_compaction() {
    let dir = std::env::temp_dir().join(format!("agistack-harness-cmp-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db_path = dir.join("session-surface-cmp.db");
    let (tx, _) = broadcast::channel(64);
    let harness = SidecarHarnessV2::open(
        &db_path,
        "local-tenant",
        "local-project",
        "local-account",
        tx,
    )
    .expect("open harness")
    .with_compaction_policy(agistack_core::CompactionPolicy {
        max_context_tokens: 100_000,
        pressure_threshold_tokens: 100_000, // Force recovery via on_request_error overflow path
        target_tokens: 40,
        protect_recent_nodes: 0,
        stage1_inline_bytes: 120,
    });

    let model = OverflowRecoveringModel {
        calls: AtomicUsize::new(0),
    };
    let tools: Arc<dyn ToolHost> = Arc::new(VerticalSliceTools);
    let header = EpochHeader {
        provider: "sidecar-v2".into(),
        model: "overflow-test".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["bash".into()],
    };
    let res = harness
        .run_turn_with_model(
            "conv-cmp-1",
            "Run noisy command and recover on overflow.",
            &model,
            tools,
            header,
            CostBudget::rounds(6),
            // Keep inline during tool execution so Stage-1 pruner spills it during overflow!
            SpillPolicyConfig {
                max_inline_bytes: 16_384,
            },
        )
        .await
        .expect("turn must recover after overflow");
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(
        res.final_text.as_deref(),
        Some("Recovered from overflow via two-stage compaction.")
    );
    assert!(res.projection.interrupted_compaction.is_none());
    assert_eq!(model.calls.load(Ordering::SeqCst), 3);

    // Cold reload verifies durable consistency after mid-turn compaction flushes.
    let reloaded = harness
        .load_projection("conv-cmp-1")
        .await
        .expect("reload compacted projection");
    assert_eq!(res.projection, reloaded);

    let _ = std::fs::remove_dir_all(&dir);
}
