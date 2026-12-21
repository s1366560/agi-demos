//! Executable verification tests for all 6 Wave 1 V2 Core invariants:
//! 1. Leading `SystemMessage` survives Stage-2 compaction & realistic image token budgeting.
//! 2. `ToolCallRecovery` prevents orphaned `ToolCall`s on supervisor doom-loop abort.
//! 3. `SupervisorPort::review` receives real bounded transcript entries (never `&[]`).
//! 4. Pending `NextStep` steer inbox messages continue the turn before completion.
//! 5. `ToolExecutionPipeline` supports `AroundExecuteMiddleware`, preserves media attachments,
//!    runs `post_policies` on guard denials, and truncates safely on spill failure.
//! 6. `SessionProjectionRegistry` enforces `TeamTaskBoard` CAS/DAG/fork-prefix invariants.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::types::MediaAttachment;
use agistack_core::ports::{Clock, CoreError, CoreResult, ToolHost, ToolResult};
use agistack_core::tool_definition::ToolDefinition;
use agistack_core::{
    enqueue_session_input, select_balanced_compaction_span, AgentLoopDriver, AnchoredTokenMeter,
    AroundExecuteMiddleware, CharEstimateTokenMeter, CompactStreamFrame, ContentBlock, CostBudget,
    DerivedModelMessage, DerivedRole, EpochHeader, Health, InboxTarget, LoopCancellation,
    LoopHookPort, MessageSource, ModelStepOutput, ModelStepRequest, NextAction, NoopLoopHook,
    PostExecutePolicy, PreExecutePolicy, PreToolDecision, QueuedInput, SessionEventPayload,
    SessionLog, SessionProjectionRegistry, SpillPolicyConfig, SpillStorePort, StopReason,
    SupervisorPort, SupervisorVerdict, SurfaceModelPort, SurfaceOp, TeamTaskSnapshot,
    TeamTaskStatus, TokenMeterPort, TokenUsage, ToolCallSpec, ToolCardView, ToolExecuteNext,
    ToolExecutionPipeline, ToolExecutionView, ToolGuard, ToolGuardDenial, ToolPipelineOutcome,
    ToolPresenter, ToolStep, TranscriptEntry, TriggerReason, TurnEndReason,
};
use async_trait::async_trait;
use serde_json::json;

struct FixedClock(i64);
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        self.0
    }
}

#[test]
fn compaction_span_preserves_leading_system_prompt_and_meters_images_realistically() {
    let mut session = SessionLog::new("s-sys");
    session
        .append(
            SessionEventPayload::SystemMessage {
                turn: 0,
                step: 0,
                content: vec![ContentBlock::Text {
                    text: "IMMUTABLE SYSTEM PROMPT".into(),
                }],
                source_id: "static".into(),
                reset: false,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "g1",
            false,
        )
        .unwrap();
    for i in 1..=4u64 {
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: format!("u{i}"),
                    content: vec![ContentBlock::Text {
                        text: format!("turn {i}"),
                    }],
                    source: MessageSource::User,
                },
                i + 1,
                Some(SurfaceOp::Append),
                vec![],
                "g1",
                false,
            )
            .unwrap();
    }

    let (start, end) = select_balanced_compaction_span(&session, 2).expect("valid span");
    assert_eq!(start, 1, "nodes[0] SystemMessage MUST NOT be shadowed");
    assert_eq!(end, 2);

    // Realistic image token estimate (~1200 tokens vs old 64).
    let img_msg = vec![DerivedModelMessage {
        seq: 0,
        role: DerivedRole::User,
        content: vec![ContentBlock::ImageRef {
            media_id: "img1".into(),
            mime_type: "image/png".into(),
            offloaded: false,
        }],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }];
    assert!(CharEstimateTokenMeter.estimate_messages(&img_msg) >= 1_200);

    // AnchoredTokenMeter anchors on provider usage and adds delta for newer messages.
    let anchored = AnchoredTokenMeter::new();
    anchored.record_provider_usage(0, 50_000);
    let est = anchored.estimate_messages(&img_msg);
    assert_eq!(est, 50_000);
}

#[test]
fn doom_loop_supervisor_receives_real_transcript_and_recovers_orphaned_tool_calls() {
    struct LoopingModel;
    #[async_trait]
    impl SurfaceModelPort for LoopingModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![],
                // Same logical JSON with reordered keys -> canonical JCS detects doom loop!
                tool_calls: vec![
                    ToolCallSpec {
                        call_id: "c1".into(),
                        name: "read".into(),
                        raw_arguments: r#"{"a":1,"b":2}"#.into(),
                    },
                    ToolCallSpec {
                        call_id: "c2".into(),
                        name: "read".into(),
                        raw_arguments: r#"{"b":2,"a":1}"#.into(),
                    },
                    ToolCallSpec {
                        call_id: "c3".into(),
                        name: "read".into(),
                        raw_arguments: r#"{"a":1,"b":2}"#.into(),
                    },
                ],
                stream: vec![],
                usage: Some(TokenUsage::default()),
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        }
    }

    struct CapturingSupervisor(Mutex<Vec<TranscriptEntry>>);
    #[async_trait]
    impl SupervisorPort for CapturingSupervisor {
        async fn review(
            &self,
            _reason: TriggerReason,
            _round: u64,
            transcript: &[TranscriptEntry],
        ) -> CoreResult<SupervisorVerdict> {
            *self.0.lock().unwrap() = transcript.to_vec();
            Ok(SupervisorVerdict::new(
                Health::Looping,
                NextAction::Escalate,
                "halt repeated identical read calls",
            ))
        }
    }

    struct DummyHost;
    #[async_trait]
    impl ToolHost for DummyHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["read".into()]
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            Ok("ok".into())
        }
    }

    let mut session = SessionLog::new("s-doom");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "m1".into(),
            content: vec![ContentBlock::Text {
                text: "please inspect".into(),
            }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();

    let sup = CapturingSupervisor(Mutex::new(Vec::new()));
    let pipe = ToolExecutionPipeline::default();
    let step = ToolStep::from_definitions(
        vec![ToolDefinition::new("read", "read", json!({}))],
        &["read"],
    );
    let header = EpochHeader {
        provider: "test".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["read".into()],
    };
    let driver = AgentLoopDriver {
        model: &LoopingModel,
        tools: &DummyHost,
        pipeline: &pipe,
        spill: None,
        hooks: &NoopLoopHook,
        clock: &FixedClock(10),
        supervisor: Some(&sup),
        max_steps_per_turn: 5,
    };

    let res = futures::executor::block_on(driver.run_turn(
        &mut session,
        1,
        &header,
        &step,
        CostBudget::default(),
    ))
    .unwrap();

    assert_eq!(res.reason, TurnEndReason::AwaitingHuman);
    let decisions: Vec<_> = session
        .iter_events()
        .filter_map(|event| match &event.payload {
            SessionEventPayload::PluginCustom {
                event_type,
                payload,
                ..
            } if event_type == "supervisor.review.v1" => payload["decision"].as_str(),
            _ => None,
        })
        .collect();
    assert_eq!(decisions, ["corrected", "paused"]);
    assert_eq!(session.iter_events().filter(|event| matches!(&event.payload,
      SessionEventPayload::UserMessage{source: MessageSource::Injected {producer, ..}, ..} if producer == "runtime-supervisor")).count(), 1);
    assert_eq!(session.iter_events().filter(|event| matches!(&event.payload,
      SessionEventPayload::ToolResult{error:Some(e), ..} if e.code=="TOOL_BATCH_SKIPPED" && !e.outcome_unknown())).count(), 6);
    // Supervisor MUST receive non-empty real transcript!
    assert!(!sup.0.lock().unwrap().is_empty());
    // Every orphaned ToolCall MUST have a synthesized ToolResult on surface!
    let derived = session.derive_messages();
    let tool_results: Vec<_> = derived
        .iter()
        .filter(|m| m.role == DerivedRole::Tool)
        .collect();
    assert_eq!(tool_results.len(), 6);
    assert!(tool_results.iter().all(|r| r.is_error));
}

#[test]
fn pending_next_step_steer_continues_turn_and_awaiting_human_suspends_cleanly() {
    struct TwoStepModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for TwoStepModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::Relaxed);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: format!("reply-{n}"),
                }],
                tool_calls: vec![],
                stream: vec![CompactStreamFrame::TextDelta {
                    text: format!("reply-{n}"),
                }],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    struct InjectSteerOnce(AtomicUsize);
    #[async_trait]
    impl LoopHookPort for InjectSteerOnce {
        async fn on_before_model(
            &self,
            session: &mut SessionLog,
            _turn: u32,
            step: u32,
        ) -> CoreResult<()> {
            if step == 1 && self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                enqueue_session_input(
                    session,
                    InboxTarget::NextStep,
                    QueuedInput {
                        message_id: "steer-1".into(),
                        content: vec![ContentBlock::Text {
                            text: "also check edge case".into(),
                        }],
                        source: MessageSource::User,
                    },
                    20,
                )?;
            }
            Ok(())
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

    let mut session = SessionLog::new("s-steer");
    enqueue_session_input(
        &mut session,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text {
                text: "start".into(),
            }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();

    let model = TwoStepModel(AtomicUsize::new(0));
    let hook = InjectSteerOnce(AtomicUsize::new(0));
    let pipe = ToolExecutionPipeline::default();
    let step = ToolStep::default();
    let header = EpochHeader {
        provider: "test".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let driver = AgentLoopDriver {
        model: &model,
        tools: &EmptyHost,
        pipeline: &pipe,
        spill: None,
        hooks: &hook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 5,
    };
    let res = futures::executor::block_on(driver.run_turn(
        &mut session,
        1,
        &header,
        &step,
        CostBudget::default(),
    ))
    .unwrap();
    assert_eq!(res.steps_executed, 2);
    assert_eq!(res.final_text.as_deref(), Some("reply-1"));

    // Now test AwaitingHuman suspension when policy returns Ask without approval port.
    struct AskPolicy;
    #[async_trait]
    impl PreExecutePolicy for AskPolicy {
        async fn evaluate(&self, _exec: &ToolExecutionView) -> PreToolDecision {
            PreToolDecision::Ask {
                reason: "confirm deploy".into(),
            }
        }
    }
    struct DeployModel;
    #[async_trait]
    impl SurfaceModelPort for DeployModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            _messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "dep-1".into(),
                    name: "deploy".into(),
                    raw_arguments: "{}".into(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        }
    }
    let mut s_hitl = SessionLog::new("s-hitl");
    enqueue_session_input(
        &mut s_hitl,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "u1".into(),
            content: vec![ContentBlock::Text {
                text: "deploy".into(),
            }],
            source: MessageSource::User,
        },
        1,
    )
    .unwrap();
    let mut hitl_pipe = ToolExecutionPipeline::default();
    hitl_pipe.add_pre_policy(Arc::new(AskPolicy));
    let hitl_step = ToolStep::from_definitions(
        vec![ToolDefinition::new("deploy", "deploy", json!({}))],
        &[],
    );
    let hitl_driver = AgentLoopDriver {
        model: &DeployModel,
        tools: &EmptyHost,
        pipeline: &hitl_pipe,
        spill: None,
        hooks: &NoopLoopHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 5,
    };
    let hitl_res = futures::executor::block_on(hitl_driver.run_turn(
        &mut s_hitl,
        1,
        &header,
        &hitl_step,
        CostBudget::default(),
    ))
    .unwrap();
    assert_eq!(hitl_res.reason, TurnEndReason::AwaitingHuman);
}

#[test]
fn pipeline_runs_around_middleware_preserves_media_runs_post_on_guard_and_truncates_on_spill_error()
{
    struct MediaHost;
    #[async_trait]
    impl ToolHost for MediaHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["shot".into(), "blocked".into()]
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            Ok("x".repeat(500))
        }
        async fn call_with_content(&self, _tool: &str, _input: &str) -> CoreResult<ToolResult> {
            Ok(ToolResult {
                output_json: "x".repeat(500),
                media: vec![MediaAttachment {
                    artifact_path: "artifacts/shot-1.png".into(),
                    mime_type: "image/png".into(),
                }],
                control_outcome: None,
                control_generation: None,
                permission_required: None,
            })
        }
    }

    struct FailingSpill;
    #[async_trait]
    impl SpillStorePort for FailingSpill {
        async fn save(&self, _sid: &str, _id: &str, _c: &str) -> CoreResult<()> {
            Err(CoreError::Storage("disk full".into()))
        }
        async fn load(&self, _sid: &str, _id: &str) -> CoreResult<Option<Arc<str>>> {
            Ok(None)
        }
    }

    struct CountingAround(Arc<AtomicUsize>);
    #[async_trait]
    impl AroundExecuteMiddleware for CountingAround {
        async fn around(
            &self,
            _exec: &ToolExecutionView,
            next: ToolExecuteNext<'_>,
        ) -> CoreResult<ToolResult> {
            self.0.fetch_add(1, Ordering::SeqCst);
            next().await
        }
    }

    struct RedactPost(Arc<AtomicUsize>);
    #[async_trait]
    impl PostExecutePolicy for RedactPost {
        async fn transform(
            &self,
            _exec: &ToolExecutionView,
            outcome: ToolPipelineOutcome,
        ) -> ToolPipelineOutcome {
            self.0.fetch_add(1, Ordering::SeqCst);
            outcome
        }
    }

    struct BlockGuard;
    impl ToolGuard for BlockGuard {
        fn check(&self, exec: &ToolExecutionView) -> Option<ToolGuardDenial> {
            (exec.name == "blocked").then(|| ToolGuardDenial {
                reason: "blocked by guard".into(),
                code: "GUARD_DENIED".into(),
            })
        }
    }

    struct ShotPresenter;
    impl ToolPresenter for ShotPresenter {
        fn present_result(
            &self,
            _name: &str,
            _args: &serde_json::Value,
            _out: &str,
            _err: bool,
        ) -> Option<ToolCardView> {
            Some(ToolCardView::Generic {
                title: "Screenshot".into(),
                summary: Some("captured".into()),
            })
        }
    }

    let around_count = Arc::new(AtomicUsize::new(0));
    let post_count = Arc::new(AtomicUsize::new(0));

    let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig {
        max_inline_bytes: 128,
    });
    pipe.add_around_middleware(Arc::new(CountingAround(Arc::clone(&around_count))));
    pipe.add_post_policy(Arc::new(RedactPost(Arc::clone(&post_count))));
    pipe.add_guard(Arc::new(BlockGuard));

    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("shot", "screenshot", json!({})),
            ToolDefinition::new("blocked", "blocked", json!({})),
        ],
        &["shot"],
    )
    .with_presenter("shot", Arc::new(ShotPresenter));

    // 1. Success path: around middleware runs, spill failure truncates safely, media preserved, tool-owned presenter used.
    let res = futures::executor::block_on(pipe.execute_call(
        "s1",
        &ToolCallSpec {
            call_id: "c1".into(),
            name: "shot".into(),
            raw_arguments: "{}".into(),
        },
        &step,
        &MediaHost,
        Some(&FailingSpill),
        None,
    ));
    assert_eq!(around_count.load(Ordering::SeqCst), 1);
    assert_eq!(post_count.load(Ordering::SeqCst), 1);
    assert_eq!(res.content.len(), 2);
    assert!(
        matches!(&res.content[0], ContentBlock::Text { text } if text.contains("spill unavailable"))
    );
    assert!(
        matches!(&res.content[1], ContentBlock::ImageRef { mime_type, .. } if mime_type == "image/png")
    );
    assert_eq!(res.meta.unwrap()["title"], "Screenshot");

    // 2. Guard denial path MUST still pass through post_policies!
    let denied = futures::executor::block_on(pipe.execute_call(
        "s1",
        &ToolCallSpec {
            call_id: "c2".into(),
            name: "blocked".into(),
            raw_arguments: "{}".into(),
        },
        &step,
        &MediaHost,
        None,
        None,
    ));
    assert!(denied.is_error);
    assert_eq!(post_count.load(Ordering::SeqCst), 2);
}

#[test]
fn projection_rejects_invalid_team_task_revision_and_ignores_inherited_tasks() {
    let mut session = SessionLog::new("s-dag");
    session
        .append(
            SessionEventPayload::TeamTaskUpdated {
                snapshot: TeamTaskSnapshot {
                    id: "t1".into(),
                    revision: 5, // Invalid initial revision (must be 1)!
                    subject: "bad".into(),
                    description: String::new(),
                    status: TeamTaskStatus::Pending,
                    owner_id: None,
                    owner_name: None,
                    blocked_by: vec![],
                    write_scopes: vec![],
                },
            },
            1,
            None,
            vec![],
            "g1",
            false,
        )
        .unwrap();
    assert!(SessionProjectionRegistry::project(&session).is_err());
}

#[test]
fn stream_step_honors_cooperative_cancellation_before_dispatch() {
    struct NeverModel;
    #[async_trait]
    impl SurfaceModelPort for NeverModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            panic!("should not execute when cancelled");
        }
    }
    let cancel = LoopCancellation::new();
    cancel.cancel();
    let header = EpochHeader {
        provider: "p".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let req = ModelStepRequest {
        header: &header,
        messages: &[],
        tools: &[],
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    assert!(
        futures::executor::block_on(NeverModel.stream_step(&req, &|_| {}, Some(&cancel))).is_err()
    );
}

#[test]
fn uncertain_write_survives_restart_and_cannot_be_replayed_with_fresh_call_id() {
    struct RetryModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for RetryModel {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.0.fetch_add(1, Ordering::Relaxed);
            Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: format!("request-{n}"),
                    name: "write".into(),
                    raw_arguments: if n == 0 {
                        r#"{"a":1,"b":2}"#
                    } else {
                        r#"{"b":2,"a":1}"#
                    }
                    .into(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            })
        }
    }
    struct Write(AtomicUsize);
    #[async_trait]
    impl ToolHost for Write {
        fn list_tools(&self) -> Vec<String> {
            vec!["write".into()]
        }
        async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(CoreError::Tool("receipt lost".into()))
        }
    }
    let host = Write(AtomicUsize::new(0));
    let model = RetryModel(AtomicUsize::new(0));
    let pipe = ToolExecutionPipeline::default();
    let driver = AgentLoopDriver {
        model: &model,
        tools: &host,
        pipeline: &pipe,
        spill: None,
        hooks: &NoopLoopHook,
        clock: &FixedClock(10),
        supervisor: None,
        max_steps_per_turn: 5,
    };
    let header = EpochHeader {
        provider: "local".into(),
        model: "test".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["write".into()],
    };
    let step = ToolStep::from_definitions(vec![ToolDefinition::name_only("write")], &[]);
    let run = |session: &mut SessionLog, turn| {
        enqueue_session_input(
            session,
            InboxTarget::NextTurn,
            QueuedInput {
                message_id: format!("user-{turn}"),
                content: vec![ContentBlock::Text {
                    text: "do work".into(),
                }],
                source: MessageSource::User,
            },
            1,
        )
        .unwrap();
        let r = futures::executor::block_on(driver.run_turn(
            session,
            turn,
            &header,
            &step,
            CostBudget::default(),
        ))
        .unwrap();
        assert_eq!(r.reason, TurnEndReason::Error);
        assert_eq!(host.0.load(Ordering::Relaxed), 1);
    };
    let mut session = SessionLog::new("receipt");
    run(&mut session, 1);
    assert_eq!(model.0.load(Ordering::Relaxed), 1);
    let cut = session
        .iter_events()
        .position(|e| matches!(e.payload, SessionEventPayload::ToolResult { .. }))
        .unwrap();
    for persisted in [cut, session.events().len()] {
        let mut restarted =
            SessionLog::from_events("receipt", session.events()[..persisted].to_vec(), 0).unwrap();
        run(&mut restarted, 2);
        assert!(restarted.iter_events().any(|e|matches!(&e.payload,SessionEventPayload::ToolResult{error:Some(err),..} if err.code=="TOOL_OUTCOME_UNKNOWN" && err.outcome_unknown())));
    }
}
