//! Two-stage CompactionSeam orchestrating deterministic Stage-1 pruning
//! (`ToolResultPruner` + `ImageOffload`) and Stage-2 balanced region summary
//! (`compact_balanced_region`) inside `AgentLoopDriver` (ADR-0015).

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
    ContentBlock, DerivedModelMessage, SessionEventPayload, SessionLog, SessionPersistencePort,
    SessionSeq,
};
use crate::agent::spill::SpillStorePort;
use crate::agent::spill_projection::{spill_tool_result, ToolResultSpillRequest};
use crate::ports::{Clock, CoreError, CoreResult};

/// Deterministic token estimator used to drive compaction pressure & recovery.
pub trait TokenMeterPort: Send + Sync {
    fn estimate_messages(&self, messages: &[DerivedModelMessage]) -> u64;

    /// Calibrate this meter against provider-reported usage for the exact
    /// surface ending at `as_of_seq`. Deterministic meters may ignore this.
    fn record_surface_usage(
        &self,
        _as_of_seq: SessionSeq,
        _total_context_tokens: u64,
        _surface_messages: &[DerivedModelMessage],
    ) {
    }
}

/// Portable, deterministic 4-bytes-per-token estimator matching `compaction.rs`.
/// Non-offloaded images are budgeted realistically (~1,200 tokens) instead of
/// trivial placeholder bytes so Stage-1 image offload triggers reliably.
#[derive(Debug, Default, Clone, Copy)]
pub struct CharEstimateTokenMeter;

pub const ESTIMATED_IMAGE_TOKENS: u64 = 1_200;
pub const ESTIMATED_OFFLOADED_IMAGE_TOKENS: u64 = 6;

impl TokenMeterPort for CharEstimateTokenMeter {
    fn estimate_messages(&self, messages: &[DerivedModelMessage]) -> u64 {
        messages
            .iter()
            .map(|msg| {
                let block_tokens: u64 = msg
                    .content
                    .iter()
                    .map(|block| match block {
                        ContentBlock::Text { text } => (text.len() as u64 / 4).max(1),
                        ContentBlock::SpillPreview { preview, .. } => {
                            (preview.len() as u64 / 4).max(1)
                        }
                        ContentBlock::ImageRef { offloaded, .. } => {
                            if *offloaded {
                                ESTIMATED_OFFLOADED_IMAGE_TOKENS
                            } else {
                                ESTIMATED_IMAGE_TOKENS
                            }
                        }
                        ContentBlock::Thinking {
                            text,
                            signature,
                            redacted,
                        } => {
                            let bytes = if *redacted && text.is_empty() {
                                signature.as_deref().map_or(0, str::len)
                            } else {
                                text.len()
                            };
                            (bytes as u64 / 4).max(1)
                        }
                    })
                    .sum();
                let tool_call_tokens: u64 = msg
                    .tool_calls
                    .iter()
                    .map(|tc| ((tc.name.len() + tc.raw_arguments.len()) as u64 / 4).max(4))
                    .sum();
                4 + block_tokens + tool_call_tokens
            })
            .sum()
    }
}

/// Provider-usage-anchored token meter: anchors on the latest provider-reported
/// `(prompt_tokens + completion_tokens)` at `anchor_seq` and applies signed
/// heuristic deltas relative to the anchored surface so both subsequent appends
/// and Stage-1 spills/image offloads adjust the token estimate accurately.
#[derive(Debug, Default)]
pub struct AnchoredTokenMeter {
    anchor: std::sync::RwLock<Option<(SessionSeq, u64, Option<u64>)>>,
}

impl AnchoredTokenMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_provider_usage(&self, as_of_seq: SessionSeq, total_context_tokens: u64) {
        if let Ok(mut guard) = self.anchor.write() {
            *guard = Some((as_of_seq, total_context_tokens, None));
        }
    }

    pub fn record_provider_usage_for_surface(
        &self,
        as_of_seq: SessionSeq,
        total_context_tokens: u64,
        surface_messages: &[DerivedModelMessage],
    ) {
        let heuristic_total = CharEstimateTokenMeter.estimate_messages(surface_messages);
        if let Ok(mut guard) = self.anchor.write() {
            *guard = Some((as_of_seq, total_context_tokens, Some(heuristic_total)));
        }
    }
}

impl TokenMeterPort for AnchoredTokenMeter {
    fn estimate_messages(&self, messages: &[DerivedModelMessage]) -> u64 {
        let fallback = CharEstimateTokenMeter;
        if messages.is_empty() {
            return 0;
        }
        let anchor = self.anchor.read().ok().and_then(|g| *g);
        let Some((anchor_seq, anchor_tokens, anchor_heuristic_total)) = anchor else {
            return fallback.estimate_messages(messages);
        };
        if !messages.iter().any(|m| m.seq == anchor_seq) {
            // Surface was compacted past the anchor; fall back to full char estimate.
            return fallback.estimate_messages(messages);
        }
        if let Some(anchor_est) = anchor_heuristic_total {
            let curr_est = fallback.estimate_messages(messages);
            let adjusted = (anchor_tokens as i128) + (curr_est as i128 - anchor_est as i128);
            adjusted.max(1) as u64
        } else {
            let tail: Vec<DerivedModelMessage> = messages
                .iter()
                .filter(|m| m.seq > anchor_seq)
                .cloned()
                .collect();
            anchor_tokens.saturating_add(fallback.estimate_messages(&tail))
        }
    }

    fn record_surface_usage(
        &self,
        as_of_seq: SessionSeq,
        total_context_tokens: u64,
        surface_messages: &[DerivedModelMessage],
    ) {
        self.record_provider_usage_for_surface(as_of_seq, total_context_tokens, surface_messages);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPolicy {
    pub max_context_tokens: u64,
    pub pressure_threshold_tokens: u64,
    pub target_tokens: u64,
    pub protect_recent_nodes: usize,
    pub stage1_inline_bytes: usize,
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            max_context_tokens: 128_000,
            pressure_threshold_tokens: 96_000,
            target_tokens: 64_000,
            protect_recent_nodes: 4,
            stage1_inline_bytes: 1024,
        }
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
        let events = session.events();
        if already < events.len() {
            self.store
                .append_events(session.id(), &events[already..])
                .await?;
            self.persisted_len.store(events.len(), Ordering::SeqCst);
            Ok(events.len() - already)
        } else {
            Ok(0)
        }
    }

    fn advance_to(&self, len: usize) {
        self.persisted_len.store(len, Ordering::SeqCst);
    }

    fn store(&self) -> &dyn SessionPersistencePort {
        self.store.as_ref()
    }
}

/// Deterministic fallback summarizer when a host does not supply a dedicated
/// model summarizer: extracts key user/assistant/tool highlights losslessly.
#[derive(Debug, Default, Clone, Copy)]
pub struct ExtractiveCompactionSummarizer;

#[async_trait]
impl CompactionSummarizerPort for ExtractiveCompactionSummarizer {
    async fn summarize(&self, messages: &[DerivedModelMessage]) -> CoreResult<String> {
        let mut lines = Vec::new();
        for msg in messages {
            if msg.role == crate::agent::session::DerivedRole::System {
                continue;
            }
            let role = format!("{:?}", msg.role).to_lowercase();
            let snippet: String = msg
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    ContentBlock::SpillPreview { preview, .. } => Some(preview.as_str()),
                    ContentBlock::ImageRef { media_id, .. } => Some(media_id.as_str()),
                    ContentBlock::Thinking { .. } => None,
                })
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect();
            if !snippet.is_empty() {
                lines.push(format!("[{role} #{seq}] {snippet}", seq = msg.seq));
            }
        }
        if lines.is_empty() {
            Ok("Compacted earlier conversation steps.".to_string())
        } else {
            Ok(format!("Compacted history summary:\n{}", lines.join("\n")))
        }
    }
}

/// Prefix-reusing LLM compaction summarizer (DSH `summarizer.ts` pattern).
///
/// Reuses the exact preceding conversation prefix (including leading
/// `SystemMessage` and declared `ToolDefinition`s) and appends a single trailing
/// summarization instruction with prompt cache hints so providers hit KV cache
/// rather than re-prefilling the entire compacted span. Falls back cleanly to
/// [`ExtractiveCompactionSummarizer`] if the model returns empty text.
pub struct PrefixReusingLlmSummarizer {
    pub model: Arc<dyn crate::agent::loop_driver::SurfaceModelPort>,
    pub header: crate::agent::session::EpochHeader,
    pub tools: Vec<crate::tool_definition::ToolDefinition>,
}

#[async_trait]
impl CompactionSummarizerPort for PrefixReusingLlmSummarizer {
    async fn summarize(&self, messages: &[DerivedModelMessage]) -> CoreResult<String> {
        use crate::agent::loop_driver::ModelStepRequest;
        use crate::agent::session::{CacheControlHint, DerivedRole};

        let mut prompt_messages = messages.to_vec();
        let next_seq = prompt_messages.last().map_or(0, |m| m.seq + 1);
        prompt_messages.push(DerivedModelMessage {
            seq: next_seq,
            role: DerivedRole::User,
            content: vec![ContentBlock::Text {
                text: "Summarize the conversation above into a concise, factual state checkpoint preserving: (1) user goals and constraints, (2) completed actions and verified file paths/decisions, (3) open tasks and blockers. Do not call any tools.".into(),
            }],
            tool_calls: Vec::new(),
            call_id: None,
            is_error: false,
        });

        let mut cache_hints = vec![CacheControlHint::SystemPrefix];
        if !self.tools.is_empty() {
            cache_hints.push(CacheControlHint::ToolDefinitions);
        }
        cache_hints.push(CacheControlHint::LastUserTurn);

        let req = ModelStepRequest {
            header: &self.header,
            messages: &prompt_messages,
            tools: &self.tools,
            cache_hints,
            turn: 0,
            step: 0,
        };
        let out = self.model.stream_step(&req, &|_| {}, None).await?;
        let text: String = out
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if text.trim().is_empty() {
            ExtractiveCompactionSummarizer.summarize(messages).await
        } else {
            Ok(text)
        }
    }
}

/// Find the largest valid balanced non-system span `(start_seq, end_seq)`
/// strictly after any leading `SystemMessage` nodes and before the protected
/// recent tail where every `ToolCall` inside the span has its matching
/// `ToolResult` inside the same span (zero orphaned tool pairs, and `nodes[0]`
/// system prompt is never destroyed).
pub fn select_balanced_compaction_span(
    session: &SessionLog,
    protect_recent_nodes: usize,
) -> Option<(SessionSeq, SessionSeq)> {
    let nodes = session.surface().nodes();
    if nodes.len() < 2 {
        return None;
    }

    // Never compact leading SystemMessage nodes (protects static system prompt).
    let start_idx = nodes.iter().position(|&seq| {
        !matches!(
            session.event(seq).map(|e| &e.payload),
            Some(SessionEventPayload::SystemMessage { .. })
        )
    })?;

    let max_end_idx = nodes.len().checked_sub(protect_recent_nodes + 1)?;
    if start_idx > max_end_idx {
        return None;
    }

    // Track call/result positions across all active surface nodes.
    let mut call_pos: BTreeMap<String, usize> = BTreeMap::new();
    let mut result_pos: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, &seq) in nodes.iter().enumerate() {
        let ev = session.event(seq)?;
        match &ev.payload {
            SessionEventPayload::AssistantMessage { tool_calls, .. } => {
                for call in tool_calls {
                    call_pos.insert(call.call_id.clone(), idx);
                }
            }
            SessionEventPayload::ToolResult { call_id, .. } => {
                result_pos.insert(call_id.clone(), idx);
            }
            _ => {}
        }
    }

    // Walk backward from `max_end_idx` to find the longest balanced span [start_idx..=end].
    for end_idx in (start_idx..=max_end_idx).rev() {
        let mut balanced = true;
        for (id, &c_idx) in &call_pos {
            let r_idx = result_pos.get(id).copied();
            let call_in = c_idx >= start_idx && c_idx <= end_idx;
            let result_in = r_idx.is_some_and(|r| r >= start_idx && r <= end_idx);
            if call_in != result_in {
                balanced = false;
                break;
            }
            if call_in && r_idx.is_none_or(|r| r <= c_idx) {
                balanced = false;
                break;
            }
        }
        if !balanced {
            continue;
        }
        let orphan_result = result_pos.iter().any(|(id, &r_idx)| {
            r_idx >= start_idx && r_idx <= end_idx && !call_pos.contains_key(id)
        });
        if !orphan_result {
            return Some((nodes[start_idx], nodes[end_idx]));
        }
    }
    None
}

/// Protocol-level check for provider context-overflow errors.
pub fn is_context_overflow_error(error: &CoreError) -> bool {
    let CoreError::Llm(msg) = error else {
        return false;
    };
    let lower = msg.to_ascii_lowercase();
    [
        "context_length_exceeded",
        "context_window_exceeded",
        "maximum context length",
        "prompt is too long",
        "prompt_too_long",
        "too many tokens",
        "token limit exceeded",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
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
        let tokens_before = self.measure_active_tokens(session);
        if open_compaction(session).is_some()
            || (!force_overflow && tokens_before < self.policy.pressure_threshold_tokens)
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
            .run_stage1(session, journal, timestamp_ms, force_overflow)
            .await?;
        let stage1_advanced = stage1.spilled_tool_results > 0 || stage1.offloaded_images > 0;

        let need_stage2 =
            stage1.tokens_after > self.policy.target_tokens || (force_overflow && !stage1_advanced);
        let mut stage2_outcome = None;
        if need_stage2 {
            let span = select_balanced_compaction_span(session, self.policy.protect_recent_nodes)
                .or_else(|| {
                    force_overflow
                        .then(|| select_balanced_compaction_span(session, 1))
                        .flatten()
                });
            if let Some((start_seq, end_seq)) = span {
                journal.flush_pending(session).await?;
                let compaction_id = format!("cmp-t{}-s{}", turn.unwrap_or(0), session.next_seq());
                let outcome = compact_balanced_region(
                    session,
                    journal.store(),
                    self.summarizer.as_ref(),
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
                .await?;
                journal.advance_to(session.events().len());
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
        session: &mut SessionLog,
        journal: &SyncedSessionJournal,
        timestamp_ms: u64,
        force_overflow: bool,
    ) -> CoreResult<Stage1Report> {
        let tokens_before = self.measure_active_tokens(session);
        let nodes = session.surface().nodes().to_vec();
        let prune_limit = nodes.len().saturating_sub(self.policy.protect_recent_nodes);

        let mut visited: BTreeSet<SessionSeq> = BTreeSet::new();
        let (mut spilled_tool_results, mut offloaded_images) = self
            .prune_stage1_slice(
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
        candidates: &[SessionSeq],
        visited: &mut BTreeSet<SessionSeq>,
        session: &mut SessionLog,
        journal: &SyncedSessionJournal,
        timestamp_ms: u64,
    ) -> CoreResult<(usize, usize)> {
        let mut spilled_tool_results = 0usize;
        let mut offloaded_images = 0usize;

        for &seq in candidates {
            if !visited.insert(seq) {
                continue;
            }
            let Some(event) = session.event(seq).cloned() else {
                continue;
            };
            let mut active_seq = seq;

            if let Some(spills) = &self.spills {
                if let SessionEventPayload::ToolResult { content, .. } = &event.payload {
                    for (block_idx, block) in content.iter().enumerate() {
                        if let ContentBlock::Text { text } = block {
                            if text.len() > self.policy.stage1_inline_bytes {
                                journal.flush_pending(session).await?;
                                if let Some(receipt) = spill_tool_result(
                                    session,
                                    journal.store(),
                                    spills.as_ref(),
                                    ToolResultSpillRequest {
                                        target_seq: active_seq,
                                        text_block: block_idx,
                                        inline_bytes: self.policy.stage1_inline_bytes,
                                        timestamp_ms,
                                        generation_digest: &self.generation_digest,
                                    },
                                )
                                .await?
                                {
                                    active_seq = receipt.replacement_seq;
                                    journal.advance_to(session.events().len());
                                    spilled_tool_results += 1;
                                }
                            }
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
                    if offload_session_images(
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
                    .await?
                    .is_some()
                    {
                        journal.advance_to(session.events().len());
                        offloaded_images += image_indexes.len();
                    }
                }
            }
        }

        Ok((spilled_tool_results, offloaded_images))
    }
}

/// Composable `LoopHookPort` adapter attaching `CompactionSeam` to any
/// `AgentLoopDriver` host (`on_before_model` pressure + `on_request_error` overflow).
pub struct CompactionLoopHook<H: LoopHookPort> {
    inner: H,
    seam: Arc<CompactionSeam>,
    journal: SyncedSessionJournal,
    clock: Arc<dyn Clock>,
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
        }
    }

    pub fn journal(&self) -> &SyncedSessionJournal {
        &self.journal
    }
}

#[async_trait]
impl<H: LoopHookPort> LoopHookPort for CompactionLoopHook<H> {
    async fn on_pre_step(&self, session: &SessionLog, turn: u32, step: u32) -> PreStepAdmission {
        self.inner.on_pre_step(session, turn, step).await
    }

    async fn on_before_model(
        &self,
        session: &mut SessionLog,
        turn: u32,
        step: u32,
    ) -> CoreResult<()> {
        let now = self.clock.now_ms().max(0) as u64;
        let _ = self
            .seam
            .compact_if_needed(session, &self.journal, Some(turn), now, false)
            .await?;
        self.inner.on_before_model(session, turn, step).await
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
        if is_context_overflow_error(error) {
            let now = self.clock.now_ms().max(0) as u64;
            let report = self
                .seam
                .compact_if_needed(session, &self.journal, Some(turn), now, true)
                .await?;
            if report.surface_advanced {
                return Ok(StepErrorRecovery::Retry);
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::agent::session::{MessageSource, SurfaceOp, TokenUsage, ToolCallSpec};
    use crate::agent::spill::SpillStorePort;

    #[derive(Default)]
    struct MemPersistence {
        rows: Mutex<BTreeMap<String, Vec<crate::agent::session::SessionEventEnvelope>>>,
    }

    #[async_trait]
    impl SessionPersistencePort for MemPersistence {
        async fn append_events(
            &self,
            session_id: &str,
            events: &[crate::agent::session::SessionEventEnvelope],
        ) -> CoreResult<()> {
            let mut guard = self.rows.lock().unwrap();
            let vec = guard.entry(session_id.to_string()).or_default();
            if let Some(first) = events.first() {
                if first.seq != vec.len() as u64 {
                    return Err(CoreError::Storage(format!(
                        "seq mismatch expected {} got {}",
                        vec.len(),
                        first.seq
                    )));
                }
            }
            vec.extend(events.iter().cloned());
            Ok(())
        }
        async fn load_events(
            &self,
            session_id: &str,
        ) -> CoreResult<Vec<crate::agent::session::SessionEventEnvelope>> {
            Ok(self
                .rows
                .lock()
                .unwrap()
                .get(session_id)
                .cloned()
                .unwrap_or_default())
        }
        async fn list_session_ids(&self) -> CoreResult<Vec<String>> {
            Ok(self.rows.lock().unwrap().keys().cloned().collect())
        }
    }

    #[derive(Default)]
    struct MemSpill {
        blobs: Mutex<BTreeMap<String, Arc<str>>>,
    }

    #[async_trait]
    impl SpillStorePort for MemSpill {
        async fn save(&self, session_id: &str, spill_id: &str, content: &str) -> CoreResult<()> {
            self.blobs
                .lock()
                .unwrap()
                .insert(format!("{session_id}:{spill_id}"), Arc::from(content));
            Ok(())
        }
        async fn load(&self, session_id: &str, spill_id: &str) -> CoreResult<Option<Arc<str>>> {
            Ok(self
                .blobs
                .lock()
                .unwrap()
                .get(&format!("{session_id}:{spill_id}"))
                .cloned())
        }
    }

    #[test]
    fn two_stage_compaction_prunes_tool_results_then_compacts_balanced_prefix() {
        let mut session = SessionLog::new("s-cmp-seam");
        // Append 3 balanced turn pairs with oversized tool output on turn 1.
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "u1".into(),
                    content: vec![ContentBlock::Text {
                        text: "step 1 user".into(),
                    }],
                    source: MessageSource::User,
                },
                1,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::AssistantMessage {
                    turn: 1,
                    step: 1,
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c1".into(),
                        name: "bash".into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: Some(TokenUsage::default()),
                    interrupted: false,
                },
                2,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::ToolResult {
                    turn: 1,
                    step: 1,
                    call_id: "c1".into(),
                    is_error: false,
                    content: vec![ContentBlock::Text {
                        text: "verbose log line\n".repeat(120),
                    }],
                    error: None,
                    meta: None,
                },
                3,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "u2".into(),
                    content: vec![ContentBlock::Text {
                        text: "recent follow-up".into(),
                    }],
                    source: MessageSource::User,
                },
                4,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::AssistantMessage {
                    turn: 2,
                    step: 1,
                    content: vec![ContentBlock::Text {
                        text: "recent answer".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: Some(TokenUsage::default()),
                    interrupted: false,
                },
                5,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();

        let store = Arc::new(MemPersistence::default());
        let spills = Arc::new(MemSpill::default());
        let journal = SyncedSessionJournal::new(store.clone(), 0);
        let seam = CompactionSeam {
            policy: CompactionPolicy {
                max_context_tokens: 200,
                pressure_threshold_tokens: 100,
                target_tokens: 40,
                protect_recent_nodes: 2,
                stage1_inline_bytes: 128,
            },
            meter: Arc::new(CharEstimateTokenMeter),
            summarizer: Arc::new(ExtractiveCompactionSummarizer),
            spills: Some(spills.clone()),
            image_authority: None,
            provider: "local".into(),
            model: "test-model".into(),
            generation_digest: "gen-1".into(),
        };

        let report = futures::executor::block_on(seam.compact_if_needed(
            &mut session,
            &journal,
            Some(2),
            10,
            false,
        ))
        .unwrap();
        assert!(report.surface_advanced);
        assert_eq!(report.stage1.spilled_tool_results, 1);
        assert!(report.stage2_outcome.is_some());
        assert!(report.tokens_after < report.stage1.tokens_before);
        // Persisted journal contains complete audit history (zero sequence gaps).
        let persisted = futures::executor::block_on(store.load_events("s-cmp-seam")).unwrap();
        assert_eq!(persisted.len(), session.events().len());
        assert!(open_compaction(&session).is_none());
    }

    #[test]
    fn anchored_token_meter_signed_delta_shrinks_after_stage1_spill_and_handles_multi_block_results(
    ) {
        let mut session = SessionLog::new("s-multi-spill");
        session
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "u1".into(),
                    content: vec![ContentBlock::Text {
                        text: "run multi block".into(),
                    }],
                    source: MessageSource::User,
                },
                1,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::AssistantMessage {
                    turn: 1,
                    step: 1,
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c1".into(),
                        name: "bash".into(),
                        raw_arguments: "{}".into(),
                    }],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 4_000,
                        completion_tokens: 200,
                        cached_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    interrupted: false,
                },
                2,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::ToolResult {
                    turn: 1,
                    step: 1,
                    call_id: "c1".into(),
                    is_error: false,
                    content: vec![
                        ContentBlock::Text {
                            text: "stdout line\n".repeat(120),
                        },
                        ContentBlock::Text {
                            text: "stderr line\n".repeat(120),
                        },
                    ],
                    error: None,
                    meta: None,
                },
                3,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        session
            .append(
                SessionEventPayload::AssistantMessage {
                    turn: 1,
                    step: 2,
                    content: vec![ContentBlock::Text {
                        text: "done".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: Some(TokenUsage {
                        prompt_tokens: 8_000,
                        completion_tokens: 100,
                        cached_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    interrupted: false,
                },
                4,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();

        let meter = Arc::new(AnchoredTokenMeter::new());
        let before_surface = session.derive_messages();
        meter.record_provider_usage_for_surface(3, 8_100, &before_surface);
        let tokens_before = meter.estimate_messages(&before_surface);
        assert_eq!(tokens_before, 8_100);

        let store = Arc::new(MemPersistence::default());
        let spills = Arc::new(MemSpill::default());
        let journal = SyncedSessionJournal::new(store.clone(), 0);
        let seam = CompactionSeam {
            policy: CompactionPolicy {
                max_context_tokens: 10_000,
                pressure_threshold_tokens: 5_000,
                target_tokens: 7_500,
                protect_recent_nodes: 1,
                stage1_inline_bytes: 128,
            },
            meter: meter.clone(),
            summarizer: Arc::new(ExtractiveCompactionSummarizer),
            spills: Some(spills),
            image_authority: None,
            provider: "local".into(),
            model: "test".into(),
            generation_digest: "gen-1".into(),
        };

        let report = futures::executor::block_on(seam.compact_if_needed(
            &mut session,
            &journal,
            Some(1),
            10,
            false,
        ))
        .unwrap();
        assert_eq!(
            report.stage1.spilled_tool_results, 2,
            "both oversized text blocks must spill sequentially without stale seq error"
        );
        assert!(
            report.stage1.tokens_after < report.stage1.tokens_before,
            "signed-delta AnchoredTokenMeter must decrease after Stage-1 spill: before={} after={}",
            report.stage1.tokens_before,
            report.stage1.tokens_after
        );
    }

    #[test]
    fn prefix_reusing_llm_summarizer_receives_system_prompt_and_tool_definitions() {
        use crate::agent::loop_driver::{ModelStepOutput, ModelStepRequest, SurfaceModelPort};
        use crate::agent::session::{DerivedRole, EpochHeader, StopReason};
        use crate::tool_definition::ToolDefinition;

        struct CapturingModel {
            saw_system: std::sync::atomic::AtomicBool,
            saw_tools: AtomicUsize,
        }

        #[async_trait]
        impl SurfaceModelPort for CapturingModel {
            async fn generate_step(
                &self,
                _header: &EpochHeader,
                _messages: &[DerivedModelMessage],
            ) -> CoreResult<ModelStepOutput> {
                unreachable!("stream_step should be called")
            }

            async fn stream_step(
                &self,
                request: &ModelStepRequest<'_>,
                _on_frame: &(dyn Fn(crate::agent::session::CompactStreamFrame) + Send + Sync),
                _cancel: Option<&crate::agent::loop_driver::LoopCancellation>,
            ) -> CoreResult<ModelStepOutput> {
                if request
                    .messages
                    .first()
                    .is_some_and(|m| m.role == DerivedRole::System)
                {
                    self.saw_system.store(true, Ordering::SeqCst);
                }
                self.saw_tools.store(request.tools.len(), Ordering::SeqCst);
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "concise checkpoint".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                })
            }
        }

        let mut session = SessionLog::new("s-prefix-reuse");
        session
            .append(
                SessionEventPayload::SystemMessage {
                    turn: 0,
                    step: 0,
                    content: vec![ContentBlock::Text {
                        text: "static system prompt".into(),
                    }],
                    source_id: "preset".into(),
                    reset: false,
                },
                1,
                Some(SurfaceOp::Append),
                vec![],
                "gen-1",
                false,
            )
            .unwrap();
        for i in 0..4 {
            session
                .append(
                    SessionEventPayload::UserMessage {
                        message_id: format!("u-{i}"),
                        content: vec![ContentBlock::Text {
                            text: "payload ".repeat(40),
                        }],
                        source: MessageSource::User,
                    },
                    2 + i,
                    Some(SurfaceOp::Append),
                    vec![],
                    "gen-1",
                    false,
                )
                .unwrap();
        }

        let model = Arc::new(CapturingModel {
            saw_system: std::sync::atomic::AtomicBool::new(false),
            saw_tools: AtomicUsize::new(0),
        });
        let header = EpochHeader {
            provider: "test".into(),
            model: "test-model".into(),
            reasoning_effort: None,
            max_tokens: Some(256),
            tool_names: vec!["read".into()],
        };
        let summarizer = Arc::new(PrefixReusingLlmSummarizer {
            model: model.clone(),
            header,
            tools: vec![ToolDefinition::new(
                "read",
                "read file",
                serde_json::json!({}),
            )],
        });

        let store = Arc::new(MemPersistence::default());
        let journal = SyncedSessionJournal::new(store, 0);
        let seam = CompactionSeam {
            policy: CompactionPolicy {
                max_context_tokens: 100,
                pressure_threshold_tokens: 50,
                target_tokens: 30,
                protect_recent_nodes: 1,
                stage1_inline_bytes: 1024,
            },
            meter: Arc::new(CharEstimateTokenMeter),
            summarizer,
            spills: None,
            image_authority: None,
            provider: "test".into(),
            model: "test-model".into(),
            generation_digest: "gen-1".into(),
        };

        let report = futures::executor::block_on(seam.compact_if_needed(
            &mut session,
            &journal,
            Some(1),
            20,
            false,
        ))
        .unwrap();
        assert!(report.stage2_outcome.is_some());
        assert!(
            model.saw_system.load(Ordering::SeqCst),
            "PrefixReusingLlmSummarizer must receive leading SystemMessage for KV cache reuse"
        );
        assert_eq!(model.saw_tools.load(Ordering::SeqCst), 1);
        // Leading SystemMessage at seq 0 must remain preserved on active surface.
        assert_eq!(session.surface().nodes()[0], 0);
    }
}
