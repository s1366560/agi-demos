//! Event-sourced AgentLoopDriver (ADR-0013, ADR-0016).
//!
//! Enforces the canonical turn/step lifecycle with per-step `ToolStep` freezing,
//! mutable `on_pre_step` admission, `RequestContext` recording, mid-stream
//! `AssistantMessage { interrupted: true }` persistence, and rolling parallel
//! tool execution via `buffer_unordered`.

mod cancel;
pub(crate) mod effects;
pub use effects::{EffectAuthority, EffectCapture, EffectReporter, EffectWork};
mod helpers;
mod model;
mod recovery;
mod supervision;
use supervision::{Review, Signal};
mod types;

pub use cancel::{CancelRegistration, LoopCancellation};
pub use helpers::{drain_agent_inbox_to_session, recover_orphaned_tool_calls};
pub use types::{
    LoopHookPort, LoopTurnResult, ModelStepOutput, ModelStepRequest, NoopLoopHook,
    PreStepAdmission, ResolvedModelRoute, StaticToolStepProvider, StepErrorRecovery, StepRoute,
    SurfaceModelPort, ToolStepProvider, TurnRunOptions,
};

use crate::agent::doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, NextAction, SupervisorPort, TriggerReason,
};
use crate::agent::projections::{
    claim_session_step_batch, enqueue_session_input, fold_session_inbox,
};
use crate::agent::session::{
    ContentBlock, EpochHeader, InboxTarget, MessageSource, QueuedInput, SessionEventPayload,
    SessionLog, StopReason, SurfaceOp, TurnEndReason,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{
    partition_tool_batch, ToolCallContext, ToolExecutionMode, ToolExecutionPipeline,
    ToolPipelineOutcome, ToolStep,
};
use crate::ports::{Clock, CoreResult, ToolHost};

use helpers::{
    build_supervisor_transcript, canonical_call_fingerprint, maybe_emit_request_context,
    maybe_emit_request_header,
};

pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 8;
const SUPERVISOR_TRANSCRIPT_WINDOW: usize = 16;

pub struct AgentLoopDriver<'a> {
    pub model: &'a dyn SurfaceModelPort,
    pub tools: &'a dyn ToolHost,
    pub pipeline: &'a ToolExecutionPipeline,
    pub spill: Option<&'a dyn SpillStorePort>,
    pub hooks: &'a dyn LoopHookPort,
    pub clock: &'a dyn Clock,
    pub supervisor: Option<&'a dyn SupervisorPort>,
    pub max_steps_per_turn: u32,
}

impl<'a> AgentLoopDriver<'a> {
    fn now_ms(&self) -> u64 {
        self.clock.now_ms().max(0) as u64
    }

    pub async fn run_turn(
        &self,
        session: &mut SessionLog,
        turn: u32,
        header: &EpochHeader,
        tool_step: &ToolStep,
        budget: CostBudget,
    ) -> CoreResult<LoopTurnResult> {
        let provider = StaticToolStepProvider(tool_step);
        self.run_turn_with_options(
            session,
            TurnRunOptions {
                turn,
                header,
                tool_step_provider: &provider,
                budget,
                cancel: None,
                max_parallel_tool_calls: DEFAULT_MAX_PARALLEL_TOOL_CALLS,
                generation_digest: "",
                context_window: None,
            },
        )
        .await
    }

    pub async fn run_turn_with_options(
        &self,
        session: &mut SessionLog,
        options: TurnRunOptions<'_>,
    ) -> CoreResult<LoopTurnResult> {
        self.run_admitted_turn(session, options, false).await
    }

    /// Only a fenced continuation may start without a new user message.
    pub async fn run_admitted_turn(
        &self,
        session: &mut SessionLog,
        options: TurnRunOptions<'_>,
        continuation: bool,
    ) -> CoreResult<LoopTurnResult> {
        let turn = options.turn;
        let cancel = options.cancel;
        let parallel_cap = options.max_parallel_tool_calls.max(1);
        let generation_digest = options.generation_digest;

        // A replayed turn cannot mint a new model budget on process restart.
        // An explicit user resume is a distinct successor turn in the journal.
        if session
            .iter_events()
            .rev()
            .any(|e| model::already_started(&e.payload, turn))
        {
            return Err(crate::ports::CoreError::Checkpoint(
                "model attempt already recorded for this turn".into(),
            ));
        }

        // Repair any orphaned tool calls left over from an interrupted prior run.
        self.skip_tools(
            session,
            turn,
            &ToolStep::default(),
            "TOOL_CALL_INTERRUPTED",
            generation_digest,
        )
        .await?;

        let replay = recovery::ReplayIndex::build(session, turn);
        session.append(
            SessionEventPayload::TurnStart { turn },
            self.now_ms(),
            None,
            vec![],
            generation_digest,
            false,
        )?;

        let mut last_header_replace_gen = session.surface().replace_generation();
        let mut step = 1u32;
        let turn_started_ms = self.now_ms();
        let mut tracker = CostTracker::new(options.budget.clone());
        let mut detector = DoomLoopDetector::new(8, 3);
        let mut final_text: Option<String> = None;

        loop {
            // Claim the admitted input even if stop interrupts tool discovery.
            // Otherwise a cancelled message runs when the next turn begins.
            let is_turn_start = step == 1;
            let batch =
                claim_session_step_batch(session, is_turn_start && !continuation, self.now_ms())?;
            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                return self.finish_turn(
                    session,
                    turn,
                    step.saturating_sub(1),
                    TurnEndReason::Aborted,
                    final_text,
                    generation_digest,
                );
            }

            if !options
                .tool_step_provider
                .before_step_checkpoint(session, turn, step)
                .await?
            {
                let reason = if cancel.is_some_and(LoopCancellation::is_cancelled) {
                    TurnEndReason::Aborted
                } else {
                    TurnEndReason::Error
                };
                return self.finish_turn(
                    session,
                    turn,
                    step - 1,
                    reason,
                    final_text,
                    generation_digest,
                );
            }
            let Some(step_tools) = options
                .tool_step_provider
                .discover_with_cancel(session, turn, step, cancel)
                .await?
            else {
                return self.finish_turn(
                    session,
                    turn,
                    step - 1,
                    TurnEndReason::Aborted,
                    final_text,
                    generation_digest,
                );
            };
            let mut step_header = options.header.clone();
            step_header.tool_names = step_tools.tool_names();
            let declared_tools = step_tools.definitions();

            if is_turn_start && batch.is_empty() && !continuation {
                return self.finish_turn(
                    session,
                    turn,
                    0,
                    TurnEndReason::Completed,
                    None,
                    generation_digest,
                );
            }

            let admission = self
                .hooks
                .on_pre_step(session, turn, step, &batch, &step_tools);
            let admission = match cancel {
                Some(token) => token
                    .until_cancelled(admission)
                    .await
                    .transpose()?
                    .unwrap_or_else(|| PreStepAdmission::reject(Some("cancelled".into()))),
                None => admission.await?,
            };
            let (effective_batch, hook_starts_series) = match admission {
                PreStepAdmission::Reject { .. } => {
                    return self.finish_turn(
                        session,
                        turn,
                        step - 1,
                        TurnEndReason::Aborted,
                        final_text,
                        generation_digest,
                    );
                }
                PreStepAdmission::Enter {
                    rewritten_batch,
                    starts_series,
                } => (rewritten_batch.unwrap_or(batch), starts_series),
            };

            session.append(
                SessionEventPayload::StepStart { turn, step },
                self.now_ms(),
                None,
                vec![],
                generation_digest,
                false,
            )?;

            for msg in effective_batch {
                session.append(
                    SessionEventPayload::UserMessage {
                        message_id: msg.message_id,
                        content: msg.content,
                        source: msg.source,
                    },
                    self.now_ms(),
                    Some(SurfaceOp::Append),
                    vec![],
                    generation_digest,
                    false,
                )?;
            }

            if let Err(err) = self.hooks.on_before_model(session, turn, step).await {
                let reason =
                    if cancel.is_some_and(LoopCancellation::is_cancelled) || err.is_cancelled() {
                        TurnEndReason::Aborted
                    } else {
                        TurnEndReason::Error
                    };
                self.close_open_step_and_turn(
                    session,
                    turn,
                    step,
                    reason,
                    final_text,
                    generation_digest,
                );
                return Err(err);
            }
            maybe_emit_request_header(
                session,
                &step_header,
                hook_starts_series,
                &mut last_header_replace_gen,
                self.now_ms(),
                generation_digest,
            )?;
            let model_out = match self
                .generate_step(
                    session,
                    model::ModelStep {
                        header: &step_header,
                        tools: &declared_tools,
                        turn,
                        step,
                        cancel,
                        digest: generation_digest,
                        header_generation: &mut last_header_replace_gen,
                        final_text: &mut final_text,
                    },
                )
                .await
            {
                Ok(out) => out,
                Err(err)
                    if err.is_cancelled() || cancel.is_some_and(LoopCancellation::is_cancelled) =>
                {
                    session.append(
                        SessionEventPayload::StepEnd { turn, step },
                        self.now_ms(),
                        None,
                        vec![],
                        generation_digest,
                        false,
                    )?;
                    return self.finish_turn(
                        session,
                        turn,
                        step,
                        TurnEndReason::Aborted,
                        final_text,
                        generation_digest,
                    );
                }
                Err(err) => {
                    self.close_open_step_and_turn(
                        session,
                        turn,
                        step,
                        TurnEndReason::Error,
                        final_text,
                        generation_digest,
                    );
                    return Err(err);
                }
            };

            maybe_emit_request_context(
                session,
                &step_header,
                model_out.resolved_route.as_ref(),
                options.context_window,
                self.now_ms(),
                generation_digest,
            )?;

            if let Some(usage) = &model_out.usage {
                tracker.add_tokens(usage.prompt_tokens.saturating_add(usage.completion_tokens));
            }

            session.append(
                SessionEventPayload::AssistantMessage {
                    turn,
                    step,
                    content: model_out.content.clone(),
                    tool_calls: model_out.tool_calls.clone(),
                    stream: model_out.stream.clone(),
                    usage: model_out.usage.clone(),
                    interrupted: false,
                },
                self.now_ms(),
                Some(SurfaceOp::Append),
                vec![],
                generation_digest,
                false,
            )?;

            self.hooks.on_after_model(session, turn, step).await?;

            for block in &model_out.content {
                if let ContentBlock::Text { text } = block {
                    if !text.is_empty() {
                        final_text = Some(text.clone());
                    }
                }
            }

            let mut blocked: Option<TurnEndReason> = None;

            if !model_out.tool_calls.is_empty() {
                let mut doom_tripped = false;
                for call in &model_out.tool_calls {
                    session.append(
                        SessionEventPayload::ToolCall {
                            turn,
                            step,
                            call_id: call.call_id.clone(),
                            name: call.name.clone(),
                            raw_arguments: call.raw_arguments.clone(),
                        },
                        self.now_ms(),
                        None,
                        vec![],
                        generation_digest,
                        false,
                    )?;
                    tracker.record_tool_call();
                    let fingerprint = canonical_call_fingerprint(&call.name, &call.raw_arguments);
                    if detector.observe(&fingerprint) {
                        doom_tripped = true;
                    }
                }
                let review = self
                    .review_progress(
                        session,
                        &options,
                        step,
                        Signal::Batch {
                            repeated: doom_tripped,
                        },
                    )
                    .await?;
                if !matches!(review, Review::Continue) {
                    self.skip_tools(
                        session,
                        turn,
                        &step_tools,
                        "TOOL_BATCH_SKIPPED",
                        generation_digest,
                    )
                    .await?;
                    match review {
                        Review::Correct(advice)
                            if !cancel.is_some_and(LoopCancellation::is_cancelled) =>
                        {
                            let text = format!(
                                "[Runtime supervisor advice, no new permissions] Replan within the original task. {advice}"
                            );
                            session.append(
                                SessionEventPayload::UserMessage {
                                    message_id: format!("supervisor-{turn}-{step}"),
                                    content: vec![ContentBlock::Text { text }],
                                    source: MessageSource::Injected {
                                        producer: "runtime-supervisor".into(),
                                    },
                                },
                                self.now_ms(),
                                Some(SurfaceOp::Append),
                                vec![],
                                generation_digest,
                                false,
                            )?;
                        }
                        Review::Stop(reason) => blocked = Some(reason),
                        _ => blocked = Some(TurnEndReason::Aborted),
                    }
                } else {
                    self.hooks.on_session_progress(session, turn, step).await?;

                    let (aborted_mid_tools, outcome) = self
                        .dispatch_batch(
                            session,
                            recovery::ToolBatch {
                                turn,
                                step,
                                calls: &model_out.tool_calls,
                                step_tools: &step_tools,
                                cancel,
                                parallel_cap,
                                generation_digest,
                                replay: &replay,
                            },
                        )
                        .await?;
                    blocked = outcome;

                    if aborted_mid_tools {
                        self.skip_tools(
                            session,
                            turn,
                            &step_tools,
                            "TOOL_CANCELLED",
                            generation_digest,
                        )
                        .await?;
                        self.hooks.on_after_tool_batch(session, turn, step).await?;
                        session.append(
                            SessionEventPayload::StepEnd { turn, step },
                            self.now_ms(),
                            None,
                            vec![],
                            generation_digest,
                            false,
                        )?;
                        self.hooks.on_session_progress(session, turn, step).await?;
                        return self.finish_turn(
                            session,
                            turn,
                            step,
                            TurnEndReason::Aborted,
                            final_text,
                            generation_digest,
                        );
                    }
                }
                self.hooks.on_after_tool_batch(session, turn, step).await?;
            }

            session.append(
                SessionEventPayload::StepEnd { turn, step },
                self.now_ms(),
                None,
                vec![],
                generation_digest,
                false,
            )?;

            self.hooks.on_session_progress(session, turn, step).await?;

            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                return self.finish_turn(
                    session,
                    turn,
                    step,
                    TurnEndReason::Aborted,
                    final_text,
                    generation_digest,
                );
            }

            if let Some(reason) = blocked {
                return self.finish_turn(
                    session,
                    turn,
                    step,
                    reason,
                    final_text,
                    generation_digest,
                );
            }

            tracker.record_round();
            if let Some(usage) = &model_out.usage {
                tracker.add_tokens(usage.prompt_tokens.saturating_add(usage.completion_tokens));
            }
            for _ in 0..model_out.tool_calls.len() {
                tracker.record_tool_call();
            }
            tracker.observe_wall_elapsed_ms(self.now_ms().saturating_sub(turn_started_ms));

            if model_out.tool_calls.is_empty() {
                if model_out.stop_reason == Some(StopReason::Refusal) {
                    return self.finish_turn(
                        session,
                        turn,
                        step,
                        TurnEndReason::Refusal,
                        final_text,
                        generation_digest,
                    );
                }
                let mut wants_continuation = !fold_session_inbox(session)?.next_step.is_empty();
                if !wants_continuation {
                    if let Some(cont) = self.hooks.on_turn_stopping(session, turn).await? {
                        let msg_id = format!("hook-cont-{turn}-{step}");
                        let source = MessageSource::Injected {
                            producer: "loop_hook".into(),
                        };
                        enqueue_session_input(
                            session,
                            InboxTarget::NextStep,
                            QueuedInput {
                                message_id: msg_id,
                                content: vec![ContentBlock::Text { text: cont }],
                                source,
                            },
                            self.now_ms(),
                        )?;
                        wants_continuation = true;
                    }
                }
                if !wants_continuation {
                    return self.finish_turn(
                        session,
                        turn,
                        step,
                        TurnEndReason::Completed,
                        final_text,
                        generation_digest,
                    );
                }
            }

            if step >= self.max_steps_per_turn || tracker.over_budget() {
                // A supervisor can explain a ceiling, never extend a hard grant.
                let reason = match self
                    .review_progress(session, &options, step, Signal::Budget)
                    .await?
                {
                    Review::Stop(reason) => reason,
                    _ => TurnEndReason::MaxSteps,
                };
                return self.finish_turn(
                    session,
                    turn,
                    step,
                    reason,
                    final_text,
                    generation_digest,
                );
            }

            step += 1;
        }
    }

    fn close_open_step_and_turn(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
        reason: TurnEndReason,
        final_text: Option<String>,
        generation_digest: &str,
    ) {
        let _ = session.append(
            SessionEventPayload::StepEnd { turn, step },
            self.now_ms(),
            None,
            vec![],
            generation_digest,
            false,
        );
        let _ = self.finish_turn(session, turn, step, reason, final_text, generation_digest);
    }

    fn finish_turn(
        &self,
        session: &mut SessionLog,
        turn: u32,
        steps_executed: u32,
        reason: TurnEndReason,
        final_text: Option<String>,
        generation_digest: &str,
    ) -> CoreResult<LoopTurnResult> {
        session.append(
            SessionEventPayload::TurnEnd { turn, reason },
            self.now_ms(),
            None,
            vec![],
            generation_digest,
            false,
        )?;
        Ok(LoopTurnResult {
            turn,
            steps_executed,
            reason,
            final_text,
        })
    }
}
