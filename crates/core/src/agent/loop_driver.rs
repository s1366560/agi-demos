//! Event-sourced AgentLoopDriver (ADR-0013, ADR-0016).
//!
//! Enforces the canonical turn/step lifecycle with per-step `ToolStep` freezing,
//! mutable `on_pre_step` admission, `RequestContext` recording, mid-stream
//! `AssistantMessage { interrupted: true }` persistence, and rolling parallel
//! tool execution via `buffer_unordered`.

mod cancel;
mod helpers;
mod types;

pub use cancel::{CancelRegistration, LoopCancellation};
pub use helpers::{drain_agent_inbox_to_session, recover_orphaned_tool_calls};
pub use types::{
    LoopHookPort, LoopTurnResult, ModelStepOutput, ModelStepRequest, NoopLoopHook,
    PreStepAdmission, ResolvedModelRoute, StaticToolStepProvider, StepErrorRecovery,
    SurfaceModelPort, ToolStepProvider, TurnRunOptions,
};

use futures::stream::{self, StreamExt};

use crate::agent::doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, NextAction, SupervisorPort, TriggerReason,
};
use crate::agent::projections::{
    claim_session_step_batch, enqueue_session_input, fold_session_inbox, AssistantStreamFrame,
};
use crate::agent::session::{
    CacheControlHint, CompactStreamFrame, ContentBlock, EpochHeader, InboxTarget, MessageSource,
    QueuedInput, SessionEventPayload, SessionLog, StopReason, SurfaceOp, TurnEndReason,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{
    partition_tool_batch, ToolCallContext, ToolExecutionMode, ToolExecutionPipeline,
    ToolPipelineOutcome, ToolStep,
};
use crate::ports::{Clock, CoreResult, ToolHost};

use helpers::{
    build_supervisor_transcript, canonical_call_fingerprint, maybe_emit_request_context,
    maybe_emit_request_header, reconstruct_partial_content,
};

pub const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 8;
const MAX_STEP_ERROR_RETRIES: u32 = 2;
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
        let turn = options.turn;
        let cancel = options.cancel;
        let parallel_cap = options.max_parallel_tool_calls.max(1);
        let generation_digest = options.generation_digest;

        // Repair any orphaned tool calls left over from an interrupted prior run.
        recover_orphaned_tool_calls(
            session,
            turn,
            0,
            "previous tool call was interrupted before completion",
            self.now_ms(),
            generation_digest,
        )?;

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
        let mut tracker = CostTracker::new(options.budget);
        let mut detector = DoomLoopDetector::new(8, 3);
        let mut final_text: Option<String> = None;

        loop {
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

            let step_tools = options
                .tool_step_provider
                .resolve_tool_step(session, turn, step)
                .await?;
            let mut step_header = options.header.clone();
            step_header.tool_names = step_tools.tool_names();
            let declared_tools = step_tools.definitions();

            let is_turn_start = step == 1;
            let batch = claim_session_step_batch(session, is_turn_start, self.now_ms())?;
            if is_turn_start && batch.is_empty() {
                return self.finish_turn(
                    session,
                    turn,
                    0,
                    TurnEndReason::Completed,
                    None,
                    generation_digest,
                );
            }

            let (effective_batch, hook_starts_series) = match self
                .hooks
                .on_pre_step(session, turn, step, &batch, &step_tools)
                .await?
            {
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
            self.hooks.on_session_progress(session, turn, step).await?;

            let mut attempt_retries = 0u32;
            let model_out = loop {
                if attempt_retries > 0
                    && session.surface().replace_generation() > last_header_replace_gen
                {
                    maybe_emit_request_header(
                        session,
                        &step_header,
                        true,
                        &mut last_header_replace_gen,
                        self.now_ms(),
                        generation_digest,
                    )?;
                }
                self.hooks
                    .on_stream_frame(&AssistantStreamFrame::Start { turn, step });
                let derived = session.derive_messages();
                let req = ModelStepRequest {
                    header: &step_header,
                    messages: &derived,
                    tools: &declared_tools,
                    cache_hints: vec![
                        CacheControlHint::SystemPrefix,
                        CacheControlHint::ToolDefinitions,
                        CacheControlHint::LastUserTurn,
                    ],
                    turn,
                    step,
                };
                let captured_stream = std::sync::Mutex::new(Vec::<CompactStreamFrame>::new());
                let on_frame = |delta: CompactStreamFrame| {
                    if let Ok(mut guard) = captured_stream.lock() {
                        guard.push(delta.clone());
                    }
                    self.hooks
                        .on_stream_frame(&AssistantStreamFrame::Chunk { turn, step, delta });
                };
                match self.model.stream_step(&req, &on_frame, cancel).await {
                    Ok(out) => {
                        self.hooks.on_stream_frame(&AssistantStreamFrame::End {
                            turn,
                            step,
                            interrupted: false,
                        });
                        break out;
                    }
                    Err(err) => {
                        self.hooks.on_stream_frame(&AssistantStreamFrame::End {
                            turn,
                            step,
                            interrupted: true,
                        });
                        let partial_stream = captured_stream.into_inner().unwrap_or_default();
                        session.append(
                            SessionEventPayload::AssistantAttempt {
                                turn,
                                step,
                                stream: partial_stream.clone(),
                                usage: None,
                            },
                            self.now_ms(),
                            None,
                            vec![],
                            generation_digest,
                            false,
                        )?;
                        let is_aborted = cancel.is_some_and(LoopCancellation::is_cancelled)
                            || err.is_cancelled();
                        if is_aborted {
                            let partial_content = reconstruct_partial_content(&partial_stream);
                            if !partial_content.is_empty() {
                                for block in &partial_content {
                                    if let ContentBlock::Text { text } = block {
                                        if !text.is_empty() {
                                            final_text = Some(text.clone());
                                        }
                                    }
                                }
                                session.append(
                                    SessionEventPayload::AssistantMessage {
                                        turn,
                                        step,
                                        content: partial_content,
                                        tool_calls: Vec::new(),
                                        stream: partial_stream,
                                        usage: None,
                                        interrupted: true,
                                    },
                                    self.now_ms(),
                                    Some(SurfaceOp::Append),
                                    vec![],
                                    generation_digest,
                                    false,
                                )?;
                            }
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

                        let recovery = if attempt_retries < MAX_STEP_ERROR_RETRIES {
                            match self.hooks.on_request_error(session, turn, step, &err).await {
                                Ok(rec) => rec,
                                Err(hook_err) => {
                                    let reason = if cancel
                                        .is_some_and(LoopCancellation::is_cancelled)
                                        || hook_err.is_cancelled()
                                    {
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
                                    return Err(hook_err);
                                }
                            }
                        } else {
                            StepErrorRecovery::Fail
                        };
                        if recovery == StepErrorRecovery::Retry {
                            attempt_retries += 1;
                            continue;
                        }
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

            let mut awaiting_human = false;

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
                if doom_tripped {
                    if let Some(sup) = self.supervisor {
                        let transcript =
                            build_supervisor_transcript(session, SUPERVISOR_TRANSCRIPT_WINDOW);
                        let verdict = sup
                            .review(TriggerReason::DoomLoop, step as u64, &transcript)
                            .await?;
                        if verdict.next != NextAction::Continue {
                            recover_orphaned_tool_calls(
                                session,
                                turn,
                                step,
                                &format!("supervisor halted doom loop: {}", verdict.rationale),
                                self.now_ms(),
                                generation_digest,
                            )?;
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
                    }
                }

                self.hooks.on_session_progress(session, turn, step).await?;

                let sid = session.id().to_string();
                let mut aborted_mid_tools = false;
                for (mode, group) in partition_tool_batch(&model_out.tool_calls, &step_tools) {
                    if cancel.is_some_and(LoopCancellation::is_cancelled) {
                        aborted_mid_tools = true;
                        break;
                    }
                    if mode == ToolExecutionMode::Parallel {
                        let futs: Vec<_> = group
                            .into_iter()
                            .enumerate()
                            .map(|(idx, call)| {
                                let ctx = ToolCallContext {
                                    session_id: sid.as_str(),
                                    step: &step_tools,
                                    host: self.tools,
                                    spill: self.spill,
                                    parent_token: None,
                                    cancel,
                                };
                                async move {
                                    (
                                        idx,
                                        self.pipeline.execute_call_with_context(ctx, call).await,
                                    )
                                }
                            })
                            .collect();
                        let mut indexed_outcomes: Vec<(usize, ToolPipelineOutcome)> =
                            stream::iter(futs)
                                .buffer_unordered(parallel_cap)
                                .collect()
                                .await;
                        indexed_outcomes.sort_by_key(|(idx, _)| *idx);
                        for (_, outcome) in indexed_outcomes {
                            self.append_tool_outcome(
                                session,
                                turn,
                                step,
                                outcome,
                                &mut awaiting_human,
                                generation_digest,
                            )?;
                        }
                    } else {
                        for call in group {
                            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                                aborted_mid_tools = true;
                                break;
                            }
                            let outcome = self
                                .pipeline
                                .execute_call_with_context(
                                    ToolCallContext {
                                        session_id: sid.as_str(),
                                        step: &step_tools,
                                        host: self.tools,
                                        spill: self.spill,
                                        parent_token: None,
                                        cancel,
                                    },
                                    call,
                                )
                                .await;
                            self.append_tool_outcome(
                                session,
                                turn,
                                step,
                                outcome,
                                &mut awaiting_human,
                                generation_digest,
                            )?;
                        }
                    }
                    if aborted_mid_tools || cancel.is_some_and(LoopCancellation::is_cancelled) {
                        aborted_mid_tools = true;
                        break;
                    }
                }

                if aborted_mid_tools {
                    recover_orphaned_tool_calls(
                        session,
                        turn,
                        step,
                        "tool execution cancelled by user",
                        self.now_ms(),
                        generation_digest,
                    )?;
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

            if awaiting_human {
                return self.finish_turn(
                    session,
                    turn,
                    step,
                    TurnEndReason::AwaitingHuman,
                    final_text,
                    generation_digest,
                );
            }

            tracker.record_round();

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
                let reason = TurnEndReason::MaxSteps;
                let stop = match self.supervisor {
                    Some(sup) => {
                        let transcript =
                            build_supervisor_transcript(session, SUPERVISOR_TRANSCRIPT_WINDOW);
                        sup.review(TriggerReason::CostCeiling, step as u64, &transcript)
                            .await?
                            .next
                            != NextAction::Continue
                    }
                    None => true,
                };
                if stop {
                    return self.finish_turn(
                        session,
                        turn,
                        step,
                        reason,
                        final_text,
                        generation_digest,
                    );
                }
            }

            step += 1;
        }
    }

    fn append_tool_outcome(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
        outcome: ToolPipelineOutcome,
        awaiting_human: &mut bool,
        generation_digest: &str,
    ) -> CoreResult<()> {
        if outcome
            .error
            .as_ref()
            .is_some_and(|e| e.code == "APPROVAL_REQUIRED" || e.code == "AWAITING_HUMAN")
        {
            *awaiting_human = true;
        }
        session.append(
            SessionEventPayload::ToolResult {
                turn,
                step,
                call_id: outcome.call_id,
                is_error: outcome.is_error,
                content: outcome.content,
                error: outcome.error,
                meta: outcome.meta,
            },
            self.now_ms(),
            Some(SurfaceOp::Append),
            vec![],
            generation_digest,
            false,
        )?;
        Ok(())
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
