//! Host-observed effect evidence survives compaction and process restarts.
use super::*;
use crate::agent::session::ToolCallSpec;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

/// Uncertain writes fence every turn. Completed writes fence only resumptions
/// of their own operation, so a new, independently requested task remains valid.
#[derive(Default)]
pub(super) struct ReplayIndex {
    unknown: BTreeSet<String>,
    completed: BTreeMap<String, String>,
}

fn dispatch_key(payload: &serde_json::Value) -> Option<(u64, u64, &str)> {
    Some((
        payload["turn"].as_u64()?,
        payload["step"].as_u64()?,
        payload["call_id"].as_str()?,
    ))
}

impl ReplayIndex {
    pub(super) fn build(session: &SessionLog, turn: u32) -> Self {
        let mut lineage = BTreeSet::new();
        let mut current = u64::from(turn);
        for event in session.iter_events().rev() {
            if let SessionEventPayload::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } = &event.payload
            {
                if plugin_id == "agistack.agent-runtime"
                    && event_type == "operation.bound.v1"
                    && payload["turn"] == current
                {
                    let Some(parent) = payload["parent"]["turn"].as_u64().filter(|n| *n < current)
                    else {
                        break;
                    };
                    lineage.insert(parent);
                    current = parent;
                }
            }
        }
        let mut calls = BTreeMap::new();
        let mut providers = BTreeMap::new();
        let mut verified = BTreeSet::new();
        let mut index = Self::default();
        for event in session.iter_events() {
            match &event.payload {
                SessionEventPayload::AssistantMessage {
                    turn,
                    step,
                    tool_calls,
                    ..
                } => {
                    for call in tool_calls {
                        // Older journals may contain colliding provider IDs.
                        // Results are persisted in model order even for parallel calls.
                        calls
                            .entry((u64::from(*turn), u64::from(*step), call.call_id.as_str()))
                            .or_insert_with(VecDeque::new)
                            .push_back((&call.name, &call.raw_arguments));
                    }
                }
                SessionEventPayload::ToolCall {
                    turn,
                    step,
                    call_id,
                    name,
                    raw_arguments,
                    ..
                } => {
                    // An explicit ToolCall mirrors the assistant's call. Do not
                    // replace the ordered list with its final entry.
                    calls
                        .entry((u64::from(*turn), u64::from(*step), call_id.as_str()))
                        .or_insert_with(|| VecDeque::from([(name, raw_arguments)]));
                }
                SessionEventPayload::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == "agistack.agent-runtime" && event_type == "tool.dispatch.v1" => {
                    if let (Some(id), Some(provider)) =
                        (dispatch_key(payload), payload["provider"].as_str())
                    {
                        providers.insert(id, provider);
                    }
                }
                SessionEventPayload::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } if plugin_id == "agistack.agent-runtime"
                    && event_type == "tool.effect.verified.v1" =>
                {
                    if payload["recovery_turn"]
                        .as_u64()
                        .is_some_and(|t| t == u64::from(turn) || lineage.contains(&t))
                    {
                        if let Some(key) = dispatch_key(payload) {
                            verified.insert(key);
                        }
                    }
                }
                SessionEventPayload::ToolResult {
                    turn,
                    step,
                    call_id,
                    error,
                    is_error,
                    ..
                } => {
                    let key = (u64::from(*turn), u64::from(*step), call_id.as_str());
                    let provider = providers.remove(&key);
                    if let Some((name, arguments)) =
                        calls.get_mut(&key).and_then(VecDeque::pop_front)
                    {
                        if calls[&key].is_empty() {
                            calls.remove(&key);
                        }
                        if error.as_ref().is_some_and(|e| e.outcome_unknown()) {
                            index
                                .unknown
                                .insert(canonical_call_fingerprint(name, arguments));
                        } else if (!is_error && lineage.contains(&u64::from(*turn)))
                            || verified.remove(&key)
                        {
                            index.completed.insert(
                                canonical_call_fingerprint(name, arguments),
                                provider.unwrap_or_default().into(),
                            );
                        }
                    }
                }
                _ => (),
            }
        }
        // A compaction may have removed an interrupted call from the active
        // model surface. Its absence there is not proof of no side effects.
        for (name, arguments) in calls.into_values().flatten() {
            index
                .unknown
                .insert(canonical_call_fingerprint(name, arguments));
        }
        index
    }

    fn barrier(&self, call: &ToolCallSpec, host: &dyn ToolHost) -> Option<&'static str> {
        if self.unknown.is_empty() && self.completed.is_empty() {
            return None;
        }
        let key = canonical_call_fingerprint(&call.name, &call.raw_arguments);
        if self.unknown.contains(&key) {
            return Some("TOOL_OUTCOME_UNKNOWN");
        }
        let owner = self.completed.get(&key)?;
        if owner.is_empty() || *owner != host.dispatch_provider(&call.name) {
            return Some("TOOL_PROVIDER_CHANGED");
        }
        (!host.guarantees_read_only(&call.name)).then_some("TOOL_ALREADY_COMPLETED")
    }
}

impl AgentLoopDriver<'_> {
    pub(super) fn append_tool_outcome(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
        outcome: ToolPipelineOutcome,
        blocked: &mut Option<TurnEndReason>,
        generation_digest: &str,
    ) -> CoreResult<()> {
        if outcome
            .error
            .as_ref()
            .is_some_and(|e| e.outcome_unknown() || e.code == "TOOL_PROVIDER_CHANGED")
        {
            *blocked = Some(TurnEndReason::Error);
        } else if blocked.is_none()
            && outcome
                .error
                .as_ref()
                .is_some_and(|e| e.code == "APPROVAL_REQUIRED" || e.code == "AWAITING_HUMAN")
        {
            *blocked = Some(TurnEndReason::AwaitingHuman);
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
}

impl AgentLoopDriver<'_> {
    /// Journal intent before entering *any* middleware. A crash after this
    /// fence is conservatively treated as a possible effect, even in approval.
    pub(super) async fn persist_dispatch(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
        calls: &[&ToolCallSpec],
        generation_digest: &str,
    ) -> CoreResult<()> {
        for call in calls {
            session.append(
                SessionEventPayload::PluginCustom {
                    plugin_id: "agistack.agent-runtime".into(),
                    event_type: "tool.dispatch.v1".into(),
                    payload: serde_json::json!({
                        "turn":turn, "step":step, "call_id":call.call_id, "tool":call.name,
                        "provider":self.tools.dispatch_provider(&call.name),
                    }),
                },
                self.now_ms(),
                None,
                vec![],
                generation_digest,
                true,
            )?;
        }
        self.hooks.on_session_progress(session, turn, step).await
    }

    /// A known skip has no effect. Crashes must retain their uncertainty.
    /// Both paths settle through the same presenters and policies as live calls.
    pub(super) async fn skip_tools(
        &self,
        session: &mut SessionLog,
        active_turn: u32,
        tools: &ToolStep,
        code: &'static str,
        generation_digest: &str,
    ) -> CoreResult<()> {
        for (turn, step, call) in helpers::pending_calls(session) {
            let code =
                if code == "TOOL_CALL_INTERRUPTED" && supervision::unissued(session, turn, step) {
                    "TOOL_BATCH_SKIPPED"
                } else {
                    code
                };
            let verified = if code == "TOOL_CALL_INTERRUPTED" {
                self.verified_effect(session, turn, step, &call).await
            } else {
                None
            };
            if verified.is_some() {
                session.append(
                    SessionEventPayload::PluginCustom {
                        plugin_id:"agistack.agent-runtime".into(),
                        event_type:"tool.effect.verified.v1".into(),
                        payload:serde_json::json!({"turn":turn,"step":step,"call_id":call.call_id,"recovery_turn":active_turn}),
                    },
                    self.now_ms(),None,vec![],generation_digest,true,
                )?;
            }
            let result = self
                .pipeline
                .execute_or_settle(
                    ToolCallContext {
                        session_id: session.id(),
                        step: tools,
                        host: self.tools,
                        spill: self.spill,
                        parent_token: None,
                        cancel: None,
                    },
                    &call,
                    Some(code),
                    verified,
                    None,
                )
                .await;
            self.append_tool_outcome(session, turn, step, result, &mut None, generation_digest)?;
            self.hooks.on_session_progress(session, turn, step).await?;
        }
        Ok(())
    }
}

pub(super) struct ToolBatch<'a> {
    pub turn: u32,
    pub step: u32,
    pub calls: &'a [ToolCallSpec],
    pub step_tools: &'a ToolStep,
    pub cancel: Option<&'a LoopCancellation>,
    pub parallel_cap: usize,
    pub generation_digest: &'a str,
    pub replay: &'a ReplayIndex,
}

impl AgentLoopDriver<'_> {
    pub(super) async fn dispatch_batch(
        &self,
        session: &mut SessionLog,
        batch: ToolBatch<'_>,
    ) -> CoreResult<(bool, Option<TurnEndReason>)> {
        use futures::stream::{self, StreamExt};
        let ToolBatch {
            turn,
            step,
            calls,
            step_tools,
            cancel,
            parallel_cap,
            generation_digest,
            replay,
        } = batch;
        // A single step must identify each approval and dispatch uniquely.
        // Settle the entire malformed batch through presenters before any effect.
        let mut ids = BTreeSet::new();
        let mut blocked = calls
            .iter()
            .any(|call| !ids.insert(&call.call_id))
            .then_some(TurnEndReason::Error);
        let sid = session.id().to_string();
        let mut aborted_mid_tools = false;
        for (mode, group) in partition_tool_batch(calls, step_tools) {
            if cancel.is_some_and(LoopCancellation::is_cancelled) {
                aborted_mid_tools = true;
                break;
            }
            if mode == ToolExecutionMode::Parallel
                && blocked.is_none()
                && !group.iter().any(|call| {
                    // A concurrency hint alone cannot let an external effect
                    // start before the previous write's result is durable.
                    !self.tools.guarantees_read_only(&call.name)
                        || self.capture(call).is_some()
                        || replay.barrier(call, self.tools).is_some()
                })
            {
                self.persist_dispatch(session, turn, step, &group, generation_digest)
                    .await?;
                let futs: Vec<_> = group
                    .into_iter()
                    .enumerate()
                    .map(|(idx, call)| {
                        let ctx = ToolCallContext {
                            session_id: sid.as_str(),
                            step: step_tools,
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
                let mut indexed_outcomes: Vec<(usize, ToolPipelineOutcome)> = stream::iter(futs)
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
                        &mut blocked,
                        generation_digest,
                    )?;
                    self.hooks.on_session_progress(session, turn, step).await?;
                }
            } else {
                for call in group {
                    if cancel.is_some_and(LoopCancellation::is_cancelled) {
                        aborted_mid_tools = true;
                        break;
                    }
                    let barrier = if blocked.is_some() {
                        Some("TOOL_BATCH_SKIPPED")
                    } else {
                        replay.barrier(call, self.tools)
                    };
                    if barrier.is_none() {
                        self.persist_dispatch(session, turn, step, &[call], generation_digest)
                            .await?;
                    }
                    let outcome = self
                        .execute_observed(
                            session,
                            ToolCallContext {
                                session_id: sid.as_str(),
                                step: step_tools,
                                host: self.tools,
                                spill: self.spill,
                                parent_token: None,
                                cancel,
                            },
                            call,
                            barrier,
                            generation_digest,
                        )
                        .await?;
                    self.append_tool_outcome(
                        session,
                        turn,
                        step,
                        outcome,
                        &mut blocked,
                        generation_digest,
                    )?;
                    self.hooks.on_session_progress(session, turn, step).await?;
                }
            }
            if aborted_mid_tools || cancel.is_some_and(LoopCancellation::is_cancelled) {
                aborted_mid_tools = true;
                break;
            }
        }

        Ok((aborted_mid_tools, blocked))
    }
}
