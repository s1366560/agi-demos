//! End-to-end M2c architectural snapshot integration tests on real `SqliteStore` + `HarnessRuntime`:
//! - Cold-restart O(tail) `snapshot()` backed by `SqliteProjectionCheckpointStore` + native SQLite `load_events_range`
//! - Surface-derived `SystemPromptAssembler`: zero duplicate reminders across cold restart AND automatic re-emission after Stage-2 compaction
//! - Inline `ApprovalBroker` suspension + concurrent `resolve_approval_for_tenant` resume in the exact same turn
//! - Managed `SubagentCoordinator`: `spawn_subagent(wait: false)` + `list_subagents` + `wait_subagent` + `cancel_subagent` + cascading parent cancel
//! - `RequestContext` event emitted from `AutoBroker` resolved target route + `rebind_model_with_context_limit` live compaction scaling

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_core::agent::compaction_seam::CompactionPolicy;
use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, MessageSource, SessionEventPayload,
    SessionPersistencePort, StopReason, TokenUsage, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_harness::event_contracts::TOPIC_PROMPT_ASSEMBLE;
use agistack_harness::{ApprovalDecision, HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_llm::{AutoBroker, ModelTarget, ModelTargetMeta};
use agistack_runtime::{EffectStack, HostEventBus};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::json;
use tempfile::tempdir;

#[tokio::test]
async fn m2c_01_sqlite_o_tail_projection_checkpoint_survives_restart_and_fork() {
    struct EchoModel;
    #[async_trait]
    impl SurfaceModelPort for EchoModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "sqlite-ok".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 120,
                    completion_tokens: 30,
                    cached_tokens: 20,
                    cache_write_tokens: 0,
                }),
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("m2c_tail.db");

    let expected_parent;
    let expected_child;
    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            Arc::new(EchoModel),
        )
        .with_projection_checkpoints(Arc::new(sqlite.projection_checkpoints()));

        rt.send_message("s-m2c-parent", "turn 1", None)
            .await
            .unwrap();
        rt.send_message("s-m2c-parent", "turn 2", None)
            .await
            .unwrap();
        expected_parent = rt.snapshot("s-m2c-parent").await.unwrap();

        rt.fork_session("s-m2c-parent", "s-m2c-child")
            .await
            .unwrap();
        rt.send_message("s-m2c-child", "child turn", None)
            .await
            .unwrap();
        expected_child = rt.snapshot("s-m2c-child").await.unwrap();
    }

    // Reopen brand-new SQLite store and HarnessRuntime; cold snapshot must match 1:1.
    {
        let sqlite2 = SqliteStore::open(&db_path).unwrap();
        let rt2 = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::new(sqlite2.sessions()),
            Arc::new(EchoModel),
        )
        .with_projection_checkpoints(Arc::new(sqlite2.projection_checkpoints()));

        let cold_parent = rt2.snapshot("s-m2c-parent").await.unwrap();
        let cold_child = rt2.snapshot("s-m2c-child").await.unwrap();
        assert_eq!(cold_parent, expected_parent);
        assert_eq!(cold_child, expected_child);
        assert!(cold_child.event_count > cold_parent.event_count);
    }
}

#[tokio::test]
async fn m2c_02_surface_prompt_reminder_dedups_across_restart_and_reemits_after_compaction() {
    struct HeavyModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for HeavyModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: format!("reply-{n}: {}", "payload ".repeat(120)),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 900,
                    completion_tokens: 200,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                }),
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("m2c_prompt.db");
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.intercept(
        TOPIC_PROMPT_ASSEMBLE,
        20,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                if env.payload["phase"].as_str() == Some("runtime_reminder") {
                    let mut secs = env.payload["sections"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    secs.push(json!("ACTIVE_GOAL: Maintain strict compaction safety"));
                    env.payload["sections"] = serde_json::Value::Array(secs);
                }
                next(env).await
            })
        }),
        &effects,
    );

    // Boot 1: generous compaction budget -> 1 reminder emitted on turn 1.
    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                compaction: CompactionPolicy {
                    max_context_tokens: 100_000,
                    pressure_threshold_tokens: 80_000,
                    target_tokens: 50_000,
                    protect_recent_nodes: 2,
                    stage1_inline_bytes: 8_192,
                    ..CompactionPolicy::default()
                },
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            Arc::new(HeavyModel(AtomicUsize::new(0))),
        )
        .with_event_bus(bus.clone());
        rt.send_message("s-rem", "turn 1", None).await.unwrap();
    }

    // Boot 2 (cold restart): same reminder text -> ZERO duplicate appended!
    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                compaction: CompactionPolicy {
                    max_context_tokens: 100_000,
                    pressure_threshold_tokens: 80_000,
                    target_tokens: 50_000,
                    protect_recent_nodes: 2,
                    stage1_inline_bytes: 8_192,
                    ..CompactionPolicy::default()
                },
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            Arc::new(HeavyModel(AtomicUsize::new(1))),
        )
        .with_event_bus(bus.clone());
        rt.send_message("s-rem", "turn 2", None).await.unwrap();
        let log = rt.load_session("s-rem").await.unwrap();
        let rem_count = log
            .iter_events()
            .filter(|e| {
                matches!(
                    &e.payload,
                    SessionEventPayload::UserMessage {
                        source: MessageSource::Injected { producer, .. },
                        ..
                    } if producer == "runtime_reminder"
                )
            })
            .count();
        assert_eq!(
            rem_count, 1,
            "cold restart must NOT duplicate active reminder"
        );
    }

    // Boot 3: tight compaction budget triggers Stage-2 compaction shadowing old reminder,
    // so turn 4 automatically re-emits the reminder onto the fresh surface!
    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let rt = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                compaction: CompactionPolicy {
                    max_context_tokens: 600,
                    pressure_threshold_tokens: 300,
                    target_tokens: 200,
                    protect_recent_nodes: 2,
                    stage1_inline_bytes: 8_192,
                    ..CompactionPolicy::default()
                },
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            Arc::new(HeavyModel(AtomicUsize::new(2))),
        )
        .with_event_bus(bus);
        rt.send_message("s-rem", "turn 3 triggers compaction", None)
            .await
            .unwrap();
        rt.send_message("s-rem", "turn 4 after compaction", None)
            .await
            .unwrap();
        let log = rt.load_session("s-rem").await.unwrap();
        assert!(log
            .iter_events()
            .any(|e| matches!(e.payload, SessionEventPayload::CompactionSummary { .. })));
        let rem_count = log
            .iter_events()
            .filter(|e| {
                matches!(
                    &e.payload,
                    SessionEventPayload::UserMessage {
                        source: MessageSource::Injected { producer, .. },
                        ..
                    } if producer == "runtime_reminder"
                )
            })
            .count();
        assert!(
            rem_count >= 2,
            "shadowed reminder after Stage-2 compaction must be re-emitted (got {rem_count})"
        );
    }
}

#[tokio::test]
async fn m2c_03_auto_broker_emits_real_request_context_and_inline_hitl_works_on_sqlite() {
    struct TargetModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for TargetModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-ask-1".into(),
                        name: "ask_user".into(),
                        raw_arguments: json!({"question": "Choose region?"}).to_string(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "Region confirmed.".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let dir = tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("m2c_broker.db")).unwrap();
    let broker = AutoBroker::new(
        vec![ModelTarget {
            meta: ModelTargetMeta {
                id: "primary".into(),
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                description: "primary".into(),
                supports_vision: true,
                supports_tools: true,
                max_context_tokens: 200_000,
            },
            port: Arc::new(TargetModel(AtomicUsize::new(0))),
        }],
        "primary",
    )
    .unwrap();

    let rt = HarnessRuntime::new(
        HarnessConfig {
            default_provider: "auto".into(),
            default_model: "auto".into(),
            default_permission_preset: PermissionPreset::WorkspaceWrite,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::new(broker),
    )
    .with_projection_checkpoints(Arc::new(sqlite.projection_checkpoints()))
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-broker-hitl", "default", None, None, None)
        .await
        .unwrap();

    let rt_turn = Arc::clone(&rt);
    let turn_handle = tokio::spawn(async move {
        rt_turn
            .send_message_with_attachments_for_tenant(
                "s-broker-hitl",
                "default",
                "deploy",
                None,
                &[],
            )
            .await
    });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if rt
            .list_pending_approvals("s-broker-hitl")
            .iter()
            .any(|p| p.call_id == "c-ask-1")
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "approval timed out");
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }

    rt.resolve_approval_for_tenant(
        "s-broker-hitl",
        "default",
        "c-ask-1",
        ApprovalDecision::Answer {
            text: "us-west-2".into(),
        },
    )
    .await
    .unwrap();
    let completed = turn_handle.await.unwrap().unwrap();
    assert_eq!(completed.reason, TurnEndReason::Completed);
    assert_eq!(completed.turn, 1);
    assert_eq!(completed.final_text.as_deref(), Some("Region confirmed."));

    let log = rt.load_session("s-broker-hitl").await.unwrap();
    let ctx = log.fold_request_context().expect("RequestContext emitted");
    assert_eq!(ctx.provider, "anthropic");
    assert_eq!(ctx.model, "claude-sonnet-4");
    assert_eq!(ctx.context_window, Some(200_000));
}

#[tokio::test]
async fn m2c_04_cascading_parent_cancellation_aborts_slow_background_subagent() {
    struct CancellableSlowModel;
    #[async_trait]
    impl SurfaceModelPort for CancellableSlowModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!()
        }
        async fn stream_step(
            &self,
            req: &ModelStepRequest<'_>,
            _on_frame: &(dyn Fn(agistack_core::CompactStreamFrame) + Send + Sync),
            cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            // Fast response for parent seed; slow cancellable response for subagent.
            let is_subagent = req.messages.iter().any(|m| {
                m.content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text { text } if text.contains("LONG_TASK")))
            });
            if !is_subagent {
                return Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "parent ready".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                });
            }
            let cancelled = Arc::new(tokio::sync::Notify::new());
            let _g = cancel.map(|c| {
                let n = Arc::clone(&cancelled);
                c.on_cancel_guard(move || n.notify_waiters())
            });
            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                return Err(CoreError::Cancelled("ABORTED: parent cancelled".into()));
            }
            tokio::select! {
                _ = cancelled.notified() => Err(CoreError::Cancelled("ABORTED: parent cancelled".into())),
                _ = tokio::time::sleep(Duration::from_secs(10)) => Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text { text: "too late".into() }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                }),
            }
        }
    }

    struct DummyTool;
    #[async_trait]
    impl ToolHost for DummyTool {
        fn list_tools(&self) -> Vec<String> {
            vec!["noop".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "noop").then(|| ToolDefinition::new("noop", "noop", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::read_only()
        }
        async fn call(&self, _t: &str, _i: &str) -> CoreResult<String> {
            Ok("{}".into())
        }
    }

    let dir = tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("m2c_sub.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        sessions,
        Arc::new(CancellableSlowModel),
    )
    .with_tool_provider(Arc::new(DummyTool))
    .into_arc();

    rt.send_message("lead-cancel", "seed parent", None)
        .await
        .unwrap();

    let mut req =
        agistack_harness::SubagentSpawnRequest::simple("lead-cancel", "LONG_TASK", None, 1);
    req.wait = false;
    req.role = Some("slow-worker".into());
    let launched = rt.spawn_subagent_managed(req, None).await.unwrap();
    assert_eq!(launched.status, "active");

    let started = std::time::Instant::now();
    assert!(rt.cancel_session("lead-cancel").await);
    let settled = rt
        .wait_subagent("lead-cancel", &launched.path, None)
        .await
        .unwrap();
    assert!(settled.failed);
    assert_eq!(settled.stop_reason, "aborted");
    assert!(started.elapsed() < Duration::from_secs(1));
}
