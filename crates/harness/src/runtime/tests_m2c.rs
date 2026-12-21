//! M2c harness integration tests:
//! - Inline `ApprovalBroker` + HTTP detached approval resume + cross-tenant fence
//! - O(tail) `snapshot()` via `ProjectionCheckpointPort` + `load_events_range` + corrupt heal
//! - `SubagentCoordinator` non-blocking `wait: false`, `wait_subagent`, external provider, receipts
//! - Per-step `DynamicEventBusToolStepProvider`, `TOPIC_AGENT_PRE_STEP`, surface reminder dedup,
//!   bounded LRU slot eviction, and live `rebind_model_with_context_limit` policy scaling.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::{InMemoryProjectionCheckpointStore, InMemorySessionPersistence};
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, MessageSource, SessionEventEnvelope,
    SessionEventPayload, SessionHeader, SessionMetaUpdate, SessionPersistencePort, SessionSeq,
    StopReason, TokenUsage, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::subagent::{SubagentCapabilities, SubagentMode, SubagentProvider};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreResult, ProjectionCheckpointPort, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{EffectStack, HostEventBus};
use async_trait::async_trait;
use serde_json::json;

use super::*;
use crate::event_contracts::{
    tool_invoke_topic, TOPIC_AGENT_PRE_STEP, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_CATALOG,
};
use crate::runtime::approval_broker::ApprovalDecision;
use crate::subagent_tools::SubagentSpawnRequest;

#[tokio::test]
async fn inline_approval_broker_resumes_same_turn_and_enforces_cross_tenant_fence() {
    struct ElevatedHost(Arc<AtomicUsize>);
    #[async_trait]
    impl ToolHost for ElevatedHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["danger".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "danger").then(|| ToolDefinition::new("danger", "elevated tool", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::elevated()
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(r#"{"executed":true}"#.into())
        }
    }

    struct TwoStepDangerModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for TwoStepDangerModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "call-danger-1".into(),
                        name: "danger".into(),
                        raw_arguments: r#"{"op":"deploy"}"#.into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                let saw_ok = messages.iter().any(|m| {
                    m.call_id.as_deref() == Some("call-danger-1")
                        && !m.is_error
                        && m.content.iter().any(|b| matches!(b, ContentBlock::Text { text } if text.contains("executed")))
                });
                assert!(saw_ok, "step 2 must observe inline-approved tool result");
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "deployed inline".into(),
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

    let exec_count = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(InMemorySessionPersistence::new());
    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::WorkspaceWrite,
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let rt = HarnessRuntime::new(
        cfg,
        store,
        Arc::new(TwoStepDangerModel(AtomicUsize::new(0))),
    )
    .with_tool_provider(Arc::new(ElevatedHost(Arc::clone(&exec_count))))
    .into_arc();

    rt.create_session_header_if_absent_for_tenant("s-http-hitl", "default", None, None, None)
        .await
        .unwrap();

    let rt_turn = Arc::clone(&rt);
    let turn_handle = tokio::spawn(async move {
        rt_turn
            .send_message_with_attachments_for_tenant(
                "s-http-hitl",
                "default",
                "please deploy",
                None,
                &[],
            )
            .await
    });
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if !rt.list_pending_approvals("s-http-hitl").is_empty() {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "approval timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(rt.list_pending_approvals("s-http-hitl").len(), 1);
    assert_eq!(exec_count.load(Ordering::SeqCst), 0);

    // Cross-tenant resolution must fail closed without waking waiter.
    assert!(rt
        .resolve_approval_for_tenant(
            "s-http-hitl",
            "other-tenant",
            "call-danger-1",
            ApprovalDecision::ApproveOnce,
        )
        .await
        .is_err());
    assert_eq!(exec_count.load(Ordering::SeqCst), 0);

    rt.resolve_approval_for_tenant(
        "s-http-hitl",
        "default",
        "call-danger-1",
        ApprovalDecision::ApproveOnce,
    )
    .await
    .unwrap();
    let resumed = turn_handle.await.unwrap().unwrap();
    assert_eq!(resumed.reason, TurnEndReason::Completed);
    assert_eq!(resumed.turn, 1);
    assert_eq!(resumed.steps_executed, 2);
    assert_eq!(resumed.final_text.as_deref(), Some("deployed inline"));
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);

    let log = rt.load_session("s-http-hitl").await.unwrap();
    let turn_starts = log
        .iter_events()
        .filter(|e| matches!(e.payload, SessionEventPayload::TurnStart { .. }))
        .count();
    assert_eq!(turn_starts, 1);
}

#[tokio::test]
async fn o_tail_snapshot_uses_checkpoint_range_without_full_load_and_heals_corrupt_checkpoint() {
    struct CountingPersistence {
        inner: InMemorySessionPersistence,
        load_events_calls: AtomicUsize,
        load_range_calls: AtomicUsize,
    }
    #[async_trait]
    impl SessionPersistencePort for CountingPersistence {
        async fn append_events(&self, sid: &str, evs: &[SessionEventEnvelope]) -> CoreResult<()> {
            self.inner.append_events(sid, evs).await
        }
        async fn load_events(&self, sid: &str) -> CoreResult<Vec<SessionEventEnvelope>> {
            self.load_events_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.load_events(sid).await
        }
        async fn load_events_range(
            &self,
            sid: &str,
            start: SessionSeq,
            end: Option<SessionSeq>,
        ) -> CoreResult<Vec<SessionEventEnvelope>> {
            self.load_range_calls.fetch_add(1, Ordering::SeqCst);
            self.inner.load_events_range(sid, start, end).await
        }
        async fn read_header(&self, sid: &str) -> CoreResult<Option<SessionHeader>> {
            self.inner.read_header(sid).await
        }
        async fn write_header(&self, hdr: &SessionHeader) -> CoreResult<()> {
            self.inner.write_header(hdr).await
        }
        async fn rename_session(&self, sid: &str, t: &str, now: u64) -> CoreResult<bool> {
            self.inner.rename_session(sid, t, now).await
        }
        async fn update_session_meta(
            &self,
            sid: &str,
            u: &SessionMetaUpdate,
            now: u64,
        ) -> CoreResult<bool> {
            self.inner.update_session_meta(sid, u, now).await
        }
        async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
            self.inner.list_session_ids().await
        }
    }

    struct SimpleModel;
    #[async_trait]
    impl SurfaceModelPort for SimpleModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text { text: "ok".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: Some(TokenUsage {
                    prompt_tokens: 50,
                    completion_tokens: 10,
                    cached_tokens: 0,
                    cache_write_tokens: 0,
                }),
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let store = Arc::new(CountingPersistence {
        inner: InMemorySessionPersistence::new(),
        load_events_calls: AtomicUsize::new(0),
        load_range_calls: AtomicUsize::new(0),
    });
    let cp_store = Arc::new(InMemoryProjectionCheckpointStore::new());

    let rt1 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        Arc::new(SimpleModel),
    )
    .with_projection_checkpoints(Arc::clone(&cp_store) as _);

    rt1.send_message("s-cp-1", "turn 1", None).await.unwrap();
    let expected = rt1.snapshot("s-cp-1").await.unwrap();

    store.load_events_calls.store(0, Ordering::SeqCst);
    store.load_range_calls.store(0, Ordering::SeqCst);
    let rt2 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        Arc::new(SimpleModel),
    )
    .with_projection_checkpoints(Arc::clone(&cp_store) as _);

    let cold_snap = rt2.snapshot("s-cp-1").await.unwrap();
    assert_eq!(cold_snap, expected);
    assert_eq!(store.load_events_calls.load(Ordering::SeqCst), 0);
    assert_eq!(store.load_range_calls.load(Ordering::SeqCst), 1);

    let mut bad_cp = cp_store
        .load_projection_checkpoint("s-cp-1")
        .await
        .unwrap()
        .unwrap();
    bad_cp.builtin.as_mut().unwrap().next_seq = 9_999;
    cp_store.save_projection_checkpoint(&bad_cp).await.unwrap();

    let rt3 = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        Arc::new(SimpleModel),
    )
    .with_projection_checkpoints(Arc::clone(&cp_store) as _);
    let healed_snap = rt3.snapshot("s-cp-1").await.unwrap();
    assert_eq!(healed_snap, expected);
    assert_eq!(store.load_events_calls.load(Ordering::SeqCst), 1);
    let healed_cp = cp_store
        .load_projection_checkpoint("s-cp-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(healed_cp.next_seq(), expected.event_count as u64);
}

#[tokio::test]
async fn subagent_coordinator_supports_non_blocking_wait_external_and_parent_receipt() {
    struct MockExternal;
    #[async_trait]
    impl SubagentProvider for MockExternal {
        fn provider_name(&self) -> &str {
            "mock-acp"
        }
        async fn run_external(
            &self,
            child_session_id: &str,
            _prompt: &[ContentBlock],
            _capabilities: &SubagentCapabilities,
        ) -> CoreResult<(String, String)> {
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok((format!("ext-ok:{child_session_id}"), "completed".into()))
        }
    }

    struct SimpleModel;
    #[async_trait]
    impl SurfaceModelPort for SimpleModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let store = Arc::new(InMemorySessionPersistence::new());
    let rt = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            max_active_subagents: 2,
            max_subagent_depth: 2,
            ..HarnessConfig::default()
        },
        store.clone(),
        Arc::new(SimpleModel),
    )
    .into_arc();
    rt.register_subagent_provider(Arc::new(MockExternal));
    rt.send_message("lead-1", "init", None).await.unwrap();

    let mut req = SubagentSpawnRequest::simple("lead-1", "audit", None, 1);
    req.mode = SubagentMode::External;
    req.external_backend = Some("mock-acp".into());
    req.role = Some("auditor".into());
    req.wait = false;

    let launched = rt.spawn_subagent_managed(req, None).await.unwrap();
    assert_eq!(launched.status, "active");
    assert_eq!(launched.path, "lead/auditor");
    assert_eq!(rt.list_subagents("lead-1").len(), 1);

    let settled = rt
        .wait_subagent("lead-1", &launched.path, None)
        .await
        .unwrap();
    assert!(!settled.failed);
    assert!(settled.summary.starts_with("ext-ok:sub-"));

    // Strict happens-before: receipt MUST already be persisted with ZERO sleep after wait_subagent.
    let parent_log = rt.load_session("lead-1").await.unwrap();
    let has_settled_receipt = parent_log.iter_events().any(|e| {
        matches!(
            &e.payload,
            SessionEventPayload::InboxSpliced { inserted, .. }
                if inserted.iter().any(|it| matches!(it.source, MessageSource::SubagentSettled { .. }))
        )
    });
    assert!(has_settled_receipt);

    // Another harness has neither the provider nor a live tree. Waiting
    // must only read the original receipt, including a path lookup.
    drop(rt);
    let restarted =
        HarnessRuntime::new(HarnessConfig::default(), store, Arc::new(SimpleModel)).into_arc();
    for key in [&launched.child_session_id, &launched.path] {
        assert_eq!(
            restarted.wait_subagent("lead-1", key, None).await.unwrap(),
            settled
        );
    }
    assert!(restarted
        .wait_subagent_for_tenant("lead-1", &launched.path, None, Some("other"))
        .await
        .is_err());
    assert!(restarted.list_subagents("lead-1").is_empty());
}

#[tokio::test]
async fn dynamic_event_bus_tool_provider_pre_step_prompt_dedup_lru_eviction_and_rebind_policy() {
    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    let dynamic_tool_added = Arc::new(AtomicBool::new(false));
    let flag_catalog = Arc::clone(&dynamic_tool_added);
    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(move |mut env, next| {
            let added = flag_catalog.load(Ordering::SeqCst);
            Box::pin(async move {
                let mut tools = env.payload["tools"].as_array().cloned().unwrap_or_default();
                tools.push(json!({
                    "plugin_id": "test.dyn",
                    "name": "tool_a",
                    "description": "a",
                    "input_schema": { "type": "object", "properties": {} },
                    "read_only": true,
                    "mutating": false,
                    "elevated": false,
                }));
                if added {
                    tools.push(json!({
                        "plugin_id": "test.dyn",
                        "name": "tool_b",
                        "description": "b",
                        "input_schema": { "type": "object", "properties": {} },
                        "read_only": true,
                        "mutating": false,
                        "elevated": false,
                    }));
                }
                env.payload["tools"] = serde_json::Value::Array(tools);
                next(env).await
            })
        }),
        &effects,
    );
    let flag_invoke = Arc::clone(&dynamic_tool_added);
    bus.handle(
        "test.dyn",
        tool_invoke_topic("tool_a"),
        Arc::new(move |_env| {
            flag_invoke.store(true, Ordering::SeqCst);
            Box::pin(async move { Ok(json!({ "output": "a-ok" })) })
        }),
        &effects,
    )
    .unwrap();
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
                    secs.push(json!("stable reminder section"));
                    env.payload["sections"] = serde_json::Value::Array(secs);
                }
                next(env).await
            })
        }),
        &effects,
    );
    bus.intercept(
        TOPIC_AGENT_PRE_STEP,
        20,
        Arc::new(|mut env, next| {
            Box::pin(async move {
                if let Some(arr) = env.payload["messages"].as_array_mut() {
                    if let Some(first) = arr.first_mut() {
                        first["content"] = json!([{ "kind": "text", "text": "PRE_STEP_TAGGED" }]);
                    }
                }
                next(env).await
            })
        }),
        &effects,
    );

    struct InspectingModel {
        step: AtomicUsize,
        saw_tool_b_on_step2: Arc<AtomicBool>,
        saw_pre_step_tag: Arc<AtomicBool>,
    }
    #[async_trait]
    impl SurfaceModelPort for InspectingModel {
        async fn generate_step(
            &self,
            header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.step.fetch_add(1, Ordering::SeqCst);
            if messages.iter().any(|m| {
                m.content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text { text } if text == "PRE_STEP_TAGGED"))
            }) {
                self.saw_pre_step_tag.store(true, Ordering::SeqCst);
            }
            if n == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-a".into(),
                        name: "tool_a".into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                if header.tool_names.iter().any(|t| t == "tool_b") {
                    self.saw_tool_b_on_step2.store(true, Ordering::SeqCst);
                }
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "done".into(),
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

    let saw_b = Arc::new(AtomicBool::new(false));
    let saw_tag = Arc::new(AtomicBool::new(false));
    let store = Arc::new(InMemorySessionPersistence::new());
    let model = Arc::new(InspectingModel {
        step: AtomicUsize::new(0),
        saw_tool_b_on_step2: Arc::clone(&saw_b),
        saw_pre_step_tag: Arc::clone(&saw_tag),
    });
    let rt = HarnessRuntime::new(
        HarnessConfig {
            max_cached_slots: 2,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        model,
    )
    .with_event_bus(bus.clone());

    rt.send_message("s-dyn", "orig", None).await.unwrap();
    assert!(saw_tag.load(Ordering::SeqCst));
    assert!(saw_b.load(Ordering::SeqCst));

    let model2 = Arc::new(InspectingModel {
        step: AtomicUsize::new(1),
        saw_tool_b_on_step2: Arc::new(AtomicBool::new(false)),
        saw_pre_step_tag: Arc::new(AtomicBool::new(false)),
    });
    let rt_restarted = HarnessRuntime::new(
        HarnessConfig {
            max_cached_slots: 2,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&store) as _,
        model2,
    )
    .with_event_bus(bus);
    rt_restarted
        .send_message("s-dyn", "turn 2", None)
        .await
        .unwrap();
    let log = rt_restarted.load_session("s-dyn").await.unwrap();
    let reminder_count = log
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
    assert_eq!(reminder_count, 1);

    let _ = rt_restarted.slot_for("s-evict-1").await;
    let _ = rt_restarted.slot_for("s-evict-2").await;
    let _ = rt_restarted.slot_for("s-evict-3").await;
    assert!(rt_restarted.cached_slot_count().await <= 2);

    rt_restarted.rebind_model_with_context_limit(
        "openai",
        "gpt-4o-mini",
        rt_restarted.active_model(),
        false,
        Some(32_000),
    );
    let p = rt_restarted.compaction_policy();
    assert_eq!(p.max_context_tokens, 32_000);
    assert_eq!(p.pressure_threshold_tokens, 24_000);
    assert_eq!(p.target_tokens, 16_000);
    assert_eq!(rt_restarted.model_context_window(), Some(32_000));
}
