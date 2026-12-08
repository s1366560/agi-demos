//! Minimal <400-line event-sourced AgentLoopDriver (ADR-0013, ADR-0016).
//!
//! Enforces the canonical turn/step lifecycle without embedding domain-specific
//! business rules: external policies hook into `LoopHookPort`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;

use crate::agent::doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, NextAction, SupervisorPort, TriggerReason,
};
use crate::agent::inbox::{AgentInbox, InboxDisposition, InboxLane};
use crate::agent::projections::{
    claim_session_step_batch, enqueue_session_input, AssistantStreamFrame,
};
use crate::agent::session::{
    CompactStreamFrame, ContentBlock, EpochHeader, HeaderReason, InboxTarget, MessageSource,
    QueuedInput, SessionEventPayload, SessionLog, SurfaceOp, TokenUsage, ToolCallSpec,
    TurnEndReason,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{
    partition_tool_batch, ToolExecutionMode, ToolExecutionPipeline, ToolStep,
};
use crate::ports::{Clock, CoreError, CoreResult, ToolHost};

/// Runtime-agnostic cooperative cancellation flag (zero tokio / wasm32-clean).
#[derive(Debug, Clone, Default)]
pub struct LoopCancellation(Arc<AtomicBool>);

impl LoopCancellation {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepErrorRecovery {
    Retry,
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreStepAdmission {
    Enter,
    Reject,
}

#[async_trait]
pub trait LoopHookPort: Send + Sync {
    async fn on_pre_step(&self, _session: &SessionLog, _turn: u32, _step: u32) -> PreStepAdmission {
        PreStepAdmission::Enter
    }

    /// Mutable pre-model hook invoked right before `derive_messages()` (e.g.
    /// two-stage token-pressure compaction via `CompactionSeam`).
    async fn on_before_model(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
    ) -> CoreResult<()> {
        Ok(())
    }

    /// Transient model stream frame observer (`start | chunk | end`).
    fn on_stream_frame(&self, _frame: &AssistantStreamFrame) {}

    /// Recovery waterfall invoked after a failed model step logs `AssistantAttempt`.
    /// Returning `Retry` (e.g. after overflow compaction advances surface) retries
    /// within the open step without re-claiming user input.
    async fn on_request_error(
        &self,
        _session: &mut SessionLog,
        _turn: u32,
        _step: u32,
        _error: &CoreError,
    ) -> CoreResult<StepErrorRecovery> {
        Ok(StepErrorRecovery::Fail)
    }

    /// Return `Some(injected_prompt)` to prevent turn completion and request another step.
    async fn on_turn_stopping(
        &self,
        _session: &SessionLog,
        _turn: u32,
    ) -> CoreResult<Option<String>> {
        Ok(None)
    }
}

pub struct NoopLoopHook;
#[async_trait]
impl LoopHookPort for NoopLoopHook {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopTurnResult {
    pub turn: u32,
    pub steps_executed: u32,
    pub reason: TurnEndReason,
    pub final_text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelStepOutput {
    pub content: Vec<ContentBlock>,
    pub tool_calls: Vec<ToolCallSpec>,
    pub stream: Vec<CompactStreamFrame>,
    pub usage: Option<TokenUsage>,
}

/// Drain epoch-fenced inputs from `AgentInbox` into durable `SessionLog` inbox
/// events so `AgentLoopDriver` and `PgAgentInbox` share one unified authority.
pub fn drain_agent_inbox_to_session(
    inbox: &mut AgentInbox,
    epoch: std::num::NonZeroU64,
    session: &mut SessionLog,
    is_turn_start: bool,
    timestamp_ms: u64,
) -> CoreResult<usize> {
    let mut drained = 0usize;
    let lanes: &[InboxLane] = if is_turn_start {
        &[InboxLane::FollowUp, InboxLane::Steer, InboxLane::Inject]
    } else {
        &[InboxLane::Steer, InboxLane::Inject]
    };
    for &lane in lanes {
        while let Some(claim) = inbox.claim_next(lane, epoch)? {
            let target = match lane {
                InboxLane::FollowUp => InboxTarget::NextTurn,
                InboxLane::Steer | InboxLane::Inject => InboxTarget::NextStep,
            };
            let source = match lane {
                InboxLane::FollowUp | InboxLane::Steer => MessageSource::User,
                InboxLane::Inject => MessageSource::Injected {
                    producer: "agent_inbox".into(),
                },
            };
            enqueue_session_input(
                session,
                target,
                QueuedInput {
                    message_id: claim.input().request_id().to_string(),
                    content: vec![ContentBlock::Text {
                        text: claim.input().body().to_string(),
                    }],
                    source,
                },
                timestamp_ms,
            )?;
            inbox.settle(&claim, InboxDisposition::Applied)?;
            drained += 1;
        }
    }
    Ok(drained)
}

#[async_trait]
pub trait SurfaceModelPort: Send + Sync {
    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[crate::agent::session::DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput>;
}

const DEFAULT_MAX_PARALLEL_TOOL_CALLS: usize = 8;
const MAX_STEP_ERROR_RETRIES: u32 = 2;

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
        self.run_turn_controlled(
            session,
            turn,
            header,
            tool_step,
            budget,
            None,
            DEFAULT_MAX_PARALLEL_TOOL_CALLS,
            "",
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn run_turn_controlled(
        &self,
        session: &mut SessionLog,
        turn: u32,
        header: &EpochHeader,
        tool_step: &ToolStep,
        budget: CostBudget,
        cancel: Option<&LoopCancellation>,
        max_parallel_tool_calls: usize,
        generation_digest: &str,
    ) -> CoreResult<LoopTurnResult> {
        let parallel_cap = max_parallel_tool_calls.max(1);
        session.append(
            SessionEventPayload::TurnStart { turn },
            self.now_ms(),
            None,
            vec![],
            generation_digest,
            false,
        )?;

        if session.fold_request_header() != Some(header) {
            let reason = if session.fold_request_header().is_none() {
                HeaderReason::Initial
            } else {
                HeaderReason::Change
            };
            session.append(
                SessionEventPayload::RequestHeader {
                    header: header.clone(),
                    reason,
                    starts_series: false,
                },
                self.now_ms(),
                None,
                vec![],
                generation_digest,
                false,
            )?;
        }

        let mut step = 1u32;
        let mut tracker = CostTracker::new(budget);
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
            if self.hooks.on_pre_step(session, turn, step).await == PreStepAdmission::Reject {
                return self.finish_turn(
                    session,
                    turn,
                    step - 1,
                    TurnEndReason::Aborted,
                    final_text,
                    generation_digest,
                );
            }

            session.append(
                SessionEventPayload::StepStart { turn, step },
                self.now_ms(),
                None,
                vec![],
                generation_digest,
                false,
            )?;

            for msg in batch {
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

            self.hooks.on_before_model(session, turn, step).await?;
            let mut attempt_retries = 0u32;
            let model_out = loop {
                self.hooks
                    .on_stream_frame(&AssistantStreamFrame::Start { turn, step });
                let derived = session.derive_messages();
                match self.model.generate_step(header, &derived).await {
                    Ok(out) => {
                        for delta in &out.stream {
                            self.hooks.on_stream_frame(&AssistantStreamFrame::Chunk {
                                turn,
                                step,
                                delta: delta.clone(),
                            });
                        }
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
                        session.append(
                            SessionEventPayload::AssistantAttempt {
                                turn,
                                step,
                                stream: vec![],
                                usage: None,
                            },
                            self.now_ms(),
                            None,
                            vec![],
                            generation_digest,
                            false,
                        )?;
                        let recovery = if attempt_retries < MAX_STEP_ERROR_RETRIES {
                            self.hooks
                                .on_request_error(session, turn, step, &err)
                                .await?
                        } else {
                            StepErrorRecovery::Fail
                        };
                        if recovery == StepErrorRecovery::Retry {
                            attempt_retries += 1;
                            continue;
                        }
                        session.append(
                            SessionEventPayload::StepEnd { turn, step },
                            self.now_ms(),
                            None,
                            vec![],
                            generation_digest,
                            false,
                        )?;
                        let _ = self.finish_turn(
                            session,
                            turn,
                            step,
                            TurnEndReason::Error,
                            final_text,
                            generation_digest,
                        )?;
                        return Err(err);
                    }
                }
            };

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

            for block in &model_out.content {
                if let ContentBlock::Text { text } = block {
                    if !text.is_empty() {
                        final_text = Some(text.clone());
                    }
                }
            }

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
                    if detector.observe(&format!("{} {}", call.name, call.raw_arguments)) {
                        doom_tripped = true;
                    }
                }
                if doom_tripped {
                    if let Some(sup) = self.supervisor {
                        let verdict = sup
                            .review(TriggerReason::DoomLoop, step as u64, &[])
                            .await?;
                        if verdict.next != NextAction::Continue {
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

                for (mode, group) in partition_tool_batch(&model_out.tool_calls, tool_step) {
                    if mode == ToolExecutionMode::Parallel {
                        for chunk in group.chunks(parallel_cap) {
                            let futs = chunk.iter().map(|call| {
                                self.pipeline.execute_call(
                                    session.id(),
                                    call,
                                    tool_step,
                                    self.tools,
                                    self.spill,
                                    None,
                                )
                            });
                            for outcome in futures::future::join_all(futs).await {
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
                            }
                        }
                    } else {
                        for call in group {
                            let outcome = self
                                .pipeline
                                .execute_call(
                                    session.id(),
                                    call,
                                    tool_step,
                                    self.tools,
                                    self.spill,
                                    None,
                                )
                                .await;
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
                        }
                    }
                }
            }

            session.append(
                SessionEventPayload::StepEnd { turn, step },
                self.now_ms(),
                None,
                vec![],
                generation_digest,
                false,
            )?;

            tracker.record_round();
            if step >= self.max_steps_per_turn || tracker.over_budget() {
                let reason = TurnEndReason::MaxSteps;
                let stop = match self.supervisor {
                    Some(sup) => {
                        sup.review(TriggerReason::CostCeiling, step as u64, &[])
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

            if model_out.tool_calls.is_empty() {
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
                    step += 1;
                    continue;
                }
                return self.finish_turn(
                    session,
                    turn,
                    step,
                    TurnEndReason::Completed,
                    final_text,
                    generation_digest,
                );
            }

            step += 1;
        }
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
