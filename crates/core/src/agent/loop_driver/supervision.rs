//! Supervisor judgments are part of the durable session, independent of model retries.
mod retry;
use super::*;
use crate::agent::{doom_loop::Health, session::RequestContext};
use retry::{Evaluation, Evidence};

pub(super) const ATTEMPT: &str = "supervisor.attempt.v1";
const INTERVENTION: &str = "supervisor.intervention.v1";
const REVIEW: &str = "supervisor.review.v1";
const RUNTIME: &str = "agistack.agent-runtime";

/// A supervisor reservation is written before any middleware can be entered.
/// A legacy call without this evidence, or a step which crossed the dispatch
/// fence, must retain the ordinary unknown-effect recovery path.
pub(super) fn unissued(session: &SessionLog, turn: u32, step: u32) -> bool {
    let mut reserved = false;
    for event in session.iter_events().rev() {
        match &event.payload {
            SessionEventPayload::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == RUNTIME && payload["turn"] == turn && payload["step"] == step => {
                match event_type.as_str() {
                    "tool.dispatch.v1" => return false,
                    REVIEW if payload["decision"] == "continue" => return false,
                    ATTEMPT => reserved = true,
                    _ => (),
                }
            }
            SessionEventPayload::AssistantMessage {
                turn: t, step: s, ..
            } if *t == turn && *s == step => return reserved,
            _ => (),
        }
    }
    false
}

pub(super) enum Signal {
    Batch {
        repeated: bool,
    },
    Budget,
    Reassess {
        trigger: TriggerReason,
        original_turn: u32,
        original_step: u32,
        confirmed_target: Option<RequestContext>,
    },
}

pub(super) enum Review {
    Continue,
    Correct(String),
    Guided,
    Stop(TurnEndReason),
}

/// A queued user steer belongs to the current task, including one delivered
/// on the first step of a continuation. Bound operations carry the parent
/// link. Legacy turns without a binding end at their initiating user turn.
fn task_history(session: &SessionLog) -> impl Iterator<Item = &SessionEventPayload> {
    let mut received_user = false;
    session
        .iter_events()
        .rev()
        .map(|e| &e.payload)
        .take_while(move |event| {
            match event {
                SessionEventPayload::UserMessage {
                    source: MessageSource::User,
                    ..
                } => {
                    received_user = true;
                }
                SessionEventPayload::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == RUNTIME && event_type == "operation.bound.v1" => {
                    if payload["parent"].is_null() {
                        return false;
                    }
                    received_user = false;
                }
                SessionEventPayload::TurnEnd { .. } if received_user => return false,
                _ => (),
            }
            true
        })
}

fn correction_state(session: &SessionLog) -> (bool, bool, u32) {
    let mut steps = 0;
    let mut reviewed = false;
    for event in task_history(session) {
        match event {
            SessionEventPayload::AssistantMessage {
                interrupted: false, ..
            } if !reviewed => steps += 1,
            SessionEventPayload::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == RUNTIME && event_type == REVIEW => {
                if payload["decision"] == "corrected" {
                    return (true, !reviewed, steps);
                }
                reviewed = true;
            }
            _ => {}
        }
    }
    (false, false, steps)
}

/// Follow a server-admitted continuation back to the original proposal.
/// Never treat ordinary chat or a raw approval reply as a supervisor decision.
pub(super) fn reassessment(session: &SessionLog, turn: u32) -> CoreResult<Option<Signal>> {
    let invalid = || crate::ports::CoreError::Checkpoint("SUPERVISOR_HISTORY_UNAVAILABLE".into());
    let Some(input) = session.iter_events().rev().find_map(|e| match &e.payload {
        SessionEventPayload::PluginCustom {
            plugin_id,
            event_type,
            payload,
        } if plugin_id == RUNTIME && event_type == INTERVENTION && payload["turn"] == turn => {
            Some(payload)
        }
        _ => None,
    }) else {
        return Ok(None);
    };
    if input["action"] != "reassess" {
        return Ok(None);
    }
    let previous = |value: &serde_json::Value| {
        value
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
    };
    let parent = previous(&input["parent_turn"])
        .or_else(|| previous(&input["original_turn"]))
        .filter(|n| *n < turn)
        .ok_or_else(invalid)?;
    let step = previous(&input["parent_step"])
        .or_else(|| previous(&input["original_step"]))
        .ok_or_else(invalid)?;
    let review = session
        .iter_events()
        .rev()
        .find_map(|e| match &e.payload {
            SessionEventPayload::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == RUNTIME
                && event_type == REVIEW
                && payload["turn"] == parent
                && payload["step"] == step =>
            {
                Some(payload)
            }
            _ => None,
        })
        .ok_or_else(invalid)?;
    let trigger: TriggerReason =
        serde_json::from_value(review["trigger"].clone()).map_err(|_| invalid())?;
    if review["trigger"] != input["trigger"]
        || review["decision"] != "unavailable"
        || trigger == TriggerReason::CostCeiling
    {
        return Err(invalid());
    }
    let original_turn = previous(&review["original_turn"]).unwrap_or(parent);
    let original_step = previous(&review["original_step"]).unwrap_or(step);
    if original_turn > parent
        || input["original_turn"] != original_turn
        || input["original_step"] != original_step
    {
        return Err(invalid());
    }
    // Propagate an explicit endpoint change across failed re-evaluations,
    // which do not themselves generate an ordinary model RequestContext.
    let confirmed = if input["confirmed_target"].is_null() {
        &review["confirmed_target"]
    } else {
        &input["confirmed_target"]
    };
    let confirmed_target = if confirmed.is_null() {
        None
    } else {
        Some(serde_json::from_value(confirmed.clone()).map_err(|_| invalid())?)
    };
    Ok(Some(Signal::Reassess {
        confirmed_target,
        trigger,
        original_turn,
        original_step,
    }))
}

pub(super) fn detector(session: &SessionLog, continuation: bool) -> DoomLoopDetector {
    let mut detector = DoomLoopDetector::new(8, 3);
    if continuation {
        let recent: Vec<_> = task_history(session)
            .filter_map(|event| match event {
                SessionEventPayload::ToolCall {
                    name,
                    raw_arguments,
                    ..
                } => Some(canonical_call_fingerprint(name, raw_arguments)),
                _ => None,
            })
            .take(8)
            .collect();
        for key in recent.iter().rev() {
            detector.observe(key);
        }
    }
    detector
}

pub(super) fn advice(
    session: &mut SessionLog,
    options: &TurnRunOptions<'_>,
    step: u32,
    advice: &str,
    now: u64,
) -> CoreResult<()> {
    let text = format!(
        "[Runtime supervisor advice, no new permissions] Replan within the original task. {advice}"
    );
    session.append(
        SessionEventPayload::UserMessage {
            message_id: format!("supervisor-{}-{step}", options.turn),
            content: vec![ContentBlock::Text { text }],
            source: MessageSource::Injected {
                producer: "runtime-supervisor".into(),
            },
        },
        now,
        Some(SurfaceOp::Append),
        vec![],
        options.generation_digest,
        false,
    )?;
    Ok(())
}

impl AgentLoopDriver<'_> {
    pub(super) async fn review_progress(
        &self,
        session: &mut SessionLog,
        options: &TurnRunOptions<'_>,
        step: u32,
        signal: Signal,
        tracker: &mut CostTracker,
    ) -> CoreResult<Review> {
        if self.supervisor.is_none() && !matches!(signal, Signal::Reassess { .. }) {
            return Ok(if matches!(signal, Signal::Budget) {
                Review::Stop(TurnEndReason::MaxSteps)
            } else {
                Review::Continue
            });
        }
        let (corrected, follow_up, unreviewed_steps) = correction_state(session);
        // A progress check on the final step already consumed this decision's
        // request window. A hard ceiling can stop it but cannot open another.
        if matches!(signal, Signal::Budget) && session.iter_events().rev().any(|event| {
            matches!(&event.payload, SessionEventPayload::PluginCustom { plugin_id, event_type, payload }
                if plugin_id == RUNTIME && event_type == REVIEW && payload["turn"] == options.turn && payload["step"] == step)
        }) {
            return Ok(Review::Stop(TurnEndReason::MaxSteps));
        }
        let trigger = match signal {
            Signal::Budget => TriggerReason::CostCeiling,
            Signal::Reassess { trigger, .. } => trigger,
            Signal::Batch { .. } if follow_up => TriggerReason::AfterCorrection,
            Signal::Batch { repeated: true } => TriggerReason::DoomLoop,
            Signal::Batch { .. } if unreviewed_steps >= 8 => TriggerReason::ProgressCheck,
            _ => return Ok(Review::Continue),
        };
        let turn = options.turn;
        let mut state = Evaluation::new(self.now_ms());
        let reassess = matches!(signal, Signal::Reassess { .. });
        let (original_turn, original_step) = match signal {
            Signal::Reassess {
                original_turn,
                original_step,
                ..
            } => (original_turn, original_step),
            _ => (turn, step),
        };
        let through = reassess
            .then(|| {
                session.iter_events().rev().find_map(|e| match &e.payload {
                    SessionEventPayload::AssistantMessage {
                        turn,
                        step,
                        interrupted: false,
                        tool_calls,
                        ..
                    } if *turn == original_turn
                        && *step == original_step
                        && !tool_calls.is_empty() =>
                    {
                        Some(e.seq)
                    }
                    _ => None,
                })
            })
            .flatten();
        let transcript =
            build_supervisor_transcript(session, SUPERVISOR_TRANSCRIPT_WINDOW, through);
        let confirmed_target = match &signal {
            Signal::Reassess {
                confirmed_target, ..
            } => confirmed_target.as_ref(),
            _ => None,
        };
        let target = match confirmed_target {
            Some(t) if t.provider != options.header.provider || t.model != options.header.model => {
                None
            }
            Some(t) if t.provider != "auto" => Some(t.clone()),
            _ => session.fold_request_context(),
        };
        if transcript.is_empty() || reassess && through.is_none() {
            state.stop("SUPERVISOR_HISTORY_UNAVAILABLE", false);
        } else if let (Some(supervisor), Some(target)) = (self.supervisor, target.as_ref()) {
            self.evaluate(
                session,
                options,
                Evidence {
                    supervisor,
                    transcript: &transcript,
                    target,
                    trigger,
                    step,
                    original_step,
                },
                &mut state,
                tracker,
            )
            .await?;
        } else {
            state.stop("SUPERVISOR_ROUTE_UNAVAILABLE", false);
        }
        // Live steer is drained by the host hook. Do not dispatch a proposal
        // that predates a new user instruction, even after a healthy verdict.
        let mut guided = false;
        if state.verdict.is_some() && matches!(signal, Signal::Batch { .. }) {
            self.hooks.on_after_model(session, turn, step).await?;
            guided = fold_session_inbox(session)?
                .next_step
                .iter()
                .any(|item| matches!(item.source, MessageSource::User));
            self.review_allowed(options.cancel, &mut state);
        }
        let verdict = state.verdict.as_ref();
        let final_round = !reassess && (step >= self.max_steps_per_turn || tracker.final_round());
        let ceiling = trigger == TriggerReason::CostCeiling
            || tracker.batch_denied()
            || (final_round && verdict.is_none());
        let (decision, action) = match verdict {
            _ if state.cancelled() => ("cancelled", Review::Stop(TurnEndReason::Aborted)),
            _ if ceiling => ("budget_exhausted", Review::Stop(TurnEndReason::MaxSteps)),
            None => ("unavailable", Review::Stop(TurnEndReason::AwaitingHuman)),
            Some(v) if matches!(v.health, Health::Looping | Health::Stalled) => {
                if corrected || final_round {
                    ("paused", Review::Stop(TurnEndReason::AwaitingHuman))
                } else {
                    ("corrected", Review::Correct(v.rationale.clone()))
                }
            }
            Some(v) if v.next == NextAction::Continue && guided => ("guided", Review::Guided),
            Some(v) if v.next == NextAction::Continue => ("continue", Review::Continue),
            Some(_) => ("paused", Review::Stop(TurnEndReason::AwaitingHuman)),
        };
        session.append(
            SessionEventPayload::PluginCustom {
                plugin_id: RUNTIME.into(),
                event_type: REVIEW.into(),
                payload: serde_json::json!({
                    "turn":turn, "step":step, "trigger":trigger, "decision":decision,
                    "original_turn":original_turn, "original_step":original_step,
                    "confirmed_target":confirmed_target,
                    "tool":"submit_supervisor_verdict",
                    "verdict":verdict.map(|v|serde_json::json!({"health":v.health,"next":v.next})), "usage":state.usage,
                    "transcript_entries":transcript.len(), "code":state.code,
                    "exhausted":state.exhausted && !ceiling, "attempt":state.attempt,
                    "deadline_ms":state.deadline_ms, "started_ms":state.started_ms,
                    "elapsed_ms":self.now_ms().saturating_sub(state.started_ms),
                    "truncations":state.truncations, "format_errors":state.format_errors,
                }),
            },self.now_ms(),None,vec![],options.generation_digest,true,
        )?;
        Ok(action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::{
        doom_loop::SupervisorVerdict, session::ToolCallSpec, types::TranscriptEntry,
    };
    use crate::ports::{Clock, CoreError};
    use async_trait::async_trait;
    use futures::{
        executor::block_on,
        future::{pending, BoxFuture},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Scenario {
        cancel: LoopCancellation,
        mode: &'static str,
        calls: AtomicUsize,
        elapsed: AtomicUsize,
    }

    impl Clock for Scenario {
        fn now_ms(&self) -> i64 {
            self.elapsed.load(Ordering::SeqCst) as i64
        }
        fn timer_ms(&self, ms: u64) -> Option<BoxFuture<'_, ()>> {
            (ms == 60_000).then(|| Box::pin(async {}) as BoxFuture<'_, ()>)
        }
    }

    #[async_trait]
    impl SurfaceModelPort for Scenario {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[crate::DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.mode == "restart" && n == 1 {
                return Err(CoreError::Llm("FIRST_TOKEN_TIMEOUT: interrupted".into()));
            }
            Ok(ModelStepOutput {
                content: vec![
                    ContentBlock::Text {
                        text: "x".repeat(2048)
                    };
                    8
                ],
                tool_calls: if n == 0 || self.mode == "restart" {
                    let count = if n == 0 { 3 } else { 1 };
                    (0..count)
                        .map(|i| ToolCallSpec {
                            call_id: format!("a{n}-{i}"),
                            name: "poll".into(),
                            raw_arguments: "{}".into(),
                        })
                        .collect()
                } else {
                    Vec::new()
                },
                stream: vec![],
                usage: None,
                stop_reason: None,
                resolved_route: None,
            })
        }
    }

    #[async_trait]
    impl ToolHost for Scenario {
        fn list_tools(&self) -> Vec<String> {
            vec!["poll".into()]
        }
        async fn call(&self, _: &str, _: &str) -> CoreResult<String> {
            assert_eq!(self.mode, "poll");
            Ok("progress".into())
        }
    }

    #[async_trait]
    impl ToolStepProvider for Scenario {
        async fn resolve_tool_step(&self, _: &SessionLog, _: u32, _: u32) -> CoreResult<ToolStep> {
            if self.mode == "discovery" {
                self.cancel.cancel();
                return pending().await;
            }
            Ok(ToolStep::from_definitions(
                vec![crate::tool_definition::ToolDefinition::new(
                    "poll",
                    "poll",
                    serde_json::json!({}),
                )],
                &[],
            ))
        }
    }

    #[async_trait]
    impl LoopHookPort for Scenario {
        fn check_model_attempt(&self) -> CoreResult<()> {
            if self.mode == "revoked" && self.calls.load(Ordering::SeqCst) > 0 {
                return Err(CoreError::Harness("PLUGIN_REVALIDATION_REQUIRED".into()));
            }
            Ok(())
        }
    }

    #[async_trait]
    impl SupervisorPort for Scenario {
        async fn review(
            &self,
            _: TriggerReason,
            _: u64,
            transcript: &[TranscriptEntry],
        ) -> CoreResult<SupervisorVerdict> {
            assert!(!transcript.is_empty() && transcript.len() <= 16);
            assert!(transcript
                .iter()
                .all(|entry| entry.content.chars().count() <= 1024));
            assert!(transcript.last().unwrap().content.contains("call poll"));
            match self.mode {
                "cancel" => {
                    self.cancel.cancel();
                    pending().await
                }
                "revoked" => panic!("supervisor dispatched after revocation"),
                "provider_cancel" => Err(CoreError::Cancelled("ABORTED".into())),
                "timeout" => pending().await,
                "late" => {
                    self.elapsed.fetch_add(60_001, Ordering::SeqCst);
                    Ok(SupervisorVerdict::new(
                        Health::Healthy,
                        NextAction::Continue,
                        "late untrusted approval",
                    ))
                }
                "restart" => Ok(SupervisorVerdict::new(
                    Health::Looping,
                    NextAction::Reassign,
                    "inspect prior results before polling again",
                )),
                "poll" => Ok(SupervisorVerdict::new(
                    Health::Healthy,
                    NextAction::Continue,
                    "polling normally",
                )),
                _ => Err(CoreError::Llm("private error".into())),
            }
        }
    }

    #[test]
    fn interrupted_review_closes_every_call_and_normal_polling_continues() {
        for (mode, reason) in [
            ("discovery", TurnEndReason::Aborted),
            ("cancel", TurnEndReason::Aborted),
            ("unavailable", TurnEndReason::AwaitingHuman),
            ("provider_cancel", TurnEndReason::Aborted),
            ("revoked", TurnEndReason::AwaitingHuman),
            ("timeout", TurnEndReason::AwaitingHuman),
            ("late", TurnEndReason::AwaitingHuman),
            ("poll", TurnEndReason::Completed),
            ("restart", TurnEndReason::AwaitingHuman),
        ] {
            let mut log = SessionLog::new("test");
            enqueue_session_input(
                &mut log,
                InboxTarget::NextTurn,
                QueuedInput {
                    message_id: "m".into(),
                    source: MessageSource::User,
                    content: vec![ContentBlock::Text {
                        text: "check progress".into(),
                    }],
                },
                0,
            )
            .unwrap();
            let scenario = Scenario {
                mode,
                cancel: LoopCancellation::new(),
                calls: AtomicUsize::new(0),
                elapsed: AtomicUsize::new(1),
            };
            let driver = AgentLoopDriver {
                model: &scenario,
                tools: &scenario,
                pipeline: &ToolExecutionPipeline::default(),
                spill: None,
                hooks: &scenario,
                clock: &scenario,
                supervisor: Some(&scenario),
                max_steps_per_turn: 5,
            };
            let run = |log: &mut SessionLog, turn: u32| {
                block_on(driver.run_admitted_turn(
                    log,
                    TurnRunOptions {
                        turn,
                        header: &EpochHeader {
                            provider: "local".into(),
                            model: "model".into(),
                            reasoning_effort: None,
                            max_tokens: None,
                            tool_names: vec![],
                        },
                        tool_step_provider: &scenario,
                        budget: CostBudget::default(),
                        cancel: Some(&scenario.cancel),
                        max_parallel_tool_calls: 1,
                        generation_digest: "test",
                        context_window: None,
                    },
                    turn > 1,
                ))
            };
            let result = if mode == "restart" {
                assert!(run(&mut log, 1).is_err());
                log = SessionLog::from_events("test", log.events().to_vec(), 0).unwrap();
                let result = run(&mut log, 2).unwrap();
                assert_eq!(log.iter_events().filter(|ev| matches!(&ev.payload, SessionEventPayload::PluginCustom{payload,..} if payload["decision"]=="corrected")).count(),1);
                assert!(log.iter_events().any(|ev| matches!(&ev.payload, SessionEventPayload::PluginCustom{payload,..} if payload["trigger"]=="after_correction" && payload["decision"]=="paused")));
                result
            } else {
                run(&mut log, 1).unwrap()
            };
            assert_eq!(result.reason, reason, "{mode}");
            assert!(fold_session_inbox(&log).unwrap().next_turn.is_empty());
            assert_eq!(
                log.iter_events()
                    .filter(|ev| matches!(ev.payload, SessionEventPayload::ToolResult { .. }))
                    .count(),
                match mode {
                    "discovery" => 0,
                    "restart" => 4,
                    _ => 3,
                }
            );
            assert_eq!(
                scenario.calls.load(Ordering::SeqCst),
                match mode {
                    "discovery" => 0,
                    "poll" => 2,
                    "restart" => 3,
                    _ => 1,
                }
            );
        }
    }
}

#[cfg(test)]
mod retry_tests;
