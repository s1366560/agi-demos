//! Supervisor judgments are part of the durable session, independent of model retries.
use super::*;
use crate::agent::doom_loop::Health;

const REVIEW: &str = "supervisor.review.v1";
const RUNTIME: &str = "agistack.agent-runtime";

pub(super) enum Signal {
    Batch { repeated: bool },
    Budget,
}

pub(super) enum Review {
    Continue,
    Correct(String),
    Stop(TurnEndReason),
}

/// Walk the durable history rather than the compacted model surface. Injected
/// messages (including continuation markers) do not buy a new adjustment.
fn correction_state(session: &SessionLog) -> (bool, bool, u32) {
    let mut steps = 0;
    let mut reviewed = false;
    for event in session.iter_events().rev() {
        match &event.payload {
            SessionEventPayload::AssistantMessage {
                interrupted: false, ..
            } if !reviewed => steps += 1,
            SessionEventPayload::UserMessage {
                source: MessageSource::User,
                ..
            } => break,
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

impl AgentLoopDriver<'_> {
    pub(super) async fn review_progress(
        &self,
        session: &mut SessionLog,
        options: &TurnRunOptions<'_>,
        step: u32,
        signal: Signal,
    ) -> CoreResult<Review> {
        let Some(supervisor) = self.supervisor else {
            return Ok(Review::Continue);
        };
        let (corrected, follow_up, unreviewed_steps) = correction_state(session);
        let trigger = if matches!(signal, Signal::Budget) {
            TriggerReason::CostCeiling
        } else if follow_up {
            TriggerReason::AfterCorrection
        } else if matches!(signal, Signal::Batch { repeated: true }) {
            TriggerReason::DoomLoop
        } else if unreviewed_steps >= 8 {
            TriggerReason::ProgressCheck
        } else {
            return Ok(Review::Continue);
        };
        let turn = options.turn;
        self.hooks.on_session_progress(session, turn, step).await?;
        let transcript = build_supervisor_transcript(session, SUPERVISOR_TRANSCRIPT_WINDOW);
        let review = async {
            self.hooks.check_model_attempt()?;
            let deadline = self.now_ms().saturating_add(30_000);
            let review = supervisor.review(trigger, u64::from(step), &transcript);
            if let Some(timer) = self.clock.timer_ms(30_000) {
                use futures::future::{select, Either};
                match select(review, timer).await {
                    Either::Left((out, _)) if self.now_ms() < deadline => out,
                    _ => Err(crate::ports::CoreError::Llm("SUPERVISOR_TIMEOUT".into())),
                }
            } else {
                review.await
            }
        };
        let result = match options.cancel {
            Some(token) => token.until_cancelled(review).await,
            None => Some(review.await),
        };
        let cancelled = match &result {
            None => true,
            Some(Err(error)) => error.is_cancelled(),
            Some(Ok(_)) => false,
        };
        let verdict = result.as_ref().and_then(|r| r.as_ref().ok());
        let (decision, action) = match verdict {
            None if cancelled => ("cancelled", Review::Stop(TurnEndReason::Aborted)),
            None => ("unavailable", Review::Stop(TurnEndReason::AwaitingHuman)),
            Some(_) if trigger == TriggerReason::CostCeiling => {
                ("budget_exhausted", Review::Stop(TurnEndReason::MaxSteps))
            }
            Some(v) if matches!(v.health, Health::Looping | Health::Stalled) => {
                if corrected || step >= self.max_steps_per_turn {
                    ("paused", Review::Stop(TurnEndReason::AwaitingHuman))
                } else {
                    ("corrected", Review::Correct(v.rationale.clone()))
                }
            }
            Some(v) if v.next == NextAction::Continue => ("continue", Review::Continue),
            Some(_) => ("paused", Review::Stop(TurnEndReason::AwaitingHuman)),
        };
        session.append(
            SessionEventPayload::PluginCustom {
                plugin_id: RUNTIME.into(),
                event_type: REVIEW.into(),
                payload: serde_json::json!({
                    "turn":turn, "step":step, "trigger":trigger, "decision":decision,
                    "tool":"submit_supervisor_verdict", "verdict":verdict,
                    "transcript_entries":transcript.len()
                }),
            },
            self.now_ms(),
            None,
            vec![],
            options.generation_digest,
            true,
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
            (ms == 30_000).then(|| Box::pin(async {}) as BoxFuture<'_, ()>)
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
                    self.elapsed.store(30_001, Ordering::SeqCst);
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
