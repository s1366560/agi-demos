//! Two-stage CompactionSeam orchestrating deterministic Stage-1 pruning
//! (`spill_tool_result_blocks` + `ImageOffload`) and Stage-2 balanced region summary
//! (`compact_balanced_region`) inside `AgentLoopDriver` (ADR-0015).

mod meter;
mod summarizers;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_recovery;

pub use meter::{
    AnchoredTokenMeter, CharEstimateTokenMeter, TokenMeterPort, ESTIMATED_IMAGE_TOKENS,
    ESTIMATED_OFFLOADED_IMAGE_TOKENS,
};
pub(crate) use summarizers::can_replan_before_generation;
pub use summarizers::{
    is_context_overflow_error, select_balanced_compaction_span, ExtractiveCompactionSummarizer,
    PrefixReusingLlmSummarizer,
};

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;

use crate::agent::compaction::{
    compact_balanced_region, open_compaction, CompactionOutcome, CompactionRequest,
    CompactionSummarizerPort,
};
use crate::agent::image_offload::{
    offload_session_images, ImageOffloadAuthority, ImageOffloadRequest,
};
use crate::agent::loop_driver::{LoopHookPort, PreStepAdmission, StepErrorRecovery};
use crate::agent::projections::AssistantStreamFrame;
use crate::agent::session::{
    ContentBlock, DerivedModelMessage, QueuedInput, SessionEventPayload, SessionLog,
    SessionPersistencePort, SessionSeq,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::spill_projection::{spill_tool_result_blocks, ToolResultBlocksSpillRequest};
use crate::agent::tool_pipeline::ToolStep;
use crate::ports::{Clock, CoreError, CoreResult};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPolicy {
    pub max_context_tokens: u64,
    pub pressure_threshold_tokens: u64,
    pub target_tokens: u64,
    pub protect_recent_nodes: usize,
    pub stage1_inline_bytes: usize,
    pub tool_inline_byte_overrides: BTreeMap<String, usize>,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_context_tokens: 128_000,
            pressure_threshold_tokens: 96_000,
            target_tokens: 64_000,
            protect_recent_nodes: 4,
            stage1_inline_bytes: 1024,
            tool_inline_byte_overrides: BTreeMap::new(),
        }
    }
}

impl CompactionPolicy {
    /// Derive a dynamic policy scaled to `context_limit` (~75% pressure, ~50% target),
    /// preserving `protect_recent_nodes`, `stage1_inline_bytes`, and `tool_inline_byte_overrides`.
    /// A `0` limit preserves `self` unchanged so unknown models retain their configured fallback.
    pub fn with_context_limit(&self, context_limit: u64) -> Self {
        if context_limit == 0 {
            return self.clone();
        }
        let max_context_tokens = context_limit.max(1);
        let target = (max_context_tokens / 2).max(1);
        let pressure = ((((max_context_tokens as u128) * 3) / 4) as u64)
            .max(target)
            .min(max_context_tokens);
        let target_tokens = target.min(pressure);
        Self {
            max_context_tokens,
            pressure_threshold_tokens: pressure,
            target_tokens,
            protect_recent_nodes: self.protect_recent_nodes,
            stage1_inline_bytes: self.stage1_inline_bytes,
            tool_inline_byte_overrides: self.tool_inline_byte_overrides.clone(),
        }
    }

    pub fn from_context_limit(context_limit: u64) -> Self {
        Self::default().with_context_limit(context_limit)
    }

    pub fn with_tool_inline_limit(mut self, tool_name: impl Into<String>, bytes: usize) -> Self {
        self.tool_inline_byte_overrides
            .insert(tool_name.into(), bytes);
        self
    }

    pub fn inline_bytes_for_tool(&self, tool_name: Option<&str>) -> usize {
        tool_name
            .and_then(|name| self.tool_inline_byte_overrides.get(name))
            .copied()
            .unwrap_or(self.stage1_inline_bytes)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stage1Report {
    pub spilled_tool_results: usize,
    pub offloaded_images: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionSeamReport {
    pub stage1: Stage1Report,
    pub stage2_outcome: Option<CompactionOutcome>,
    pub surface_advanced: bool,
    pub tokens_after: u64,
}

/// Tracks the durable event prefix already committed to `SessionPersistencePort`
/// so mid-turn Stage-1/Stage-2 operations flush pending events before appending
/// their own durable replacement batches without sequence conflicts.
#[derive(Clone)]
pub struct SyncedSessionJournal {
    store: Arc<dyn SessionPersistencePort>,
    persisted_len: Arc<AtomicUsize>,
}

impl SyncedSessionJournal {
    pub fn new(store: Arc<dyn SessionPersistencePort>, initial_persisted_len: usize) -> Self {
        Self {
            store,
            persisted_len: Arc::new(AtomicUsize::new(initial_persisted_len)),
        }
    }

    pub fn persisted_len(&self) -> usize {
        self.persisted_len.load(Ordering::SeqCst)
    }

    pub async fn flush_pending(&self, session: &SessionLog) -> CoreResult<usize> {
        let already = self.persisted_len.load(Ordering::SeqCst);
        let total = session.event_count();
        if already < total {
            let delta: Vec<_> = session.iter_events_from(already).cloned().collect();
            self.store.append_events(session.id(), &delta).await?;
            self.persisted_len.store(total, Ordering::SeqCst);
            Ok(total - already)
        } else {
            Ok(0)
        }
    }

    pub(crate) fn advance_to(&self, len: usize) {
        self.persisted_len.store(len, Ordering::SeqCst);
    }

    pub(crate) fn store(&self) -> &dyn SessionPersistencePort {
        self.store.as_ref()
    }
}

/// Unified two-stage `CompactionSeam` (Stage-1 zero-LLM prune + Stage-2 summary).
pub struct CompactionSeam {
    pub policy: CompactionPolicy,
    pub meter: Arc<dyn TokenMeterPort>,
    pub summarizer: Arc<dyn CompactionSummarizerPort>,
    pub spills: Option<Arc<dyn SpillStorePort>>,
    pub image_authority: Option<Arc<dyn ImageOffloadAuthority>>,
    pub provider: String,
    pub model: String,
    pub generation_digest: String,
}

impl CompactionSeam {
    pub fn measure_active_tokens(&self, session: &mut SessionLog) -> u64 {
        let derived = session.derive_messages();
        self.meter.estimate_messages(&derived)
    }

    pub async fn compact_if_needed(
        &self,
        session: &mut SessionLog,
        journal: &SyncedSessionJournal,
        turn: Option<u32>,
        timestamp_ms: u64,
        force_overflow: bool,
    ) -> CoreResult<CompactionSeamReport> {
        self.compact_if_needed_with_policy(
            &self.policy,
            session,
            journal,
            turn,
            timestamp_ms,
            force_overflow,
        )
        .await
    }

    pub async fn compact_if_needed_with_policy(
        &self,
        policy: &CompactionPolicy,
        session: &mut SessionLog,
        journal: &SyncedSessionJournal,
        turn: Option<u32>,
        timestamp_ms: u64,
        force_overflow: bool,
    ) -> CoreResult<CompactionSeamReport> {
        let tokens_before = self.measure_active_tokens(session);
        if open_compaction(session).is_some()
            || (!force_overflow && tokens_before < policy.pressure_threshold_tokens)
        {
            return Ok(CompactionSeamReport {
                stage1: Stage1Report {
                    spilled_tool_results: 0,
                    offloaded_images: 0,
                    tokens_before,
                    tokens_after: tokens_before,
                },
                stage2_outcome: None,
                surface_advanced: false,
                tokens_after: tokens_before,
            });
        }

        let stage1 = self
            .run_stage1(policy, session, journal, timestamp_ms, force_overflow)
            .await?;
        let stage1_advanced = stage1.spilled_tool_results > 0 || stage1.offloaded_images > 0;

        let need_stage2 =
            stage1.tokens_after > policy.target_tokens || (force_overflow && !stage1_advanced);
        let mut stage2_outcome = None;
        if need_stage2 {
            let span = select_balanced_compaction_span(session, policy.protect_recent_nodes)
                .or_else(|| {
                    force_overflow
                        .then(|| select_balanced_compaction_span(session, 1))
                        .flatten()
                });
            if let Some((start_seq, end_seq)) = span {
                journal.flush_pending(session).await?;
                let compaction_id = format!("cmp-t{}-s{}", turn.unwrap_or(0), session.next_seq());
                let outcome_res = compact_balanced_region(
                    session,
                    journal.store(),
                    self.summarizer.as_ref(),
                    self.meter.as_ref(),
                    CompactionRequest {
                        id: &compaction_id,
                        start_seq,
                        end_seq,
                        turn,
                        timestamp_ms,
                        provider: &self.provider,
                        model: &self.model,
                        generation_digest: &self.generation_digest,
                    },
                )
                .await;
                // ALWAYS advance the journal watermark BEFORE propagating Err:
                // `compact_balanced_region` persists `CompactionStart` (and `CompactionEnd`
                // on summarizer failure) directly to `store` and mutates `session` before
                // returning `Err`. Skipping this advance causes downstream sequence drift.
                journal.advance_to(session.event_count());
                let outcome = outcome_res?;
                stage2_outcome = Some(outcome);
            }
        }

        let tokens_after = self.measure_active_tokens(session);
        Ok(CompactionSeamReport {
            stage1,
            surface_advanced: stage1_advanced || stage2_outcome.is_some(),
            stage2_outcome,
            tokens_after,
        })
    }

    async fn run_stage1(
        &self,
        policy: &CompactionPolicy,
        session: &mut SessionLog,
        journal: &SyncedSessionJournal,
        timestamp_ms: u64,
        force_overflow: bool,
    ) -> CoreResult<Stage1Report> {
        let tokens_before = self.measure_active_tokens(session);
        let nodes = session.surface().nodes().to_vec();
        let prune_limit = nodes.len().saturating_sub(policy.protect_recent_nodes);

        let mut visited: BTreeSet<SessionSeq> = BTreeSet::new();
        let (mut spilled_tool_results, mut offloaded_images) = self
            .prune_stage1_slice(
                policy,
                &nodes[..prune_limit],
                &mut visited,
                session,
                journal,
                timestamp_ms,
            )
            .await?;

        if force_overflow && spilled_tool_results == 0 && offloaded_images == 0 {
            let (tail_spills, tail_images) = self
                .prune_stage1_slice(
                    policy,
                    &nodes[prune_limit..],
                    &mut visited,
                    session,
                    journal,
                    timestamp_ms,
                )
                .await?;
            spilled_tool_results += tail_spills;
            offloaded_images += tail_images;
        }

        let tokens_after = self.measure_active_tokens(session);
        Ok(Stage1Report {
            spilled_tool_results,
            offloaded_images,
            tokens_before,
            tokens_after,
        })
    }

    async fn prune_stage1_slice(
        &self,
        policy: &CompactionPolicy,
        candidates: &[SessionSeq],
        visited: &mut BTreeSet<SessionSeq>,
        session: &mut SessionLog,
        journal: &SyncedSessionJournal,
        timestamp_ms: u64,
    ) -> CoreResult<(usize, usize)> {
        let mut spilled_tool_results = 0usize;
        let mut offloaded_images = 0usize;

        let call_names: BTreeMap<String, String> = session
            .events()
            .iter()
            .filter_map(|ev| match &ev.payload {
                SessionEventPayload::AssistantMessage { tool_calls, .. } => Some(tool_calls),
                _ => None,
            })
            .flat_map(|calls| calls.iter().map(|c| (c.call_id.clone(), c.name.clone())))
            .collect();

        for &seq in candidates {
            if !visited.insert(seq) {
                continue;
            }
            let Some(event) = session.event(seq).cloned() else {
                continue;
            };
            let mut active_seq = seq;

            if let Some(spills) = &self.spills {
                if let SessionEventPayload::ToolResult {
                    call_id, content, ..
                } = &event.payload
                {
                    let inline_limit =
                        policy.inline_bytes_for_tool(call_names.get(call_id).map(String::as_str));
                    let oversized_blocks: Vec<usize> = content
                        .iter()
                        .enumerate()
                        .filter_map(|(idx, block)| match block {
                            ContentBlock::Text { text } if text.len() > inline_limit => Some(idx),
                            _ => None,
                        })
                        .collect();
                    if !oversized_blocks.is_empty() {
                        journal.flush_pending(session).await?;
                        let receipt_res = spill_tool_result_blocks(
                            session,
                            journal.store(),
                            spills.as_ref(),
                            ToolResultBlocksSpillRequest {
                                target_seq: active_seq,
                                text_blocks: &oversized_blocks,
                                inline_bytes: inline_limit,
                                timestamp_ms,
                                generation_digest: &self.generation_digest,
                            },
                        )
                        .await;
                        journal.advance_to(session.event_count());
                        if let Some(receipt) = receipt_res? {
                            active_seq = receipt.replacement_seq;
                            spilled_tool_results += receipt.spilled_blocks.len();
                        }
                    }
                }
            }

            if let Some(authority) = &self.image_authority {
                let active_event = session.event(active_seq).cloned().unwrap_or(event);
                let mut image_indexes = Vec::new();
                let mut img_idx = 0usize;
                for block in active_event.payload.content_blocks() {
                    if let ContentBlock::ImageRef { offloaded, .. } = block {
                        if !*offloaded && !session.image_is_offloaded(active_seq, img_idx) {
                            image_indexes.push(img_idx);
                        }
                        img_idx += 1;
                    }
                }
                if !image_indexes.is_empty() {
                    journal.flush_pending(session).await?;
                    let offload_res = offload_session_images(
                        session,
                        journal.store(),
                        authority.as_ref(),
                        ImageOffloadRequest {
                            target_seq: active_seq,
                            image_indexes: &image_indexes,
                            timestamp_ms,
                            generation_digest: &self.generation_digest,
                        },
                    )
                    .await;
                    journal.advance_to(session.event_count());
                    if offload_res?.is_some() {
                        offloaded_images += image_indexes.len();
                    }
                }
            }
        }

        Ok((spilled_tool_results, offloaded_images))
    }
}

pub type LiveCompactionPolicyFn = Arc<dyn Fn() -> CompactionPolicy + Send + Sync>;

/// Composable `LoopHookPort` adapter attaching `CompactionSeam` to any
/// `AgentLoopDriver` host (`on_before_model` pressure + `on_request_error` overflow).
pub struct CompactionLoopHook<H: LoopHookPort> {
    inner: H,
    seam: Arc<CompactionSeam>,
    journal: SyncedSessionJournal,
    clock: Arc<dyn Clock>,
    live_policy: Option<LiveCompactionPolicyFn>,
}

impl<H: LoopHookPort> CompactionLoopHook<H> {
    pub fn new(
        inner: H,
        seam: Arc<CompactionSeam>,
        journal: SyncedSessionJournal,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner,
            seam,
            journal,
            clock,
            live_policy: None,
        }
    }

    /// Attach a dynamic policy reader (e.g. backed by `Volatile<CompactionPolicy>` in the host)
    /// so runtime model rebinds update compaction thresholds live without mutating `CompactionSeam`.
    pub fn with_live_policy(mut self, reader: LiveCompactionPolicyFn) -> Self {
        self.live_policy = Some(reader);
        self
    }

    fn current_policy(&self) -> CompactionPolicy {
        self.live_policy
            .as_ref()
            .map_or_else(|| self.seam.policy.clone(), |f| f())
    }

    pub fn journal(&self) -> &SyncedSessionJournal {
        &self.journal
    }
}

#[async_trait]
impl<H: LoopHookPort> LoopHookPort for CompactionLoopHook<H> {
    fn effect_authority(&self) -> Option<&dyn crate::agent::loop_driver::EffectAuthority> {
        self.inner.effect_authority()
    }

    fn check_model_attempt(&self) -> CoreResult<()> {
        self.inner.check_model_attempt()
    }

    async fn on_pre_step(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
        batch: &[QueuedInput],
        tool_step: &ToolStep,
    ) -> CoreResult<PreStepAdmission> {
        self.inner
            .on_pre_step(session, turn, step, batch, tool_step)
            .await
    }

    async fn on_before_model(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        let now = self.clock.now_ms().max(0) as u64;
        let policy = self.current_policy();
        match self
            .seam
            .compact_if_needed_with_policy(&policy, session, &self.journal, Some(turn), now, false)
            .await
        {
            Ok(report) => {
                if report.stage2_outcome.is_some() {
                    self.inner
                        .on_compaction_committed(session, turn, step)
                        .await?;
                }
            }
            Err(err) if err.is_cancelled() || matches!(err, CoreError::Storage(_)) => {
                return Err(err);
            }
            Err(_) => {
                // Proactive compaction failed (e.g. transient summarizer error at ~75%
                // pressure). `compact_if_needed_with_policy` already persisted
                // `CompactionStart` + `CompactionEnd { error }` and advanced
                // `self.journal` past them. Continue the step cleanly; if the provider
                // actually overflows, `on_request_error` handles recovery and closes
                // the turn with `StepEnd` + `TurnEnd { Error }`.
            }
        }
        self.inner.on_before_model(session, turn, step).await
    }

    async fn on_compaction_committed(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        self.inner
            .on_compaction_committed(session, turn, step)
            .await
    }

    fn on_stream_frame(&self, frame: &AssistantStreamFrame) {
        self.inner.on_stream_frame(frame);
    }

    async fn on_after_model(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        if let Some((seq, total_tokens)) = session.surface().nodes().iter().rev().find_map(|&seq| {
            let ev = session.event(seq)?;
            if let SessionEventPayload::AssistantMessage { usage: Some(u), .. } = &ev.payload {
                let total = u.prompt_tokens.saturating_add(u.completion_tokens);
                if total > 0 {
                    return Some((seq, total));
                }
            }
            None
        }) {
            let derived = session.derive_messages();
            let surface_prefix: Vec<DerivedModelMessage> =
                derived.into_iter().filter(|m| m.seq <= seq).collect();
            self.seam
                .meter
                .record_surface_usage(seq, total_tokens, &surface_prefix);
        }
        self.inner.on_after_model(session, turn, step).await
    }

    async fn on_after_tool_batch(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        self.inner.on_after_tool_batch(session, turn, step).await
    }

    async fn on_request_error(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
        error: &CoreError,
    ) -> CoreResult<StepErrorRecovery> {
        if summarizers::can_replan_before_generation(error) {
            let now = self.clock.now_ms().max(0) as u64;
            let policy = self.current_policy();
            match self
                .seam
                .compact_if_needed_with_policy(
                    &policy,
                    session,
                    &self.journal,
                    Some(turn),
                    now,
                    true,
                )
                .await
            {
                Ok(report) => {
                    if report.stage2_outcome.is_some() {
                        self.inner
                            .on_compaction_committed(session, turn, step)
                            .await?;
                    }
                    if report.surface_advanced {
                        // Give inner hook (e.g. SystemPromptAssembler) a chance to re-emit
                        // shadowed `<system-reminder>` blocks before retrying the model step.
                        self.inner.on_before_model(session, turn, step).await?;
                        return Ok(StepErrorRecovery::Retry);
                    }
                }
                Err(_) => {
                    // Journal watermark has already been advanced past `CompactionStart`
                    // + `CompactionEnd { error }`; fall through to `Fail` so AgentLoopDriver
                    // closes the turn cleanly with `StepEnd` + `TurnEnd { Error }`.
                }
            }
        }
        self.inner
            .on_request_error(session, turn, step, error)
            .await
    }

    async fn on_turn_stopping(
        &self,
        session: &SessionLog,
        turn: u32,
    ) -> CoreResult<Option<String>> {
        self.inner.on_turn_stopping(session, turn).await
    }

    async fn on_session_progress(
        &self,
        session: &SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        self.inner.on_session_progress(session, turn, step).await
    }
}
