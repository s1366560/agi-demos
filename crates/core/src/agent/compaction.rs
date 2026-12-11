//! Durably replace a balanced model-history span while retaining its transcript.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;

use super::session::{
    ContentBlock, DerivedModelMessage, MessageSource, SessionEventPayload, SessionLog,
    SessionPersistencePort, SessionSeq, SurfaceOp,
};
use crate::ports::{CoreError, CoreResult};

#[async_trait]
pub trait CompactionSummarizerPort: Send + Sync {
    async fn summarize(&self, messages: &[DerivedModelMessage]) -> CoreResult<String>;
}

#[derive(Debug, Clone, Copy)]
pub struct CompactionRequest<'a> {
    pub id: &'a str,
    pub start_seq: SessionSeq,
    pub end_seq: SessionSeq,
    pub turn: Option<u32>,
    pub timestamp_ms: u64,
    pub provider: &'a str,
    pub model: &'a str,
    pub generation_digest: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionOutcome {
    pub summary_seq: SessionSeq,
    pub shadowed_seqs: Vec<SessionSeq>,
}

/// An open marker can be reconstructed on restart. Finding one is not
/// proof that the writer has died; only the host can establish that.
pub fn open_compaction(session: &SessionLog) -> Option<&str> {
    let mut active = None;
    for event in session.iter_events() {
        match &event.payload {
            SessionEventPayload::SessionEndSeed { .. } => active = None,
            SessionEventPayload::CompactionStart { compaction_id, .. } => {
                active = Some(compaction_id.as_str());
            }
            SessionEventPayload::CompactionEnd { compaction_id, .. }
                if active == Some(compaction_id.as_str()) =>
            {
                active = None;
            }
            _ => {}
        }
    }
    active
}

fn balanced_span(
    session: &SessionLog,
    start_seq: SessionSeq,
    end_seq: SessionSeq,
) -> CoreResult<Vec<SessionSeq>> {
    let nodes = session.surface().nodes();
    let start = nodes.iter().position(|&seq| seq == start_seq);
    let end = nodes.iter().position(|&seq| seq == end_seq);
    let (Some(start), Some(end)) = (start, end) else {
        return Err(CoreError::Plan(
            "compaction boundaries must be active nodes".into(),
        ));
    };
    if start > end {
        return Err(CoreError::Plan("compaction boundaries are reversed".into()));
    }

    // Require exactly one ordered call/result pair within the span, and do
    // not allow the same identity to straddle it. Unrelated pending calls
    // outside the selected span do not prevent compaction.
    let mut calls = BTreeMap::new();
    let mut results = BTreeMap::new();
    let mut outside = BTreeSet::new();
    for (index, &seq) in nodes.iter().enumerate() {
        let inside = (start..=end).contains(&index);
        let mut record = |id: &str, calls_or_results: &mut BTreeMap<String, usize>| {
            if !inside {
                outside.insert(id.to_owned());
            } else if calls_or_results.insert(id.to_owned(), index).is_some() {
                return Err(CoreError::Plan(
                    "duplicate tool identity in compaction span".into(),
                ));
            }
            Ok(())
        };
        let event = session
            .event(seq)
            .ok_or_else(|| CoreError::Storage("active node is absent from the event log".into()))?;
        match &event.payload {
            SessionEventPayload::AssistantMessage { tool_calls, .. } => {
                for call in tool_calls {
                    record(&call.call_id, &mut calls)?;
                }
            }
            SessionEventPayload::ToolResult { call_id, .. } => record(call_id, &mut results)?,
            _ => {}
        }
    }
    if calls.len() != results.len()
        || calls.iter().any(|(id, call)| {
            outside.contains(id) || results.get(id).is_none_or(|result| result <= call)
        })
    {
        return Err(CoreError::Plan(
            "compaction span must preserve ordered tool call/result pairs".into(),
        ));
    }
    Ok(nodes[start..=end].to_vec())
}

async fn persist_batch(
    session: &mut SessionLog,
    store: &dyn SessionPersistencePort,
    build: impl FnOnce(&mut SessionLog) -> CoreResult<()>,
) -> CoreResult<()> {
    session.seal_event_tail();
    let mut candidate = session.clone();
    build(&mut candidate)?;
    store
        .append_events(session.id(), candidate.event_tail())
        .await?;
    *session = candidate;
    Ok(())
}

fn append_end(
    session: &mut SessionLog,
    request: CompactionRequest<'_>,
    failure: Option<&str>,
) -> CoreResult<()> {
    session.append(
        SessionEventPayload::CompactionEnd {
            compaction_id: request.id.into(),
            turn: request.turn,
            error: failure.map(str::to_owned),
        },
        request.timestamp_ms,
        None,
        vec![],
        request.generation_digest,
        false,
    )?;
    Ok(())
}

/// The input session must mirror the persisted log. The storage port's
/// expected-tail check serializes compaction with other writers. If a storage
/// acknowledgement is lost, reload before deciding whether to recover or retry.
pub async fn compact_balanced_region(
    session: &mut SessionLog,
    store: &dyn SessionPersistencePort,
    summarizer: &dyn CompactionSummarizerPort,
    request: CompactionRequest<'_>,
) -> CoreResult<CompactionOutcome> {
    if request.id.trim().is_empty() || request.generation_digest.trim().is_empty() {
        return Err(CoreError::Plan(
            "compaction identity and generation are required".into(),
        ));
    }
    if open_compaction(session).is_some() {
        return Err(CoreError::Plan(
            "session already has an open compaction".into(),
        ));
    }
    if session.iter_events().any(|event| matches!(
        &event.payload,
        SessionEventPayload::CompactionStart { compaction_id, .. } if compaction_id == request.id
    )) {
        return Err(CoreError::Plan("compaction identity is already recorded".into()));
    }
    let shadowed_seqs = balanced_span(session, request.start_seq, request.end_seq)?;
    let selected_ids: BTreeSet<_> = shadowed_seqs.iter().copied().collect();
    let derived = session.derive_messages();
    let selected: Vec<_> = derived
        .iter()
        .filter(|message| selected_ids.contains(&message.seq))
        .cloned()
        .collect();
    let mut summarizer_input: Vec<_> = derived
        .iter()
        .take_while(|message| {
            !selected_ids.contains(&message.seq)
                && message.role == super::session::DerivedRole::System
        })
        .cloned()
        .collect();
    summarizer_input.extend(selected.iter().cloned());

    persist_batch(session, store, |staged| {
        staged.append(
            SessionEventPayload::CompactionStart {
                compaction_id: request.id.into(),
                turn: request.turn,
            },
            request.timestamp_ms,
            None,
            vec![],
            request.generation_digest,
            false,
        )?;
        Ok(())
    })
    .await?;

    let summary = match summarizer.summarize(&summarizer_input).await {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => {
            persist_batch(session, store, |staged| {
                append_end(staged, request, Some("empty_summary"))
            })
            .await?;
            return Err(CoreError::Plan("compaction summary is empty".into()));
        }
        Err(error) => {
            persist_batch(session, store, |staged| {
                append_end(staged, request, Some("summarizer_failed"))
            })
            .await?;
            return Err(error);
        }
    };
    let shadowed_tokens = selected
        .iter()
        .flat_map(|message| &message.content)
        .map(|block| match block {
            ContentBlock::Text { text } => (text.len() as u64 / 4).max(1),
            ContentBlock::SpillPreview { preview, .. } => (preview.len() as u64 / 4).max(1),
            ContentBlock::ImageRef { offloaded, .. } => {
                if *offloaded {
                    super::compaction_seam::ESTIMATED_OFFLOADED_IMAGE_TOKENS
                } else {
                    super::compaction_seam::ESTIMATED_IMAGE_TOKENS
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
    let summary_seq = session.next_seq() + 1;
    persist_batch(session, store, |staged| {
        staged.append(
            SessionEventPayload::CompactionSummary {
                compaction_id: request.id.into(),
                shadowed_range: (request.start_seq, request.end_seq),
                shadowed_seqs: shadowed_seqs.clone(),
                shadowed_tokens,
                provider: request.provider.into(),
                model: request.model.into(),
            },
            request.timestamp_ms,
            None,
            shadowed_seqs.clone(),
            request.generation_digest,
            false,
        )?;
        staged.append(
            SessionEventPayload::UserMessage {
                message_id: format!("compact-{}", request.id),
                content: vec![ContentBlock::Text { text: summary }],
                source: MessageSource::CompactionCheckpoint {
                    compaction_id: request.id.into(),
                },
            },
            request.timestamp_ms,
            Some(SurfaceOp::Replace {
                start_seq: request.start_seq,
                end_seq: request.end_seq,
                shadowed_seqs: shadowed_seqs.clone(),
            }),
            shadowed_seqs.clone(),
            request.generation_digest,
            false,
        )?;
        append_end(staged, request, None)
    })
    .await?;
    Ok(CompactionOutcome {
        summary_seq,
        shadowed_seqs,
    })
}

/// Call only after the host establishes ownership and that the previous
/// compaction writer has stopped. Reject stale marker/sequence on recovery.
pub async fn close_interrupted_compaction(
    session: &mut SessionLog,
    store: &dyn SessionPersistencePort,
    request: CompactionRequest<'_>,
) -> CoreResult<()> {
    let matching_generation = session.iter_events().rev().find(|event| {
        matches!(
            &event.payload,
            SessionEventPayload::CompactionStart { compaction_id, .. } if compaction_id == request.id
        )
    }).is_some_and(|event| {
        !request.generation_digest.trim().is_empty()
            && event.generation_digest == request.generation_digest
    });
    if open_compaction(session) != Some(request.id) || !matching_generation {
        return Err(CoreError::Plan(
            "matching open compaction and generation required".into(),
        ));
    }
    persist_batch(session, store, |staged| {
        append_end(staged, request, Some("interrupted"))
    })
    .await
}

#[cfg(test)]
mod tests;
