//! Recovery, prefix-reuse, policy-scaling, and AnchoredTokenMeter subset tests
//! split from `compaction_seam/tests.rs` to stay strictly under 500 LoC.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;

use super::tests::{FailingSummarizer, FixedClock, MemPersistence};
use super::*;
use crate::agent::doom_loop::CostBudget;
use crate::agent::loop_driver::{
    AgentLoopDriver, LoopCancellation, ModelStepOutput, ModelStepRequest, NoopLoopHook,
    SurfaceModelPort,
};
use crate::agent::projections::enqueue_session_input;
use crate::agent::session::{
    DerivedRole, EpochHeader, InboxTarget, MessageSource, QueuedInput, StopReason, SurfaceOp,
    TurnEndReason,
};
use crate::agent::tool_pipeline::{ToolExecutionPipeline, ToolStep};
use crate::ports::ToolHost;
use crate::tool_definition::ToolDefinition;

struct EmptyHost;
#[async_trait]
impl ToolHost for EmptyHost {
    fn list_tools(&self) -> Vec<String> {
        vec![]
    }
    async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
        Ok("{}".into())
    }
}

fn seed_pressure_session(session_id: &str, prompt: &str) -> SessionLog {
    let mut session = SessionLog::new(session_id);
    for i in 0..3 {
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: format!("old-{i}"),
                    content: vec![ContentBlock::Text {
                        text: "prior message ".repeat(10),
                    }],
                    source: MessageSource::User,
                },
                i + 1,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
    }
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "new-turn".into(),
            content: vec![ContentBlock::Text {
                text: prompt.into(),
            }],
            source: MessageSource::User,
        },
        10,
    )
    .unwrap();
    session
}

#[test]
fn prefix_reusing_llm_summarizer_receives_system_prompt_and_tool_definitions() {
    struct CapturingModel {
        saw_system: AtomicBool,
        saw_tools: AtomicUsize,
    }

    #[async_trait]
    impl SurfaceModelPort for CapturingModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!("stream_step should be called")
        }

        async fn stream_step(
            &self,
            request: &ModelStepRequest<'_>,
            _on_frame: &(dyn Fn(crate::agent::session::CompactStreamFrame) + Send + Sync),
            _cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            if request
                .messages
                .first()
                .is_some_and(|m| m.role == DerivedRole::System)
            {
                self.saw_system.store(true, Ordering::SeqCst);
            }
            self.saw_tools.store(request.tools.len(), Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "concise checkpoint".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let mut session = SessionLog::new("s-prefix-reuse");
    session
        .append(
            SessionEventPayload::SystemMessage {
                turn: 0,
                step: 0,
                content: vec![ContentBlock::Text {
                    text: "static system prompt".into(),
                }],
                source_id: "preset".into(),
                reset: false,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    for i in 0..4 {
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: format!("u-{i}"),
                    content: vec![ContentBlock::Text {
                        text: "payload ".repeat(40),
                    }],
                    source: MessageSource::User,
                },
                2 + i,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
    }

    let model = Arc::new(CapturingModel {
        saw_system: AtomicBool::new(false),
        saw_tools: AtomicUsize::new(0),
    });
    let header = EpochHeader {
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: None,
        max_tokens: Some(256),
        tool_names: vec!["read".into()],
    };
    let summarizer = Arc::new(PrefixReusingLlmSummarizer {
        model: model.clone(),
        header,
        tools: vec![ToolDefinition::new(
            "read",
            "read file",
            serde_json::json!({}),
        )],
    });

    let store = Arc::new(MemPersistence::default());
    let journal = SyncedSessionJournal::new(store, 0);
    let seam = CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 100,
            pressure_threshold_tokens: 50,
            target_tokens: 30,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 1024,
            ..CompactionPolicy::default()
        },
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer,
        spills: None,
        image_authority: None,
        provider: "test".into(),
        model: "test-model".into(),
        generation_digest: "gen-1".into(),
    };

    let report = futures::executor::block_on(seam.compact_if_needed(
        &mut session,
        &journal,
        Some(1),
        20,
        false,
    ))
    .unwrap();
    assert!(report.stage2_outcome.is_some());
    assert!(model.saw_system.load(Ordering::SeqCst));
    assert_eq!(model.saw_tools.load(Ordering::SeqCst), 1);
    assert_eq!(session.surface().nodes()[0], 0);
}

#[test]
fn failed_compaction_advances_journal_and_closes_turn_cleanly_without_seq_mismatch() {
    let mut session = SessionLog::new("s-fail-cmp");
    for i in 0..4 {
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: format!("u-{i}"),
                    content: vec![ContentBlock::Text {
                        text: "historical context ".repeat(20),
                    }],
                    source: MessageSource::User,
                },
                i + 1,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
    }

    let store = Arc::new(MemPersistence::default());
    let journal = SyncedSessionJournal::new(store.clone(), 0);
    let seam = CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 100,
            pressure_threshold_tokens: 50,
            target_tokens: 20,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 1024,
            ..CompactionPolicy::default()
        },
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer: Arc::new(FailingSummarizer),
        spills: None,
        image_authority: None,
        provider: "test".into(),
        model: "test-model".into(),
        generation_digest: "gen-1".into(),
    };

    let err = futures::executor::block_on(seam.compact_if_needed(
        &mut session,
        &journal,
        Some(1),
        10,
        true,
    ))
    .unwrap_err();
    assert!(err.to_string().contains("summarizer backend unavailable"));
    assert_eq!(
        journal.persisted_len(),
        session.events().len(),
        "journal watermark MUST advance past CompactionStart + CompactionEnd even on Err"
    );
    // Subsequent appends + flush_pending must succeed with zero seq mismatch.
    session
        .append(
            SessionEventPayload::StepEnd { turn: 1, step: 1 },
            11,
            None,
            vec![],
            "gen-1",
            false,
        )
        .unwrap();
    let flushed = futures::executor::block_on(journal.flush_pending(&session)).unwrap();
    assert_eq!(flushed, 1);
    let persisted = futures::executor::block_on(store.load_events("s-fail-cmp")).unwrap();
    assert_eq!(persisted.len(), session.events().len());
}

#[test]
fn overflow_hook_falls_through_on_compaction_error_so_driver_closes_turn() {
    struct OverflowModel;
    #[async_trait]
    impl SurfaceModelPort for OverflowModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Err(CoreError::Llm("context_length_exceeded".into()))
        }
    }

    let mut session = seed_pressure_session("s-overflow-fail", "trigger overflow");
    let store = Arc::new(MemPersistence::default());
    let journal = SyncedSessionJournal::new(store.clone(), 0);
    let seam = Arc::new(CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 10_000,
            pressure_threshold_tokens: 9_000,
            target_tokens: 5_000,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 1024,
            ..CompactionPolicy::default()
        },
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer: Arc::new(FailingSummarizer),
        spills: None,
        image_authority: None,
        provider: "test".into(),
        model: "test-model".into(),
        generation_digest: "gen-1".into(),
    });
    let hook = CompactionLoopHook::new(
        NoopLoopHook,
        seam,
        journal.clone(),
        Arc::new(FixedClock(20)),
    );
    let model = OverflowModel;
    let tools = EmptyHost;
    let pipeline = ToolExecutionPipeline::default();
    let clock = FixedClock(20);
    let driver = AgentLoopDriver {
        model: &model,
        tools: &tools,
        pipeline: &pipeline,
        spill: None,
        hooks: &hook,
        clock: &clock,
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let header = EpochHeader {
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let res = futures::executor::block_on(driver.run_turn(
        &mut session,
        1,
        &header,
        &ToolStep::default(),
        CostBudget::default(),
    ));
    assert!(res.is_err());
    assert!(
        !session.is_in_open_turn(),
        "AgentLoopDriver must close turn with StepEnd + TurnEnd(Error) after failed overflow compaction"
    );
    assert!(matches!(
        session.events().last().map(|e| &e.payload),
        Some(SessionEventPayload::TurnEnd {
            reason: TurnEndReason::Error,
            ..
        })
    ));
    futures::executor::block_on(journal.flush_pending(&session)).unwrap();
    let persisted = futures::executor::block_on(store.load_events("s-overflow-fail")).unwrap();
    assert_eq!(persisted.len(), session.events().len());
}

#[test]
fn proactive_before_model_compaction_error_completes_turn_cleanly_and_allows_fork() {
    struct OkModel;
    #[async_trait]
    impl SurfaceModelPort for OkModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "continued after proactive compaction error".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let mut session = seed_pressure_session("s-proactive-fail", "trigger proactive compaction");
    let store = Arc::new(MemPersistence::default());
    let journal = SyncedSessionJournal::new(store.clone(), 0);
    let seam = Arc::new(CompactionSeam {
        policy: CompactionPolicy {
            max_context_tokens: 200,
            pressure_threshold_tokens: 40,
            target_tokens: 20,
            protect_recent_nodes: 1,
            stage1_inline_bytes: 1024,
            ..CompactionPolicy::default()
        },
        meter: Arc::new(CharEstimateTokenMeter),
        summarizer: Arc::new(FailingSummarizer),
        spills: None,
        image_authority: None,
        provider: "test".into(),
        model: "test-model".into(),
        generation_digest: "gen-1".into(),
    });
    let hook = CompactionLoopHook::new(
        NoopLoopHook,
        seam,
        journal.clone(),
        Arc::new(FixedClock(20)),
    );
    let model = OkModel;
    let tools = EmptyHost;
    let pipeline = ToolExecutionPipeline::default();
    let clock = FixedClock(20);
    let driver = AgentLoopDriver {
        model: &model,
        tools: &tools,
        pipeline: &pipeline,
        spill: None,
        hooks: &hook,
        clock: &clock,
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let header = EpochHeader {
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };

    let res = futures::executor::block_on(driver.run_turn(
        &mut session,
        1,
        &header,
        &ToolStep::default(),
        CostBudget::default(),
    ))
    .expect("transient proactive compaction error must not abort a non-overflowed turn");

    assert_eq!(res.reason, TurnEndReason::Completed);
    assert_eq!(
        res.final_text.as_deref(),
        Some("continued after proactive compaction error")
    );
    assert!(
        !session.is_in_open_turn(),
        "session MUST NOT remain in an open turn after proactive compaction failure"
    );
    assert!(open_compaction(&session).is_none());
    assert!(session.iter_events().any(|e| matches!(
        &e.payload,
        SessionEventPayload::CompactionEnd {
            error: Some(err),
            ..
        } if err == "summarizer_failed"
    )));
    assert!(matches!(
        session.events().last().map(|e| &e.payload),
        Some(SessionEventPayload::TurnEnd {
            reason: TurnEndReason::Completed,
            ..
        })
    ));
    futures::executor::block_on(journal.flush_pending(&session)).unwrap();
    let persisted = futures::executor::block_on(store.load_events("s-proactive-fail")).unwrap();
    assert_eq!(persisted.len(), session.events().len());
    let forked = session
        .fork("s-proactive-fail-fork", None, 30)
        .expect("fork_session MUST succeed after proactive compaction failure");
    assert_eq!(
        forked.inherited_event_count(),
        session.events().len() as u64
    );
    assert_eq!(forked.events().len(), session.events().len() + 1);
}

#[test]
fn compaction_policy_with_context_limit_scales_safely() {
    let base = CompactionPolicy::default();
    assert_eq!(base.with_context_limit(0), base);

    let p32 = base.with_context_limit(32_000);
    assert_eq!(p32.max_context_tokens, 32_000);
    assert_eq!(p32.pressure_threshold_tokens, 24_000);
    assert_eq!(p32.target_tokens, 16_000);
    assert_eq!(p32.protect_recent_nodes, base.protect_recent_nodes);
    assert_eq!(p32.stage1_inline_bytes, base.stage1_inline_bytes);

    let p1 = base.with_context_limit(1);
    assert_eq!(p1.max_context_tokens, 1);
    assert_eq!(p1.pressure_threshold_tokens, 1);
    assert_eq!(p1.target_tokens, 1);

    let pmax = base.with_context_limit(u64::MAX);
    assert_eq!(pmax.max_context_tokens, u64::MAX);
    assert!(pmax.pressure_threshold_tokens >= pmax.target_tokens);
    assert!(pmax.pressure_threshold_tokens <= pmax.max_context_tokens);
}

#[test]
fn anchored_token_meter_falls_back_on_subset_slice_excluding_system_message() {
    let full = vec![
        DerivedModelMessage {
            seq: 0,
            role: DerivedRole::System,
            content: vec![ContentBlock::Text {
                text: "system prompt ".repeat(200),
            }],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
        DerivedModelMessage {
            seq: 1,
            role: DerivedRole::User,
            content: vec![ContentBlock::ImageRef {
                media_id: "img-1".into(),
                mime_type: "image/png".into(),
                offloaded: false,
            }],
            tool_calls: vec![],
            call_id: None,
            is_error: false,
        },
    ];
    let meter = AnchoredTokenMeter::new();
    meter.record_provider_usage_for_surface(1, 2_500, &full);
    assert_eq!(meter.estimate_messages(&full), 2_500);

    // Subset slice omitting seq 0 (SystemMessage) must fall back to CharEstimateTokenMeter
    // instead of applying negative delta against full surface.
    let subset = &full[1..];
    assert_eq!(
        meter.estimate_messages(subset),
        CharEstimateTokenMeter.estimate_messages(subset)
    );
    assert!(meter.estimate_messages(subset) >= ESTIMATED_IMAGE_TOKENS);
}
