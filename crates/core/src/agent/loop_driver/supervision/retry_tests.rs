use super::*;
use crate::agent::{doom_loop::SupervisorVerdict, session::ToolCallSpec, types::TranscriptEntry};
use crate::ports::CoreError;
use async_trait::async_trait;
use futures::{executor::block_on, future::BoxFuture};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

#[derive(Default)]
struct Fixture {
    mode: &'static str,
    now: AtomicU64,
    reviews: AtomicU32,
    generations: AtomicU32,
    dispatched: AtomicU32,
    cancel: LoopCancellation,
}

impl Clock for Fixture {
    fn now_ms(&self) -> i64 {
        self.now.load(SeqCst) as i64
    }
    fn timer_ms(&self, ms: u64) -> Option<BoxFuture<'_, ()>> {
        Some(Box::pin(async move {
            if self.mode == "backoff_cancel" && ms < 60_000 {
                self.cancel.cancel();
                futures::future::pending::<()>().await;
            }
            self.now.fetch_add(ms, SeqCst);
        }))
    }
}

#[async_trait]
impl SurfaceModelPort for Fixture {
    async fn generate_step(
        &self,
        _: &EpochHeader,
        _: &[crate::DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let n = self.generations.fetch_add(1, SeqCst) + 1;
        let batch = match n {
            1..=7 => 1,
            8 => 2,
            _ => 0,
        };
        Ok(ModelStepOutput {
            tool_calls: (0..batch)
                .map(|i| ToolCallSpec {
                    call_id: format!("{n}-{i}"),
                    name: "count".into(),
                    raw_arguments: json!({"n":n,"i":i}).to_string(),
                })
                .collect(),
            ..Default::default()
        })
    }
}

#[async_trait]
impl ToolHost for Fixture {
    fn list_tools(&self) -> Vec<String> {
        vec!["count".into()]
    }
    async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
        self.dispatched.fetch_add(1, SeqCst);
        Ok("counted".into())
    }
}

#[async_trait]
impl LoopHookPort for Fixture {
    fn check_model_attempt(&self) -> CoreResult<()> {
        if self.mode == "revoked" && self.reviews.load(SeqCst) > 0 {
            return Err(CoreError::Harness("PLUGIN_REVALIDATION_REQUIRED".into()));
        }
        Ok(())
    }
    async fn on_after_model(&self, log: &mut SessionLog, _: u32, step: u32) -> CoreResult<()> {
        if self.mode == "guide" && step == 8 && self.reviews.load(SeqCst) > 0 {
            enqueue_session_input(log, InboxTarget::NextStep, input("change direction"), 0)?;
        }
        Ok(())
    }
}

#[async_trait]
impl SupervisorPort for Fixture {
    async fn review(
        &self,
        reason: TriggerReason,
        round: u64,
        transcript: &[TranscriptEntry],
    ) -> CoreResult<SupervisorVerdict> {
        assert_eq!(round, 8);
        assert_eq!(reason, TriggerReason::ProgressCheck);
        assert!(transcript.last().unwrap().content.contains("call count"));
        let n = self.reviews.fetch_add(1, SeqCst) + 1;
        match self.mode {
            "hang" => return futures::future::pending().await,
            "late" => {
                self.now.fetch_add(120_001, SeqCst);
            }
            "auth" => {
                return Err(CoreError::Llm(
                    "AUTH_ERROR: private-provider-message".into(),
                ))
            }
            "rate" if n == 1 => {
                return Err(CoreError::Llm("RATE_LIMITED: retry_after_ms=4000".into()))
            }
            "success" | "guide" | "revoked" | "rate" => (),
            "recover" if n == 3 => (),
            "last" if n == 6 => (),
            "reassess" if n == 7 => (),
            _ => {
                return Err(CoreError::Llm(
                    "TRANSPORT_FAILED: private-provider-message".into(),
                ))
            }
        }
        Ok(SupervisorVerdict::new(
            Health::Healthy,
            NextAction::Continue,
            "counts progressing",
        ))
    }
}

fn input(text: &str) -> QueuedInput {
    QueuedInput {
        message_id: text.into(),
        source: MessageSource::User,
        content: vec![ContentBlock::Text { text: text.into() }],
    }
}

fn payloads<'a>(log: &'a SessionLog, kind: &str) -> Vec<&'a Value> {
    log.iter_events()
        .filter_map(|e| match &e.payload {
            SessionEventPayload::PluginCustom {
                event_type,
                payload,
                ..
            } if event_type == kind => Some(payload),
            _ => None,
        })
        .collect()
}

impl Fixture {
    fn run(&self, log: &mut SessionLog, turn: u32) -> LoopTurnResult {
        if turn == 1 {
            enqueue_session_input(log, InboxTarget::NextTurn, input("count"), 0).unwrap();
        }
        let driver = AgentLoopDriver {
            model: self,
            tools: self,
            pipeline: &ToolExecutionPipeline::default(),
            spill: None,
            hooks: self,
            clock: self,
            supervisor: Some(self),
            max_steps_per_turn: if self.mode == "last" { 8 } else { 12 },
        };
        let tools = ToolStep::from_definitions(
            vec![crate::tool_definition::ToolDefinition::new(
                "count",
                "count",
                json!({}),
            )],
            &[],
        );
        block_on(driver.run_admitted_turn(
            log,
            TurnRunOptions {
                turn,
                header: &EpochHeader {
                    provider: "local".into(),
                    model: "stub".into(),
                    reasoning_effort: None,
                    max_tokens: None,
                    tool_names: vec![],
                },
                tool_step_provider: &StaticToolStepProvider(&tools),
                budget: CostBudget::default(),
                cancel: Some(&self.cancel),
                max_parallel_tool_calls: 1,
                generation_digest: "test",
                context_window: None,
            },
            turn > 1,
        ))
        .unwrap()
    }
}

#[test]
fn progress_checkpoint_never_replays_the_proposed_batch() {
    use TurnEndReason::{Aborted, AwaitingHuman, Completed};
    for (mode, attempts, calls, reason, exhausted) in [
        ("failure", 6, 7, AwaitingHuman, true),
        ("hang", 2, 7, AwaitingHuman, true),
        ("late", 1, 7, AwaitingHuman, true),
        ("recover", 3, 9, Completed, false),
        ("success", 1, 9, Completed, false),
        ("last", 6, 9, TurnEndReason::MaxSteps, false),
        ("rate", 2, 9, Completed, false),
        ("backoff_cancel", 1, 7, Aborted, false),
        ("auth", 1, 7, AwaitingHuman, false),
        ("revoked", 1, 7, AwaitingHuman, false),
        ("guide", 1, 7, Completed, false),
    ] {
        let fixture = Fixture {
            mode,
            ..Default::default()
        };
        let mut log = SessionLog::new("test");
        assert_eq!(fixture.run(&mut log, 1).reason, reason, "{mode}");
        assert_eq!(fixture.reviews.load(SeqCst), attempts, "{mode}");
        assert_eq!(fixture.dispatched.load(SeqCst), calls, "{mode}");
        assert_eq!(
            log.iter_events()
                .filter(|e| matches!(e.payload, SessionEventPayload::ToolResult { step: 8, .. }))
                .count(),
            2
        );
        let reviews = payloads(&log, REVIEW);
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0]["attempt"], attempts, "{mode}");
        assert_eq!(reviews[0]["exhausted"], exhausted, "{mode}");
        assert_eq!(reviews[0]["deadline_ms"], 120000);
        let reservations = payloads(&log, "supervisor.attempt.v1");
        assert!(reservations.iter().all(|p| p["deadline_ms"] == 120000));
        if mode == "hang" {
            assert_eq!(fixture.now_ms(), 120000);
        }
        if mode == "failure" {
            assert_eq!(reservations.len(), 6);
        }
        if mode == "rate" {
            assert_eq!(fixture.now_ms(), 4000);
        }
        if mode == "guide" {
            assert_eq!(reviews[0]["decision"], "guided");
        }
        assert!(!format!("{reviews:?}{reservations:?}").contains("private-provider-message"));
    }
}

#[test]
fn reassessment_reuses_exact_pre_dispatch_evidence_before_any_new_model() {
    for mode in ["failure", "reassess"] {
        let fixture = Fixture {
            mode,
            ..Default::default()
        };
        let mut log = SessionLog::new("test");
        assert_eq!(
            fixture.run(&mut log, 1).reason,
            TurnEndReason::AwaitingHuman
        );
        log = SessionLog::from_events("test", log.events().to_vec(), 0).unwrap();
        log.append(SessionEventPayload::PluginCustom{
            plugin_id:RUNTIME.into(),event_type:"supervisor.intervention.v1".into(),
            payload:json!({"turn":2,"step":1,"original_turn":1,"original_step":8,"trigger":"progress_check","action":"reassess"}),
        },fixture.now_ms() as u64,None,vec![],"test",true).unwrap();
        let out = fixture.run(&mut log, 2);
        let continued = mode == "reassess";
        assert_eq!(
            out.reason,
            if continued {
                TurnEndReason::Completed
            } else {
                TurnEndReason::AwaitingHuman
            }
        );
        assert_eq!(out.steps_executed, u32::from(continued));
        assert_eq!(fixture.reviews.load(SeqCst), if continued { 7 } else { 12 });
        assert_eq!(fixture.dispatched.load(SeqCst), 7);
        assert_eq!(fixture.generations.load(SeqCst), 8 + u32::from(continued));
    }
}

#[test]
fn restart_during_review_skips_only_the_batch_known_to_be_unissued() {
    let fixture = Fixture {
        mode: "success",
        ..Default::default()
    };
    let mut log = SessionLog::new("test");
    assert_eq!(fixture.run(&mut log, 1).reason, TurnEndReason::Completed);
    for (boundary, expected) in [
        (ATTEMPT, "TOOL_BATCH_SKIPPED"),
        ("tool.dispatch.v1", "TOOL_CALL_INTERRUPTED"),
    ] {
        let cut = log
            .iter_events()
            .position(|e| {
                matches!(&e.payload, SessionEventPayload::PluginCustom { event_type, payload, .. }
                if event_type == boundary && payload["turn"] == 1 && payload["step"] == 8)
            })
            .unwrap();
        let mut recovered =
            SessionLog::from_events("test", log.events()[..=cut].to_vec(), 0).unwrap();
        let before = fixture.dispatched.load(SeqCst);
        assert_eq!(
            fixture.run(&mut recovered, 2).reason,
            TurnEndReason::Completed
        );
        assert_eq!(fixture.dispatched.load(SeqCst), before);
        let codes = recovered
            .iter_events()
            .filter_map(|e| match &e.payload {
                SessionEventPayload::ToolResult {
                    turn: 1,
                    step: 8,
                    error: Some(error),
                    ..
                } => Some(error.code.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(codes, [expected; 2]);
    }
}

#[test]
fn steering_cannot_reset_correction_budget_on_the_same_task() {
    use SessionEventPayload as Event;
    let mut log = SessionLog::new("correction");
    let marker = |kind: &str, payload| Event::PluginCustom {
        plugin_id: RUNTIME.into(),
        event_type: kind.into(),
        payload,
    };
    let append = |log: &mut SessionLog, event| {
        let op = matches!(event, Event::UserMessage { .. }).then_some(SurfaceOp::Append);
        log.append(event, 0, op, vec![], "test", false).unwrap();
    };
    let steer = |id: &str| Event::UserMessage {
        source: MessageSource::User,
        message_id: id.into(),
        content: vec![],
    };
    append(&mut log, marker("operation.bound.v1", json!({"turn":1})));
    append(&mut log, Event::TurnStart { turn: 1 });
    append(
        &mut log,
        marker(REVIEW, json!({"turn":1,"decision":"corrected"})),
    );
    append(&mut log, Event::StepStart { turn: 1, step: 3 });
    append(&mut log, steer("live"));
    assert!(correction_state(&log).0);
    append(
        &mut log,
        Event::TurnEnd {
            turn: 1,
            reason: TurnEndReason::AwaitingHuman,
        },
    );
    append(
        &mut log,
        marker("operation.bound.v1", json!({"turn":2,"parent":{"turn":1}})),
    );
    append(&mut log, Event::TurnStart { turn: 2 });
    append(&mut log, steer("late"));
    assert!(correction_state(&log).0);
    append(
        &mut log,
        Event::TurnEnd {
            turn: 2,
            reason: TurnEndReason::Completed,
        },
    );
    append(
        &mut log,
        marker("operation.bound.v1", json!({"turn":3,"parent":null})),
    );
    append(&mut log, Event::TurnStart { turn: 3 });
    append(&mut log, steer("independent"));
    assert!(!correction_state(&log).0);
}
