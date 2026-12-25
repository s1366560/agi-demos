//! Simulated clocks and a model that never contacts a provider.
use agistack_core::{
    enqueue_session_input,
    ports::{Clock, CoreError, CoreResult, ToolHost},
    AgentLoopDriver, CompactStreamFrame, ContentBlock, CostBudget, DerivedModelMessage,
    EpochHeader, InboxTarget, LoopCancellation, LoopHookPort, MessageSource, ModelStepOutput,
    ModelStepRequest, NoopLoopHook, QueuedInput, SessionEventPayload as Event, SessionLog,
    StaticToolStepProvider, SurfaceModelPort, ToolExecutionPipeline, ToolStep, TurnEndReason,
    TurnRunOptions,
};
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Host;
#[async_trait]
impl ToolHost for Host {
    fn list_tools(&self) -> Vec<String> {
        vec![]
    }
    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        panic!("partial tool executed")
    }
}

#[derive(Default)]
struct VirtualClock(AtomicUsize, Option<LoopCancellation>);
impl Clock for VirtualClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst) as i64
    }
    fn timer_ms(&self, ms: u64) -> Option<futures::future::BoxFuture<'_, ()>> {
        Some(Box::pin(async move {
            if let Some(c) = &self.1 {
                c.cancel();
                futures::future::pending::<()>().await;
            }
            self.0.fetch_add(ms as usize, Ordering::SeqCst);
        }))
    }
}

#[derive(Default)]
struct Model {
    calls: AtomicUsize,
    code: &'static str,
    frames: Vec<CompactStreamFrame>,
    hang: bool,
}
#[async_trait]
impl SurfaceModelPort for Model {
    async fn generate_step(
        &self,
        _: &EpochHeader,
        _: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        unreachable!()
    }
    async fn stream_step(
        &self,
        _: &ModelStepRequest<'_>,
        emit: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        _: Option<&LoopCancellation>,
    ) -> CoreResult<ModelStepOutput> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        for f in &self.frames {
            emit(f.clone());
        }
        if self.hang {
            futures::future::pending::<()>().await;
        }
        Err(CoreError::Llm(format!("{}: injected", self.code)))
    }
}

fn simulate(model: &Model, clock: &VirtualClock) -> SessionLog {
    simulate_with_hooks(model, clock, &NoopLoopHook, SessionLog::new("session"))
}

fn simulate_with_hooks(
    model: &dyn SurfaceModelPort,
    clock: &VirtualClock,
    hooks: &dyn LoopHookPort,
    mut log: SessionLog,
) -> SessionLog {
    enqueue_session_input(
        &mut log,
        InboxTarget::NextTurn,
        QueuedInput {
            message_id: "id".into(),
            content: vec![ContentBlock::Text {
                text: "hello".into(),
            }],
            source: MessageSource::User,
        },
        0,
    )
    .unwrap();
    let driver = AgentLoopDriver {
        model,
        tools: &Host,
        pipeline: &ToolExecutionPipeline::default(),
        spill: None,
        hooks,
        clock,
        supervisor: None,
        max_steps_per_turn: 1,
    };
    let _out = futures::executor::block_on(driver.run_turn_with_options(
        &mut log,
        TurnRunOptions {
            turn: 1,
            header: &EpochHeader {
                provider: "stub".into(),
                model: "stub".into(),
                reasoning_effort: None,
                max_tokens: None,
                tool_names: vec![],
            },
            tool_step_provider: &StaticToolStepProvider(&ToolStep::default()),
            budget: CostBudget::default(),
            cancel: clock.1.as_ref(),
            max_parallel_tool_calls: 1,
            generation_digest: "",
            context_window: None,
        },
    ));
    log
}

#[test]
fn six_starts_or_600_seconds_whichever_comes_first() {
    for (hang, expected) in [(false, 6), (true, 2)] {
        let clock = VirtualClock::default();
        let model = Model {
            code: "FIRST_TOKEN_TIMEOUT",
            hang,
            ..Default::default()
        };
        let log = simulate(&model, &clock);
        assert_eq!(model.calls.load(Ordering::SeqCst), expected);
        assert_eq!(
            log.iter_events()
                .filter(|e| matches!(e.payload, Event::AssistantAttempt { .. }))
                .count(),
            expected
        );
        assert!((1..=600_000).contains(&clock.now_ms()));
        if hang {
            assert_eq!(clock.now_ms(), 600_000);
        }
    }
}

#[test]
fn slow_intent_flush_charges_the_window_without_losing_the_resume_reason() {
    struct SlowFlush<'a> {
        clock: &'a VirtualClock,
        delay: usize,
        frames: AtomicUsize,
    }
    #[async_trait]
    impl LoopHookPort for SlowFlush<'_> {
        async fn on_session_progress(&self, log: &SessionLog, _: u32, _: u32) -> CoreResult<()> {
            if matches!(log.events().last().map(|e| &e.payload),
                Some(Event::PluginCustom { event_type, .. }) if event_type == "model.attempt.v1")
            {
                self.clock.0.store(self.delay, Ordering::SeqCst);
            }
            Ok(())
        }
        fn on_stream_frame(&self, _: &agistack_core::AssistantStreamFrame) {
            self.frames.fetch_add(1, Ordering::SeqCst);
        }
    }
    for (delay, dispatched) in [(300_000, 1), (600_000, 0)] {
        let clock = VirtualClock::default();
        let hooks = SlowFlush {
            clock: &clock,
            delay,
            frames: AtomicUsize::new(0),
        };
        let model = Model {
            hang: true,
            ..Default::default()
        };
        let log = simulate_with_hooks(&model, &clock, &hooks, SessionLog::new("session"));
        assert_eq!(model.calls.load(Ordering::SeqCst), dispatched);
        assert_eq!(hooks.frames.load(Ordering::SeqCst), 2 * dispatched);
        assert_eq!(clock.now_ms(), 600_000);
        assert_eq!(
            log.iter_events()
                .filter(|e| matches!(&e.payload,
                Event::AssistantAttempt { turn: 1, step: 1, failure_code: Some(code), .. }
                    if code == "FIRST_TOKEN_TIMEOUT"))
                .count(),
            1 + dispatched,
        );
        assert!(matches!(
            log.events().last().unwrap().payload,
            Event::TurnEnd {
                reason: TurnEndReason::Error,
                ..
            }
        ));
    }
}

#[test]
fn cancel_during_delay_never_starts_the_next_request() {
    let clock = VirtualClock(AtomicUsize::new(0), Some(LoopCancellation::new()));
    let model = Model {
        code: "CONNECT_FAILED",
        ..Default::default()
    };
    let log = simulate(&model, &clock);
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        log.events().last().unwrap().payload,
        Event::TurnEnd {
            reason: TurnEndReason::Aborted,
            ..
        }
    ));
}

#[test]
fn only_visible_text_survives_interruption_and_no_partial_frame_allows_retry() {
    let thought = CompactStreamFrame::ThinkingDelta {
        text: "secret".into(),
    };
    let tool = CompactStreamFrame::ToolCallDelta {
        call_id: "id".into(),
        name: Some("write".into()),
        delta: "secret".into(),
    };
    let text = CompactStreamFrame::TextDelta {
        text: "visible".into(),
    };
    for frames in [
        vec![thought.clone()],
        vec![tool.clone()],
        vec![text.clone()],
        vec![thought, text, tool],
    ] {
        let model = Model {
            code: "STREAM_INTERRUPTED",
            frames,
            ..Default::default()
        };
        let log = simulate(&model, &VirtualClock::default());
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
        let serialized = serde_json::to_string(log.events()).unwrap();
        assert!(!serialized.contains("secret"));
        assert_eq!(
            serialized.contains("visible"),
            model
                .frames
                .iter()
                .any(|f| matches!(f, CompactStreamFrame::TextDelta { .. }))
        );
    }
}

#[test]
fn permanent_failures_are_terminal() {
    for code in [
        "TLS_FAILED",
        "INSUFFICIENT_QUOTA",
        "AUTH_ERROR",
        "SSRF_DENIED",
        "INVALID_STREAM",
        "PROVIDER_FAILURE",
    ] {
        let model = Model {
            code,
            ..Default::default()
        };
        simulate(&model, &VirtualClock::default());
        assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn revoking_a_grant_while_waiting_blocks_the_retry() {
    #[derive(Default)]
    struct Revoke(AtomicUsize);
    impl LoopHookPort for Revoke {
        fn check_model_attempt(&self) -> CoreResult<()> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(())
            } else {
                Err(CoreError::Harness("revoked".into()))
            }
        }
    }
    let model = Model {
        code: "CONNECT_FAILED",
        ..Default::default()
    };
    let log = simulate_with_hooks(
        &model,
        &VirtualClock::default(),
        &Revoke::default(),
        SessionLog::new("session"),
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(matches!(
        log.events().last().unwrap().payload,
        Event::TurnEnd {
            reason: TurnEndReason::Error,
            ..
        }
    ));
}

#[test]
fn a_replayed_turn_cannot_buy_another_budget() {
    let model = Model {
        code: "FIRST_TOKEN_TIMEOUT",
        ..Default::default()
    };
    let log = simulate(&model, &VirtualClock::default());
    let events = serde_json::to_string(log.events()).unwrap();
    let original = serde_json::from_str(&events).unwrap();
    let replay = SessionLog::from_events("session", original, 0).unwrap();
    simulate_with_hooks(&model, &VirtualClock::default(), &NoopLoopHook, replay);
    assert_eq!(model.calls.load(Ordering::SeqCst), 6);
}

#[test]
fn a_crash_after_intent_cannot_restart_the_same_model_budget() {
    struct Crash(std::sync::Mutex<Option<SessionLog>>);
    #[async_trait]
    impl LoopHookPort for Crash {
        async fn on_session_progress(&self, log: &SessionLog, _: u32, _: u32) -> CoreResult<()> {
            if let Some(Event::PluginCustom {
                event_type,
                payload,
                ..
            }) = log.events().last().map(|e| &e.payload)
            {
                if event_type == "model.attempt.v1" {
                    assert_eq!(payload["attempt"], 1);
                    assert_eq!(payload["deadline_ms"], 300_000);
                    assert_eq!(payload["limit_ms"], 600_000);
                    *self.0.lock().unwrap() = Some(log.clone());
                    return Err(CoreError::Storage("lost commit acknowledgement".into()));
                }
            }
            Ok(())
        }
    }
    let hook = Crash(std::sync::Mutex::new(None));
    let model = Model {
        code: "CONNECT_FAILED",
        ..Default::default()
    };
    simulate_with_hooks(
        &model,
        &VirtualClock::default(),
        &hook,
        SessionLog::new("session"),
    );
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    let persisted = hook.0.into_inner().unwrap().unwrap();
    let replay = SessionLog::from_events("session", persisted.events().to_vec(), 0).unwrap();
    simulate_with_hooks(&model, &VirtualClock::default(), &NoopLoopHook, replay);
    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_late_ready_model_cannot_win_the_timer_race_or_dispatch_tools() {
    struct Late<'a> {
        clock: &'a VirtualClock,
        calls: AtomicUsize,
    }
    #[async_trait]
    impl SurfaceModelPort for Late<'_> {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.clock.0.fetch_add(300_000, Ordering::SeqCst);
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![],
                stream: vec![],
                tool_calls: vec![agistack_core::ToolCallSpec {
                    call_id: "late".into(),
                    name: "write".into(),
                    raw_arguments: "{}".into(),
                }],
                usage: None,
                stop_reason: None,
                resolved_route: None,
            })
        }
    }
    let clock = VirtualClock::default();
    let model = Late {
        clock: &clock,
        calls: AtomicUsize::new(0),
    };
    let log = simulate_with_hooks(&model, &clock, &NoopLoopHook, SessionLog::new("session"));
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    assert!(!log
        .iter_events()
        .any(|e| matches!(e.payload, Event::ToolCall { .. })));
    assert!(log.iter_events().any(|e| matches!(&e.payload, Event::AssistantAttempt {failure_code:Some(code),..} if code=="PARTIAL_RESPONSE")));
}

#[test]
fn rate_limited_429_and_provider_503_retry_with_retry_after() {
    struct FlakyModel {
        calls: AtomicUsize,
        err: &'static str,
    }
    #[async_trait]
    impl SurfaceModelPort for FlakyModel {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!()
        }
        async fn stream_step(
            &self,
            _: &ModelStepRequest<'_>,
            _: &(dyn Fn(CompactStreamFrame) + Send + Sync),
            _: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return Err(CoreError::Llm(self.err.into()));
            }
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "recovered".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(agistack_core::StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    for (err, min_wait_ms) in [
        ("RATE_LIMITED: HTTP 429 (retry_after_ms=5000)", 5_000),
        ("PROVIDER_FAILURE: HTTP 503", 1),
    ] {
        let clock = VirtualClock::default();
        let model = FlakyModel {
            calls: AtomicUsize::new(0),
            err,
        };
        let log = simulate_with_hooks(&model, &clock, &NoopLoopHook, SessionLog::new("s-flaky"));
        assert_eq!(model.calls.load(Ordering::SeqCst), 2, "must retry {err}");
        assert!(
            clock.now_ms() >= min_wait_ms,
            "expected clock >= {min_wait_ms}, got {} for {err}",
            clock.now_ms()
        );
        assert!(matches!(
            log.last_event().unwrap().payload,
            Event::TurnEnd {
                reason: TurnEndReason::Completed,
                ..
            }
        ));
    }

    // Deterministic 4xx PROVIDER_FAILURE must NOT retry.
    let clock = VirtualClock::default();
    let model = FlakyModel {
        calls: AtomicUsize::new(0),
        err: "PROVIDER_FAILURE: HTTP 400",
    };
    let _ = simulate_with_hooks(&model, &clock, &NoopLoopHook, SessionLog::new("s-400"));
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn repeated_call_id_across_turns_still_compacts_cleanly() {
    use agistack_core::agent::compaction_seam::select_balanced_compaction_span;
    use agistack_core::{SurfaceOp, ToolCallSpec};

    let mut log = SessionLog::new("s-reuse");
    log.append(
        Event::SystemMessage {
            turn: 0,
            step: 0,
            content: vec![ContentBlock::Text { text: "sys".into() }],
            source_id: "test".into(),
            reset: false,
        },
        1,
        Some(SurfaceOp::Append),
        vec![],
        "d",
        false,
    )
    .unwrap();
    for turn in 1..=3u32 {
        log.append(
            Event::UserMessage {
                message_id: format!("u-{turn}"),
                source: MessageSource::User,
                content: vec![ContentBlock::Text {
                    text: format!("q-{turn}"),
                }],
            },
            u64::from(turn) * 10,
            Some(SurfaceOp::Append),
            vec![],
            "d",
            false,
        )
        .unwrap();
        log.append(
            Event::AssistantMessage {
                turn,
                step: 1,
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "call_0".into(),
                    name: "read".into(),
                    raw_arguments: "{}".into(),
                }],
                stream: vec![],
                usage: None,
                interrupted: false,
            },
            u64::from(turn) * 10 + 1,
            Some(SurfaceOp::Append),
            vec![],
            "d",
            false,
        )
        .unwrap();
        log.append(
            Event::ToolResult {
                turn,
                step: 1,
                call_id: "call_0".into(),
                is_error: false,
                content: vec![ContentBlock::Text {
                    text: format!("res-{turn}"),
                }],
                error: None,
                meta: None,
            },
            u64::from(turn) * 10 + 2,
            Some(SurfaceOp::Append),
            vec![],
            "d",
            false,
        )
        .unwrap();
    }
    let span = select_balanced_compaction_span(&log, 3);
    assert!(
        span.is_some(),
        "repeated call_0 across separate turns must remain compactable"
    );
}
