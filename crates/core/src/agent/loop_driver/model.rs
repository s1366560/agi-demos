//! One budget for all attempts at a logical model step, including routing,
//! backoff and pre-generation context repair. No runtime-specific timers.
use super::{
    helpers::{attempt_diagnostic, maybe_emit_request_header, reconstruct_partial_content},
    AgentLoopDriver, LoopCancellation, ModelStepOutput, ModelStepRequest, StepErrorRecovery,
    StepRoute,
};
use crate::agent::projections::AssistantStreamFrame;
use crate::agent::session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, EpochHeader, MessageSource,
    SessionEventPayload as Event, SessionLog, SurfaceOp,
};
use crate::ports::{CoreError, CoreResult};
use crate::tool_definition::ToolDefinition;
use futures::future::{select, Either};
use std::sync::{atomic::Ordering, Mutex};

const WINDOW_MS: u64 = 300_000;
const MAX_STARTS: u32 = 6;
const ATTEMPT: &str = "model.attempt.v1";
const RUNTIME: &str = "agistack.agent-runtime";

pub(super) fn already_started(event: &Event, turn: u32) -> bool {
    match event {
        Event::AssistantAttempt { turn: prior, .. }
        | Event::AssistantMessage { turn: prior, .. } => *prior == turn,
        Event::PluginCustom {
            plugin_id,
            event_type,
            payload,
        } => {
            plugin_id == RUNTIME
                && matches!(event_type.as_str(), ATTEMPT | "supervisor.attempt.v1")
                && payload["turn"] == turn
        }
        _ => false,
    }
}

pub(super) struct ModelStep<'a> {
    pub header: &'a EpochHeader,
    pub tools: &'a [ToolDefinition],
    pub turn: u32,
    pub step: u32,
    pub cancel: Option<&'a LoopCancellation>,
    pub digest: &'a str,
    pub header_generation: &'a mut u64,
    pub final_text: &'a mut Option<String>,
}

fn transient(code: &str) -> bool {
    matches!(
        code,
        "FIRST_TOKEN_TIMEOUT" | "CONNECT_FAILED" | "TRANSPORT_FAILED" | "STREAM_INTERRUPTED"
    )
}

async fn cancellable<T>(
    cancel: Option<&LoopCancellation>,
    work: impl std::future::Future<Output = CoreResult<T>>,
) -> CoreResult<T> {
    match cancel {
        Some(token) => token
            .until_cancelled(work)
            .await
            .unwrap_or_else(|| Err(CoreError::Cancelled("ABORTED: model cancelled".into()))),
        None => work.await,
    }
}

impl AgentLoopDriver<'_> {
    async fn generate(
        &self,
        req: &ModelStepRequest<'_>,
        on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
        cancel: Option<&LoopCancellation>,
        route: &StepRoute,
        remaining: u64,
    ) -> CoreResult<ModelStepOutput> {
        let generation = self.model.stream_attempt(req, on_frame, cancel, route);
        cancellable(cancel, async {
            if let Some(timer) = self.clock.timer_ms(remaining) {
                match select(generation, timer).await {
                    Either::Left((out, _)) => out,
                    Either::Right(_) => Err(CoreError::Llm(
                        "FIRST_TOKEN_TIMEOUT: generation deadline".into(),
                    )),
                }
            } else {
                generation.await
            }
        })
        .await
    }

    pub(super) async fn generate_step(
        &self,
        session: &mut SessionLog,
        scope: ModelStep<'_>,
    ) -> CoreResult<ModelStepOutput> {
        let ModelStep {
            header,
            tools,
            turn,
            step,
            cancel,
            digest,
            header_generation,
            final_text,
        } = scope;
        let mut route = StepRoute::default();
        let started = self.now_ms();
        let mut deadline = started.saturating_add(WINDOW_MS);
        let mut attempt = 1;
        // Commit the first reservation together with the existing pre-model
        // flush. A hard crash can predate both the first chunk and the error.
        // Subsequent attempts already have model.retry.v1 reservations.
        session.append(
            Event::PluginCustom {
                plugin_id: RUNTIME.into(),
                event_type: ATTEMPT.into(),
                payload: serde_json::json!({
                    "turn": turn, "step": step, "attempt": attempt,
                    "deadline_ms": deadline, "limit_ms": deadline.saturating_add(WINDOW_MS),
                }),
            },
            started,
            None,
            vec![],
            digest,
            true,
        )?;
        self.hooks.on_session_progress(session, turn, step).await?;
        loop {
            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                return Err(CoreError::Cancelled("ABORTED: model cancelled".into()));
            }
            if session.surface().replace_generation() > *header_generation {
                maybe_emit_request_header(
                    session,
                    header,
                    true,
                    header_generation,
                    self.now_ms(),
                    digest,
                )?;
                self.hooks.on_session_progress(session, turn, step).await?;
            }
            let derived = session.derive_messages();
            route.last_input_seq = derived.iter().rev().find_map(|message| {
                match &session.event(message.seq)?.payload {
                    Event::UserMessage {
                        source: MessageSource::Injected { producer, .. },
                        ..
                    } if producer == "runtime_reminder" => None,
                    Event::UserMessage { .. } => Some(message.seq),
                    _ => None,
                }
            });
            let req = ModelStepRequest {
                header,
                messages: &derived,
                tools,
                cache_hints: vec![
                    CacheControlHint::SystemPrefix,
                    CacheControlHint::ToolDefinitions,
                    CacheControlHint::LastUserTurn,
                ],
                turn,
                step,
            };
            let captured = Mutex::new(Vec::new());
            let on_frame = |delta: CompactStreamFrame| {
                if let Ok(mut guard) = captured.lock() {
                    guard.push(delta.clone());
                }
                self.hooks
                    .on_stream_frame(&AssistantStreamFrame::Chunk { turn, step, delta });
            };
            self.hooks.check_model_attempt()?;
            let remaining = deadline.saturating_sub(self.now_ms()).min(WINDOW_MS);
            // Flushing the reservation or deriving context can exhaust a
            // window. Charge it as an empty attempt so the failure remains
            // resumable even if no provider was contacted.
            let out = if remaining == 0 {
                Err(CoreError::Llm(
                    "FIRST_TOKEN_TIMEOUT: retry budget exhausted".into(),
                ))
            } else {
                self.hooks
                    .on_stream_frame(&AssistantStreamFrame::Start { turn, step });
                self.generate(&req, &on_frame, cancel, &route, remaining)
                    .await
            };
            // Both futures may become ready during a single poll (e.g. a
            // blocked executor). A late completion is evidence of generation,
            // even for a non-streaming provider. Never act on its tool calls.
            let late = out.is_ok() && self.now_ms() >= deadline;
            let out = if late {
                Err(CoreError::Llm(
                    "PARTIAL_RESPONSE: generation deadline".into(),
                ))
            } else {
                out
            };
            if remaining > 0 {
                self.hooks.on_stream_frame(&AssistantStreamFrame::End {
                    turn,
                    step,
                    interrupted: out.is_err(),
                });
            }
            let err = match out {
                Ok(out) => return Ok(out),
                Err(err) => err,
            };
            let now = self.now_ms();
            if attempt == 1 {
                deadline = now.min(deadline).saturating_add(WINDOW_MS);
            }
            let mut frames = captured.into_inner().unwrap_or_default();
            let partial =
                late || !frames.is_empty() || route.partial_decision.load(Ordering::Acquire);
            // Inspect *before* filtering. Reasoning and incomplete tool arguments
            // suppress replay even though they never belong in an error receipt.
            frames.retain(|f| matches!(f, CompactStreamFrame::TextDelta { .. }));
            let (mut code, id) =
                attempt_diagnostic(&err, session.id(), (turn, step, attempt - 1), now);
            if partial && !err.is_cancelled() {
                code = "PARTIAL_RESPONSE".into();
            }
            session.append(
                Event::AssistantAttempt {
                    failure_code: Some(code.clone()),
                    diagnostic_id: Some(id),
                    network_error: match &err {
                        CoreError::ModelNetwork(e) => Some(e.clone()),
                        _ => None,
                    },
                    turn,
                    step,
                    stream: frames.clone(),
                    usage: None,
                },
                now,
                None,
                vec![],
                digest,
                false,
            )?;
            if partial {
                let content = reconstruct_partial_content(&frames);
                if let Some(ContentBlock::Text { text }) = content.first() {
                    *final_text = Some(text.clone());
                    session.append(
                        Event::AssistantMessage {
                            turn,
                            step,
                            content,
                            tool_calls: vec![],
                            stream: frames,
                            usage: None,
                            interrupted: true,
                        },
                        now,
                        Some(SurfaceOp::Append),
                        vec![],
                        digest,
                        false,
                    )?;
                }
                return Err(err);
            }
            if err.is_cancelled() || attempt >= MAX_STARTS || now >= deadline {
                return Err(err);
            }
            let delay_ms = if transient(&code) {
                250u64 << (attempt - 1)
            } else if crate::agent::compaction_seam::can_replan_before_generation(&err)
                && self
                    .hooks
                    .on_request_error(session, turn, step, &err)
                    .await?
                    == StepErrorRecovery::Retry
            {
                // A confirmed admission refusal can replan, but does not give
                // the step a fresh time window or reset the attempt number.
                0
            } else {
                return Err(err);
            };
            if self.now_ms().saturating_add(delay_ms) >= deadline {
                return Err(err);
            }
            attempt += 1;
            let payload = serde_json::json!({
                "turn": turn, "step": step, "attempt": attempt,
                "deadline_ms": deadline, "delay_ms": delay_ms, "code": code,
            });
            session.append(
                Event::PluginCustom {
                    plugin_id: RUNTIME.into(),
                    event_type: "model.retry.v1".into(),
                    payload,
                },
                self.now_ms(),
                None,
                vec![],
                digest,
                true,
            )?;
            self.hooks.on_session_progress(session, turn, step).await?;
            if delay_ms > 0 {
                if self.now_ms().saturating_add(delay_ms) >= deadline {
                    return Err(err);
                }
                let Some(timer) = self.clock.timer_ms(delay_ms) else {
                    return Err(err);
                };
                cancellable(cancel, async {
                    timer.await;
                    Ok(())
                })
                .await?;
            }
        }
    }
}
