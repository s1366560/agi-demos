//! Executable tests for M2c Core loop behaviors:
//! 1. Mid-stream cancellation persists `AssistantMessage { interrupted: true }` with coalesced
//!    visible Text blocks (and skips empty AssistantMessage when zero deltas arrived).
//! 2. Rolling parallel tool pool via `buffer_unordered` completes fast tool #4 before slow tool #1
//!    while emitting `ToolResult`s in deterministic original index order.
//! 3. Per-step `ToolStepProvider` refreshes tool catalog on step 2 & emits `RequestHeader { Change }`.
//! 4. Mutable `on_pre_step` rewrites batch & sets `RequestHeader.starts_series = true` (`Series`),
//!    and `Reject` cleanly aborts before `StepStart`.
//! 5. `RequestContext` records real `ResolvedModelRoute` and deduplicates until changed.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use agistack_core::ports::{Clock, CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::{
    enqueue_session_input, AgentLoopDriver, CompactStreamFrame, ContentBlock, CostBudget,
    DerivedModelMessage, EpochHeader, HeaderReason, InboxTarget, LoopCancellation, LoopHookPort,
    MessageSource, ModelStepOutput, ModelStepRequest, NoopLoopHook, PreStepAdmission, QueuedInput,
    RequestContext, ResolvedModelRoute, SessionEventPayload, SessionLog, StaticToolStepProvider,
    StopReason, SurfaceModelPort, ToolCallSpec, ToolExecutionPipeline, ToolStep, ToolStepProvider,
    TurnEndReason, TurnRunOptions,
};
use async_trait::async_trait;
use serde_json::json;

struct FixedClock(i64);
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}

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

struct YieldN(usize);
impl Future for YieldN {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 == 0 {
            Poll::Ready(())
        } else {
            self.0 -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[test]
fn mid_stream_abort_persists_interrupted_assistant_message_and_skips_when_empty() {
    struct StreamingAbortModel {
        emit_deltas: bool,
    }
    #[async_trait]
    impl SurfaceModelPort for StreamingAbortModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!()
        }
        async fn stream_step(
            &self,
            _req: &ModelStepRequest<'_>,
            on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
            cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            if self.emit_deltas {
                on_frame(CompactStreamFrame::ThinkingDelta {
                    text: "analyzing ".into(),
                });
                on_frame(CompactStreamFrame::TextDelta {
                    text: "partial ".into(),
                });
                on_frame(CompactStreamFrame::TextDelta {
                    text: "answer".into(),
                });
                on_frame(CompactStreamFrame::ToolCallDelta {
                    call_id: "partial-tc".into(),
                    name: Some("bash".into()),
                    delta: "{".into(),
                });
            }
            if let Some(c) = cancel {
                c.cancel();
            }
            Err(CoreError::Cancelled("ABORTED: user cancelled".into()))
        }
    }

    let header = EpochHeader {
        provider: "test".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let pipe = ToolExecutionPipeline::default();
    let step = ToolStep::default();
    let provider = StaticToolStepProvider(&step);

    // Case 1: partial deltas arrived -> AssistantMessage { interrupted: true } persisted on surface.
    let mut s1 = SessionLog::new("s-abort-partial");
    enqueue_session_input(
        &mut s1,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text { text: "go".into() }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let cancel1 = LoopCancellation::new();
    let model1 = StreamingAbortModel { emit_deltas: true };
    let driver1 = AgentLoopDriver {
        model: &model1,
        tools: &EmptyHost,
        pipeline: &pipe,
        spill: None,
        hooks: &NoopLoopHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let res1 = futures::executor::block_on(driver1.run_turn_with_options(
        &mut s1,
        TurnRunOptions {
            turn: 1,
            header: &header,
            tool_step_provider: &provider,
            budget: CostBudget::default(),
            cancel: Some(&cancel1),
            max_parallel_tool_calls: 4,
            generation_digest: "g1",
            context_window: None,
        },
    ))
    .unwrap();
    assert_eq!(res1.reason, TurnEndReason::Aborted);
    assert_eq!(res1.final_text.as_deref(), Some("partial answer"));
    let interrupted_msg = s1.iter_events().find_map(|e| match &e.payload {
        SessionEventPayload::AssistantMessage {
            content,
            tool_calls,
            interrupted,
            usage,
            ..
        } if *interrupted => Some((content.clone(), tool_calls.clone(), usage.clone())),
        _ => None,
    });
    let (content, tool_calls, usage) = interrupted_msg.expect("interrupted AssistantMessage");
    assert!(tool_calls.is_empty());
    assert!(usage.is_none());
    assert_eq!(
        content,
        vec![ContentBlock::Text {
            text: "partial answer".into()
        }]
    );

    // Case 2: zero deltas arrived -> NO empty AssistantMessage appended.
    let mut s2 = SessionLog::new("s-abort-empty");
    enqueue_session_input(
        &mut s2,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text { text: "go".into() }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let cancel2 = LoopCancellation::new();
    let model2 = StreamingAbortModel { emit_deltas: false };
    let driver2 = AgentLoopDriver {
        model: &model2,
        tools: &EmptyHost,
        pipeline: &pipe,
        spill: None,
        hooks: &NoopLoopHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let res2 = futures::executor::block_on(driver2.run_turn_with_options(
        &mut s2,
        TurnRunOptions {
            turn: 1,
            header: &header,
            tool_step_provider: &provider,
            budget: CostBudget::default(),
            cancel: Some(&cancel2),
            max_parallel_tool_calls: 4,
            generation_digest: "g1",
            context_window: None,
        },
    ))
    .unwrap();
    assert_eq!(res2.reason, TurnEndReason::Aborted);
    assert!(res2.final_text.is_none());
    assert!(!s2
        .iter_events()
        .any(|e| matches!(e.payload, SessionEventPayload::AssistantMessage { .. })));
}

#[test]
fn rolling_buffer_unordered_pool_avoids_hol_blocking_and_preserves_output_order() {
    struct RollingHost {
        completion_order: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait]
    impl ToolHost for RollingHost {
        fn guarantees_read_only(&self, name: &str) -> bool {
            name == "probe"
        }
        fn list_tools(&self) -> Vec<String> {
            vec!["probe".into()]
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            Ok("{}".into())
        }
        async fn call_with_cancel(
            &self,
            call_id: &str,
            _tool: &str,
            input_json: &str,
            _cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ToolResult> {
            let parsed: serde_json::Value = serde_json::from_str(input_json).unwrap();
            let yields = parsed["yields"].as_u64().unwrap_or(0) as usize;
            YieldN(yields).await;
            self.completion_order
                .lock()
                .unwrap()
                .push(call_id.to_string());
            Ok(ToolResult::text(format!(r#"{{"id":"{call_id}"}}"#)))
        }
    }

    struct FourCallModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for FourCallModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![
                        // With parallel_cap = 2:
                        // c1 starts slow (20 yields), c2 finishes fast (0 yields),
                        // freeing a slot so c3 (0 yields) and c4 (0 yields) BOTH finish BEFORE c1!
                        // Old chunks(2).join_all() would block c3 & c4 behind c1.
                        ToolCallSpec {
                            call_id: "c1".into(),
                            name: "probe".into(),
                            raw_arguments: r#"{"yields":20}"#.into(),
                        },
                        ToolCallSpec {
                            call_id: "c2".into(),
                            name: "probe".into(),
                            raw_arguments: r#"{"yields":0}"#.into(),
                        },
                        ToolCallSpec {
                            call_id: "c3".into(),
                            name: "probe".into(),
                            raw_arguments: r#"{"yields":0}"#.into(),
                        },
                        ToolCallSpec {
                            call_id: "c4".into(),
                            name: "probe".into(),
                            raw_arguments: r#"{"yields":0}"#.into(),
                        },
                    ],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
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

    let completion_order = Arc::new(Mutex::new(Vec::new()));
    let host = RollingHost {
        completion_order: Arc::clone(&completion_order),
    };
    let model = FourCallModel(AtomicUsize::new(0));
    let pipe = ToolExecutionPipeline::default();
    let step = ToolStep::from_definitions(
        vec![ToolDefinition::new("probe", "probe", json!({}))],
        &["probe"],
    );
    let provider = StaticToolStepProvider(&step);
    let header = EpochHeader {
        provider: "test".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["probe".into()],
    };
    let mut session = SessionLog::new("s-rolling");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text { text: "run".into() }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let driver = AgentLoopDriver {
        model: &model,
        tools: &host,
        pipeline: &pipe,
        spill: None,
        hooks: &NoopLoopHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let res = futures::executor::block_on(driver.run_turn_with_options(
        &mut session,
        TurnRunOptions {
            turn: 1,
            header: &header,
            tool_step_provider: &provider,
            budget: CostBudget::default(),
            cancel: None,
            max_parallel_tool_calls: 2,
            generation_digest: "g1",
            context_window: None,
        },
    ))
    .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);

    // Proof of rolling pool (no head-of-line blocking): c4 finished BEFORE slow c1.
    let order = completion_order.lock().unwrap().clone();
    let pos_c1 = order.iter().position(|id| id == "c1").unwrap();
    let pos_c4 = order.iter().position(|id| id == "c4").unwrap();
    assert!(
        pos_c4 < pos_c1,
        "rolling buffer_unordered must finish c4 before slow c1: order={order:?}"
    );

    // Proof of deterministic session log ordering: ToolResults appear strictly as c1, c2, c3, c4.
    let result_ids: Vec<String> = session
        .iter_events()
        .filter_map(|e| match &e.payload {
            SessionEventPayload::ToolResult { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(result_ids, vec!["c1", "c2", "c3", "c4"]);
}

#[test]
fn per_step_tool_provider_mutable_pre_step_and_request_context_route_recording() {
    struct DynamicProvider;
    #[async_trait]
    impl ToolStepProvider for DynamicProvider {
        async fn resolve_tool_step(
            &self,
            _session: &SessionLog,
            _turn: u32,
            step: u32,
        ) -> CoreResult<ToolStep> {
            let mut defs = vec![ToolDefinition::new("read", "read", json!({}))];
            if step >= 2 {
                defs.push(ToolDefinition::new("write", "write", json!({})));
            }
            Ok(ToolStep::from_definitions(defs, &["read"]))
        }
    }

    struct RewritingHook;
    #[async_trait]
    impl LoopHookPort for RewritingHook {
        async fn on_pre_step(
            &self,
            _session: &SessionLog,
            _turn: u32,
            step: u32,
            batch: &[QueuedInput],
            _tool_step: &ToolStep,
        ) -> CoreResult<PreStepAdmission> {
            if step == 1 {
                let mut rewritten = batch.to_vec();
                rewritten[0].content = vec![ContentBlock::Text {
                    text: "REWRITTEN_BY_PRE_STEP".into(),
                }];
                Ok(PreStepAdmission::replace(rewritten, true))
            } else {
                Ok(PreStepAdmission::enter())
            }
        }
    }

    struct RoutedModel(Mutex<VecDeque<ModelStepOutput>>);
    #[async_trait]
    impl SurfaceModelPort for RoutedModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let mut q = self.0.lock().unwrap();
            let out = q.pop_front().unwrap();
            // Step 1 must observe the rewritten user prompt!
            if q.len() == 1 {
                let saw_rewritten = messages.iter().any(|m| {
                    m.content
                        .iter()
                        .any(|b| matches!(b, ContentBlock::Text { text } if text == "REWRITTEN_BY_PRE_STEP"))
                });
                assert!(
                    saw_rewritten,
                    "model must receive on_pre_step rewritten message"
                );
            }
            Ok(out)
        }
    }

    struct ReadHost;
    #[async_trait]
    impl ToolHost for ReadHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["read".into()]
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            Ok(r#"{"ok":true}"#.into())
        }
    }

    let model = RoutedModel(Mutex::new(VecDeque::from([
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c1".into(),
                name: "read".into(),
                raw_arguments: "{}".into(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
            resolved_route: Some(ResolvedModelRoute {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                context_window: Some(200_000),
            }),
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "finished".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: Some(ResolvedModelRoute {
                provider: "openai".into(),
                model: "gpt-4.1".into(),
                context_window: Some(1_000_000),
            }),
        },
    ])));

    let mut session = SessionLog::new("s-dynamic");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text {
                text: "original".into(),
            }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let header = EpochHeader {
        provider: "auto".into(),
        model: "auto".into(),
        reasoning_effort: None,
        max_tokens: Some(4096),
        tool_names: vec![],
    };
    let pipe = ToolExecutionPipeline::default();
    let driver = AgentLoopDriver {
        model: &model,
        tools: &ReadHost,
        pipeline: &pipe,
        spill: None,
        hooks: &RewritingHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 4,
    };
    let res = futures::executor::block_on(driver.run_turn_with_options(
        &mut session,
        TurnRunOptions {
            turn: 1,
            header: &header,
            tool_step_provider: &DynamicProvider,
            budget: CostBudget::default(),
            cancel: None,
            max_parallel_tool_calls: 4,
            generation_digest: "g1",
            context_window: Some(128_000),
        },
    ))
    .unwrap();
    assert_eq!(res.reason, TurnEndReason::Completed);

    let headers: Vec<(HeaderReason, bool, Vec<String>)> = session
        .iter_events()
        .filter_map(|e| match &e.payload {
            SessionEventPayload::RequestHeader {
                header,
                reason,
                starts_series,
            } => Some((*reason, *starts_series, header.tool_names.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(headers.len(), 2);
    assert_eq!(
        headers[0],
        (HeaderReason::Initial, true, vec!["read".into()])
    );
    assert_eq!(
        headers[1],
        (
            HeaderReason::Change,
            true,
            vec!["read".into(), "write".into()]
        )
    );

    let contexts: Vec<RequestContext> = session
        .iter_events()
        .filter_map(|e| match &e.payload {
            SessionEventPayload::RequestContext {
                provider,
                model,
                context_window,
            } => Some(RequestContext {
                provider: provider.clone(),
                model: model.clone(),
                context_window: *context_window,
            }),
            _ => None,
        })
        .collect();
    assert_eq!(
        contexts,
        vec![
            RequestContext {
                provider: "anthropic".into(),
                model: "claude-sonnet-4".into(),
                context_window: Some(200_000),
            },
            RequestContext {
                provider: "openai".into(),
                model: "gpt-4.1".into(),
                context_window: Some(1_000_000),
            },
        ]
    );
    assert_eq!(session.fold_request_context(), contexts.last().cloned());
}

#[test]
fn before_model_hook_fatal_error_closes_open_step_and_turn_for_fork() {
    struct UnreachableModel;
    #[async_trait]
    impl SurfaceModelPort for UnreachableModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!("model must not be called when on_before_model fails")
        }
    }

    struct FailingBeforeModelHook;
    #[async_trait]
    impl LoopHookPort for FailingBeforeModelHook {
        async fn on_before_model(
            &self,
            _session: &mut SessionLog,
            _turn: u32,
            _step: u32,
        ) -> CoreResult<()> {
            Err(CoreError::Harness("hook exploded".into()))
        }
    }

    let mut session = SessionLog::new("s-hook-err");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let header = EpochHeader {
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let pipe = ToolExecutionPipeline::default();
    let driver = AgentLoopDriver {
        model: &UnreachableModel,
        tools: &EmptyHost,
        pipeline: &pipe,
        spill: None,
        hooks: &FailingBeforeModelHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 4,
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
        "fatal on_before_model error MUST still close open step and turn"
    );
    let len = session.events().len();
    assert!(len >= 2);
    assert!(matches!(
        session.events()[len - 2].payload,
        SessionEventPayload::StepEnd { turn: 1, step: 1 }
    ));
    assert!(matches!(
        session.events()[len - 1].payload,
        SessionEventPayload::TurnEnd {
            turn: 1,
            reason: TurnEndReason::Error
        }
    ));
    let forked = session
        .fork("s-hook-err-fork", None, 30)
        .expect("fork_session MUST succeed after fatal on_before_model error");
    assert_eq!(
        forked.inherited_event_count(),
        session.events().len() as u64
    );
    assert_eq!(forked.events().len(), session.events().len() + 1);
}
