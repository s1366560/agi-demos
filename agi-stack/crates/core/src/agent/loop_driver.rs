//! Minimal <400-line event-sourced AgentLoopDriver (ADR-0013, ADR-0016).
//!
//! Enforces the canonical turn/step lifecycle without embedding domain-specific
//! business rules: external policies hook into `LoopHookPort`.

use async_trait::async_trait;

use crate::agent::doom_loop::{
    CostBudget, CostTracker, DoomLoopDetector, NextAction, SupervisorPort, TriggerReason,
};
use crate::agent::projections::{claim_session_step_batch, enqueue_session_input};
use crate::agent::session::{
    ContentBlock, EpochHeader, HeaderReason, InboxTarget, SessionEventPayload, SessionLog,
    SurfaceOp, ToolCallSpec, TurnEndReason,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::tool_pipeline::{
    partition_tool_batch, ToolExecutionMode, ToolExecutionPipeline, ToolStep,
};
use crate::ports::{Clock, CoreResult, ToolHost};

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelStepOutput {
    pub content: Vec<ContentBlock>,
    pub tool_calls: Vec<ToolCallSpec>,
}

#[async_trait]
pub trait SurfaceModelPort: Send + Sync {
    async fn generate_step(
        &self,
        header: &EpochHeader,
        messages: &[crate::agent::session::DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput>;
}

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
    pub async fn run_turn(
        &self,
        session: &mut SessionLog,
        turn: u32,
        header: &EpochHeader,
        tool_step: &ToolStep,
        budget: CostBudget,
    ) -> CoreResult<LoopTurnResult> {
        let now = self.clock.now_ms().max(0) as u64;
        session.append(
            SessionEventPayload::TurnStart { turn },
            now,
            None,
            vec![],
            "",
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
                now,
                None,
                vec![],
                "",
                false,
            )?;
        }

        let mut step = 1u32;
        let mut tracker = CostTracker::new(budget);
        let mut detector = DoomLoopDetector::new(8, 3);
        let mut final_text: Option<String> = None;

        loop {
            let is_turn_start = step == 1;
            let batch = claim_session_step_batch(session, is_turn_start, now)?;
            if is_turn_start && batch.is_empty() {
                return self.finish_turn(session, turn, 0, TurnEndReason::Completed, None, now);
            }
            if self.hooks.on_pre_step(session, turn, step).await == PreStepAdmission::Reject {
                return self.finish_turn(
                    session,
                    turn,
                    step - 1,
                    TurnEndReason::Aborted,
                    final_text,
                    now,
                );
            }

            session.append(
                SessionEventPayload::StepStart { turn, step },
                now,
                None,
                vec![],
                "",
                false,
            )?;

            for msg in batch {
                session.append(
                    SessionEventPayload::UserMessage {
                        message_id: msg.message_id,
                        content: msg.content,
                        source: msg.source,
                    },
                    now,
                    Some(SurfaceOp::Append),
                    vec![],
                    "",
                    false,
                )?;
            }

            let derived = session.derive_messages();
            let model_out = self.model.generate_step(header, &derived).await?;

            session.append(
                SessionEventPayload::AssistantMessage {
                    turn,
                    step,
                    content: model_out.content.clone(),
                    tool_calls: model_out.tool_calls.clone(),
                    stream: vec![],
                    usage: None,
                    interrupted: false,
                },
                now,
                Some(SurfaceOp::Append),
                vec![],
                "",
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
                        now,
                        None,
                        vec![],
                        "",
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
                            return self.finish_turn(
                                session,
                                turn,
                                step,
                                TurnEndReason::Aborted,
                                final_text,
                                now,
                            );
                        }
                    }
                }

                for (mode, group) in partition_tool_batch(&model_out.tool_calls, tool_step) {
                    if mode == ToolExecutionMode::Parallel {
                        let futs = group.iter().map(|call| {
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
                                now,
                                Some(SurfaceOp::Append),
                                vec![],
                                "",
                                false,
                            )?;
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
                                now,
                                Some(SurfaceOp::Append),
                                vec![],
                                "",
                                false,
                            )?;
                        }
                    }
                }
            }

            session.append(
                SessionEventPayload::StepEnd { turn, step },
                now,
                None,
                vec![],
                "",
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
                    return self.finish_turn(session, turn, step, reason, final_text, now);
                }
            }

            if model_out.tool_calls.is_empty() {
                if let Some(cont) = self.hooks.on_turn_stopping(session, turn).await? {
                    let msg_id = format!("hook-cont-{turn}-{step}");
                    let source = crate::agent::session::MessageSource::Injected {
                        producer: "loop_hook".into(),
                    };
                    enqueue_session_input(
                        session,
                        InboxTarget::NextStep,
                        crate::agent::session::QueuedInput {
                            message_id: msg_id,
                            content: vec![ContentBlock::Text { text: cont }],
                            source,
                        },
                        now,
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
                    now,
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
        now: u64,
    ) -> CoreResult<LoopTurnResult> {
        session.append(
            SessionEventPayload::TurnEnd { turn, reason },
            now,
            None,
            vec![],
            "",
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
