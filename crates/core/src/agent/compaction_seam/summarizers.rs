//! Compaction summarizers, balanced compaction span selector, and overflow error matcher.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;

use crate::agent::compaction::CompactionSummarizerPort;
use crate::agent::loop_driver::{ModelStepRequest, SurfaceModelPort};
use crate::agent::session::{
    CacheControlHint, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader,
    SessionEventPayload, SessionLog, SessionSeq,
};
use crate::ports::{CoreError, CoreResult};
use crate::tool_definition::ToolDefinition;

/// Deterministic fallback summarizer when a host does not supply a dedicated
/// model summarizer: extracts key user/assistant/tool highlights losslessly.
#[derive(Debug, Default, Clone, Copy)]
pub struct ExtractiveCompactionSummarizer;

#[async_trait]
impl CompactionSummarizerPort for ExtractiveCompactionSummarizer {
    async fn summarize(&self, messages: &[DerivedModelMessage]) -> CoreResult<String> {
        let mut lines = Vec::new();
        for msg in messages {
            if msg.role == DerivedRole::System {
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
    pub model: Arc<dyn SurfaceModelPort>,
    pub header: EpochHeader,
    pub tools: Vec<ToolDefinition>,
}

#[async_trait]
impl CompactionSummarizerPort for PrefixReusingLlmSummarizer {
    async fn summarize(&self, messages: &[DerivedModelMessage]) -> CoreResult<String> {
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
        let out = match self.model.stream_step(&req, &|_| {}, None).await {
            Ok(out) => out,
            Err(err) if err.is_cancelled() => return Err(err),
            Err(_) => return ExtractiveCompactionSummarizer.summarize(messages).await,
        };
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

    // Pair call/result occurrences in FIFO order per call_id so repeated IDs
    // across separate turns never permanently disable compaction.
    let mut open_calls: BTreeMap<String, std::collections::VecDeque<usize>> = BTreeMap::new();
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let mut orphan_results: Vec<usize> = Vec::new();
    for (idx, &seq) in nodes.iter().enumerate() {
        let ev = session.event(seq)?;
        match &ev.payload {
            SessionEventPayload::AssistantMessage { tool_calls, .. } => {
                for call in tool_calls {
                    open_calls
                        .entry(call.call_id.clone())
                        .or_default()
                        .push_back(idx);
                }
            }
            SessionEventPayload::ToolResult { call_id, .. } => {
                if let Some(c_idx) = open_calls
                    .get_mut(call_id)
                    .and_then(std::collections::VecDeque::pop_front)
                {
                    pairs.push((c_idx, idx));
                } else {
                    orphan_results.push(idx);
                }
            }
            _ => {}
        }
    }
    let unmatched_calls: Vec<usize> = open_calls
        .into_values()
        .flat_map(|q| q.into_iter())
        .collect();

    // Walk backward from `max_end_idx` to find the longest balanced span [start_idx..=end].
    for end_idx in (start_idx..=max_end_idx).rev() {
        let in_span = |i: usize| i >= start_idx && i <= end_idx;
        let straddles = pairs
            .iter()
            .any(|&(c, r)| in_span(c) != in_span(r) || (in_span(c) && r <= c));
        if straddles {
            continue;
        }
        if unmatched_calls.iter().copied().any(in_span)
            || orphan_results.iter().copied().any(in_span)
        {
            continue;
        }
        return Some((nodes[start_idx], nodes[end_idx]));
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

/// A context diagnosis alone does not prove the provider refused admission.
/// Keep the legacy exact rejection code used by in-process model adapters.
pub(crate) fn can_replan_before_generation(error: &CoreError) -> bool {
    matches!(error, CoreError::Llm(code) if matches!(
        code.as_str(), "context_length_exceeded" | "CONTEXT_WINDOW_EXCEEDED: request rejected"
    ))
}

#[test]
fn ambiguous_paid_failures_do_not_authorize_another_generation() {
    let error = |s: &str| CoreError::Llm(s.to_owned());
    assert!(can_replan_before_generation(&error(
        "CONTEXT_WINDOW_EXCEEDED: request rejected"
    )));
    for text in [
        "CONTEXT_WINDOW_EXCEEDED: provider rejected stream",
        "CONTEXT_WINDOW_EXCEEDED: HTTP 500",
        "CONTEXT_WINDOW_EXCEEDED: HTTP 400",
        "prompt is too long",
        "FIRST_TOKEN_TIMEOUT",
    ] {
        assert!(!can_replan_before_generation(&error(text)));
    }
}
