//! Core runtime unit tests: QuickJS PTC 3-frame broadcast ordering,
//! mid-turn live steer injection, and EventBus guard ordering.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::projections::AssistantStreamFrame;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload,
    StopReason, TokenUsage, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{ToolRiskMetadata, ToolStep};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EffectStack, HostEventBus};
use async_trait::async_trait;
use serde_json::json;

use super::*;
use crate::event_contracts::TOPIC_TOOLS_PIPELINE;

struct EchoToolHost;
#[async_trait]
impl ToolHost for EchoToolHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["echo".into()]
    }
    fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
        (name == "echo").then(|| {
            ToolDefinition::new(
                "echo",
                "Echo text",
                json!({"type":"object","properties":{"msg":{"type":"string"}}}),
            )
        })
    }
    fn tool_risk(&self, name: &str) -> ToolRiskMetadata {
        if name == "echo" {
            ToolRiskMetadata::read_only()
        } else {
            ToolRiskMetadata::fail_closed()
        }
    }
    async fn call(&self, _tool: &str, input_json: &str) -> CoreResult<String> {
        Ok(input_json.to_string())
    }
}

struct PtcCallingModel(AtomicUsize);
#[async_trait]
impl SurfaceModelPort for PtcCallingModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let step = self.0.fetch_add(1, Ordering::Relaxed);
        if step == 0 {
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "ptc-1".into(),
                    name: "run_code".into(),
                    raw_arguments: json!({
                        "program_id": "prog-1",
                        "source": "const r = await tools.echo({ msg: 'from-wasm' }); return { echoed: r };"
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 40,
                    completion_tokens: 20,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                }),
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        } else {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "PTC completed cleanly.".into(),
                }],
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: "PTC completed cleanly.".into(),
                }],
                usage: Some(TokenUsage {
                    prompt_tokens: 60,
                    completion_tokens: 10,
                    cached_tokens: 30,
                    cache_write_tokens: 0,
                }),
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }
}

#[tokio::test]
async fn harness_executes_quickjs_ptc_and_broadcasts_canonical_three_frames() {
    let store = Arc::new(InMemorySessionPersistence::new());
    let model = Arc::new(PtcCallingModel(AtomicUsize::new(0)));
    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        default_tool_timeout_ms: 120_000,
        ..HarnessConfig::default()
    };

    let harness = HarnessRuntime::new(cfg, store, model)
        .with_tool_provider(Arc::new(EchoToolHost))
        .with_ptc(Arc::new(WasmtimePtcRuntime::new()));

    let mut rx = harness.subscribe();
    let res = harness
        .send_message("sess-ptc-1", "run echo in wasm", None)
        .await
        .unwrap();

    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(res.final_text.as_deref(), Some("PTC completed cleanly."));

    let snap = harness.snapshot("sess-ptc-1").await.unwrap();
    assert_eq!(snap.tool_cards.len(), 1);
    assert_eq!(snap.tool_cards[0].name, "run_code");
    assert!(!snap.tool_cards[0].is_error);

    let mut saw_event = false;
    let mut saw_stream = false;
    let mut saw_proj = false;
    let mut seen_seqs = std::collections::BTreeSet::new();
    let mut saw_step1_result_before_step2_stream = false;
    let mut saw_step1_tool_result = false;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            HarnessEvent::SessionEvent { event, .. } => {
                saw_event = true;
                assert!(
                    seen_seqs.insert(event.seq),
                    "duplicate session event seq {} broadcast",
                    event.seq
                );
                if matches!(
                    event.payload,
                    SessionEventPayload::ToolResult { step: 1, .. }
                ) {
                    saw_step1_tool_result = true;
                }
            }
            HarnessEvent::StreamFrame { frame, .. } => {
                saw_stream = true;
                if matches!(frame, AssistantStreamFrame::Start { step: 2, .. })
                    && saw_step1_tool_result
                {
                    saw_step1_result_before_step2_stream = true;
                }
            }
            HarnessEvent::Projection { .. } => saw_proj = true,
        }
    }
    assert!(saw_event && saw_stream && saw_proj);
    assert!(saw_step1_result_before_step2_stream);
}

#[tokio::test]
async fn live_steer_message_injects_mid_turn_without_deadlocking_slot_lock() {
    struct SteerableModel {
        step: AtomicUsize,
        step1_entered: Arc<tokio::sync::Notify>,
        release_step1: Arc<tokio::sync::Notify>,
        saw_steer_in_step2: Arc<AtomicBool>,
    }
    #[async_trait]
    impl SurfaceModelPort for SteerableModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                self.step1_entered.notify_one();
                self.release_step1.notified().await;
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "step 1 reply".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 100,
                        completion_tokens: 20,
                        cached_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            } else {
                let has_steer = messages.iter().any(|m| {
                    m.content.iter().any(|b| match b {
                        ContentBlock::Text { text } => text.contains("pivot to rust"),
                        _ => false,
                    })
                });
                self.saw_steer_in_step2.store(has_steer, Ordering::SeqCst);
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "steered step 2 reply".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 140,
                        completion_tokens: 25,
                        cached_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let step1_entered = Arc::new(tokio::sync::Notify::new());
    let release_step1 = Arc::new(tokio::sync::Notify::new());
    let saw_steer = Arc::new(AtomicBool::new(false));
    let model = Arc::new(SteerableModel {
        step: AtomicUsize::new(0),
        step1_entered: Arc::clone(&step1_entered),
        release_step1: Arc::clone(&release_step1),
        saw_steer_in_step2: Arc::clone(&saw_steer),
    });
    let store = Arc::new(InMemorySessionPersistence::new());
    let cfg = HarnessConfig {
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, store, model).into_arc();

    let rt_turn = Arc::clone(&harness);
    let turn_handle =
        tokio::spawn(async move { rt_turn.send_message("sess-steer-1", "start", None).await });

    step1_entered.notified().await;
    tokio::time::timeout(
        Duration::from_secs(2),
        harness.steer_message("sess-steer-1", "pivot to rust"),
    )
    .await
    .expect("steer_message must not deadlock against active turn")
    .unwrap();

    release_step1.notify_one();
    let res = turn_handle.await.unwrap().unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(res.steps_executed, 2);
    assert!(saw_steer.load(Ordering::SeqCst));
    assert_eq!(res.final_text.as_deref(), Some("steered step 2 reply"));
}

#[tokio::test]
async fn event_bus_policy_orders_before_permission_and_fs_observation() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("exist.txt"), "hello").unwrap();

    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    bus.intercept(
        TOPIC_TOOLS_PIPELINE,
        10,
        Arc::new(|mut env, _next| {
            Box::pin(async move {
                env.payload["denied_code"] = json!("PLAN_MODE_ACTIVE");
                env.payload["denied_reason"] = json!("blocked by event bus guard");
                Ok(env.payload)
            })
        }),
        &effects,
    );

    struct NoopModel;
    #[async_trait]
    impl SurfaceModelPort for NoopModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text { text: "ok".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let store = Arc::new(InMemorySessionPersistence::new());
    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::ReadOnly,
        default_workspace_root: Some(dir.path().to_path_buf()),
        ..HarnessConfig::default()
    };
    let rt =
        HarnessRuntime::new(cfg, Arc::clone(&store) as _, Arc::new(NoopModel)).with_event_bus(bus);
    rt.create_session_header_if_absent_for_tenant("s-eb-order", "default", None, None, None)
        .await
        .unwrap();

    let step =
        ToolStep::from_definitions(vec![ToolDefinition::new("write", "write", json!({}))], &[])
            .with_risk("write", ToolRiskMetadata::workspace_write());

    struct NoopHost;
    #[async_trait]
    impl ToolHost for NoopHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["write".into()]
        }
        async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
            Ok("{}".into())
        }
    }

    let res = rt
        .pipeline
        .execute_call(
            "s-eb-order",
            &ToolCallSpec {
                call_id: "c1".into(),
                name: "write".into(),
                raw_arguments: json!({"path":"exist.txt","content":"new"}).to_string(),
            },
            &step,
            &NoopHost,
            None,
            None,
        )
        .await;
    assert!(res.is_error);
    assert_eq!(res.error.unwrap().code, "PLAN_MODE_ACTIVE");
}

#[tokio::test]
async fn default_agent_can_run_past_the_legacy_step_limits() {
    struct LongModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for LongModel {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::Relaxed);
            let done = n >= 33;
            Ok(ModelStepOutput {
                content: if done {
                    vec![ContentBlock::Text {
                        text: "done".into(),
                    }]
                } else {
                    vec![]
                },
                tool_calls: if done {
                    vec![]
                } else {
                    vec![ToolCallSpec {
                        call_id: format!("call-{n}"),
                        name: "echo".into(),
                        raw_arguments: json!({"msg":format!("sample {n}")}).to_string(),
                    }]
                },
                usage: None,
                stream: vec![],
                stop_reason: Some(if done {
                    StopReason::EndTurn
                } else {
                    StopReason::ToolUse
                }),
                resolved_route: None,
            })
        }
    }
    let model = Arc::new(LongModel(AtomicUsize::new(0)));
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(InMemorySessionPersistence::new()),
        model.clone(),
    )
    .with_presets(Arc::new(
        crate::preset::PresetCatalog::from_yaml_str(include_str!(
            "../../../../profiles/presets/builtins.yaml"
        ))
        .unwrap(),
    ))
    .with_tool_provider(Arc::new(EchoToolHost));
    let result = harness.send_message("steps", "count", None).await.unwrap();
    assert_eq!(result.reason, TurnEndReason::Completed);
    assert_eq!(model.0.load(Ordering::Relaxed), 34);
}

#[path = "tests_plugin_projections.rs"]
mod plugin_projections;
