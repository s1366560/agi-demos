//! Deterministic and provider-usage-anchored token meters for compaction pressure tracking.

use crate::agent::session::{ContentBlock, DerivedModelMessage, SessionSeq};

/// Deterministic token estimator used to drive compaction pressure and recovery.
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

/// Portable, deterministic 4-bytes-per-token estimator.
/// Non-offloaded images are budgeted realistically (`>= 1200` tokens) so Stage-1
/// image offload triggers reliably.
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

#[derive(Debug, Clone, Copy)]
struct TokenMeterAnchor {
    anchor_seq: SessionSeq,
    anchor_tokens: u64,
    anchor_heuristic_total: Option<u64>,
    first_seq: Option<SessionSeq>,
}

/// Provider-usage-anchored token meter: anchors on the latest provider-reported
/// `(prompt_tokens + completion_tokens)` at `anchor_seq` and applies signed
/// heuristic deltas relative to the anchored full surface so both subsequent appends
/// and Stage-1 spills/image offloads adjust the token estimate accurately.
///
/// When called on a strict compacted sub-slice (e.g. `&selected` in
/// `compact_balanced_region`, which excludes leading `SystemMessage` or `anchor_seq`),
/// falls back cleanly to [`CharEstimateTokenMeter`] to avoid negative subtraction bias.
#[derive(Debug, Default)]
pub struct AnchoredTokenMeter {
    anchor: std::sync::RwLock<Option<TokenMeterAnchor>>,
}

impl AnchoredTokenMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_provider_usage(&self, as_of_seq: SessionSeq, total_context_tokens: u64) {
        if let Ok(mut guard) = self.anchor.write() {
            *guard = Some(TokenMeterAnchor {
                anchor_seq: as_of_seq,
                anchor_tokens: total_context_tokens,
                anchor_heuristic_total: None,
                first_seq: None,
            });
        }
    }

    pub fn record_provider_usage_for_surface(
        &self,
        as_of_seq: SessionSeq,
        total_context_tokens: u64,
        surface_messages: &[DerivedModelMessage],
    ) {
        let heuristic_total = CharEstimateTokenMeter.estimate_messages(surface_messages);
        let first_seq = surface_messages.first().map(|m| m.seq);
        if let Ok(mut guard) = self.anchor.write() {
            *guard = Some(TokenMeterAnchor {
                anchor_seq: as_of_seq,
                anchor_tokens: total_context_tokens,
                anchor_heuristic_total: Some(heuristic_total),
                first_seq,
            });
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
        let Some(anchor) = anchor else {
            return fallback.estimate_messages(messages);
        };
        if !messages.iter().any(|m| m.seq == anchor.anchor_seq) {
            // Surface was compacted past the anchor; fall back to full char estimate.
            return fallback.estimate_messages(messages);
        }
        if let Some(first_seq) = anchor.first_seq {
            if messages.first().map(|m| m.seq) != Some(first_seq) {
                // Subset estimation (e.g. compacted span excluding SystemMessage at nodes[0]):
                // fall back cleanly to CharEstimateTokenMeter rather than applying full-surface delta.
                return fallback.estimate_messages(messages);
            }
        }
        if let Some(anchor_est) = anchor.anchor_heuristic_total {
            let curr_est = fallback.estimate_messages(messages);
            let adjusted = (anchor.anchor_tokens as i128) + (curr_est as i128 - anchor_est as i128);
            adjusted.max(1) as u64
        } else {
            let tail: Vec<DerivedModelMessage> = messages
                .iter()
                .filter(|m| m.seq > anchor.anchor_seq)
                .cloned()
                .collect();
            anchor
                .anchor_tokens
                .saturating_add(fallback.estimate_messages(&tail))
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
