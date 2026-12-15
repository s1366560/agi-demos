//! Stage 1: substitute a bounded view of a logged tool result without
//! destroying its original transcript or changing its tool-call identity.

use std::collections::BTreeSet;

use super::session::{
    ContentBlock, SessionEventPayload, SessionLog, SessionPersistencePort, SessionSeq, SurfaceOp,
};
use super::spill::{spill_if_needed, SpillStorePort, ToolText};
use crate::ports::{CoreError, CoreResult};

#[derive(Clone, Copy)]
pub struct ToolResultSpillRequest<'a> {
    pub target_seq: SessionSeq,
    pub text_block: usize,
    pub inline_bytes: usize,
    pub timestamp_ms: u64,
    pub generation_digest: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ToolResultSpillReceipt {
    pub replacement_seq: SessionSeq,
    pub spill_id: String,
}

#[derive(Clone, Copy)]
pub struct ToolResultBlocksSpillRequest<'a> {
    pub target_seq: SessionSeq,
    pub text_blocks: &'a [usize],
    pub inline_bytes: usize,
    pub timestamp_ms: u64,
    pub generation_digest: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ToolResultBlocksSpillReceipt {
    pub replacement_seq: SessionSeq,
    pub spilled_blocks: Vec<(usize, String)>,
}

/// Atomically spill multiple oversized text blocks within a single active `ToolResult`
/// event, emitting strictly ONE replacement `ToolResult` event, ONE `SurfaceOp::Replace`,
/// and ONE journal persistence flush.
pub async fn spill_tool_result_blocks(
    session: &mut SessionLog,
    journal: &dyn SessionPersistencePort,
    spills: &dyn SpillStorePort,
    request: ToolResultBlocksSpillRequest<'_>,
) -> CoreResult<Option<ToolResultBlocksSpillReceipt>> {
    if request.generation_digest.trim().is_empty() {
        return Err(CoreError::Plan(
            "spill projection requires a generation".into(),
        ));
    }
    if !session.surface().nodes().contains(&request.target_seq) {
        return Err(CoreError::Plan(
            "spill target is not on the active surface".into(),
        ));
    }
    if request.text_blocks.is_empty() {
        return Ok(None);
    }

    let original = session
        .event(request.target_seq)
        .ok_or_else(|| CoreError::Storage("missing active spill target".into()))?;
    let SessionEventPayload::ToolResult {
        turn,
        step,
        call_id,
        is_error,
        content,
        error,
        meta,
    } = &original.payload
    else {
        return Err(CoreError::Plan("spill target is not a tool result".into()));
    };

    let ordered_blocks: BTreeSet<usize> = request.text_blocks.iter().copied().collect();
    for &block_idx in &ordered_blocks {
        if !matches!(content.get(block_idx), Some(ContentBlock::Text { .. })) {
            return Err(CoreError::Plan("spill target block is not text".into()));
        }
    }

    let mut replacement_content = content.clone();
    let mut spilled_blocks = Vec::new();
    for block_idx in ordered_blocks {
        let Some(ContentBlock::Text { text }) = content.get(block_idx) else {
            return Err(CoreError::Plan("spill target block is not text".into()));
        };
        let spill_id = format!("tool-{}-{}", request.target_seq, block_idx);
        let ToolText::Spilled {
            total_bytes,
            head,
            tail,
            omitted_bytes,
            ..
        } = spill_if_needed(spills, session.id(), &spill_id, text, request.inline_bytes).await?
        else {
            continue;
        };
        let preview = format!("{head}\n… [{omitted_bytes} bytes omitted] …\n{tail}");
        replacement_content[block_idx] = ContentBlock::SpillPreview {
            spill_id: spill_id.clone(),
            preview,
            total_lines: text.lines().count(),
            total_bytes,
        };
        spilled_blocks.push((block_idx, spill_id));
    }

    if spilled_blocks.is_empty() {
        return Ok(None);
    }

    let payload = SessionEventPayload::ToolResult {
        turn: *turn,
        step: *step,
        call_id: call_id.clone(),
        is_error: *is_error,
        content: replacement_content,
        error: error.clone(),
        meta: meta.clone(),
    };
    session.seal_event_tail();
    let mut candidate = session.clone();
    let replaced = candidate.append(
        payload,
        request.timestamp_ms,
        Some(SurfaceOp::Replace {
            start_seq: request.target_seq,
            end_seq: request.target_seq,
            shadowed_seqs: vec![request.target_seq],
        }),
        vec![request.target_seq],
        request.generation_digest,
        false,
    )?;
    journal
        .append_events(session.id(), std::slice::from_ref(&replaced))
        .await?;
    *session = candidate;
    Ok(Some(ToolResultBlocksSpillReceipt {
        replacement_seq: replaced.seq,
        spilled_blocks,
    }))
}

/// Uses already-scoped ports selected by the trusted host. The original
/// transcript remains an immutable audit record. The bounded view is published
/// only after normal storage acknowledgement; reload on a lost acknowledgement.
/// An append rejection can leave an unreferenced private blob; deterministic
/// IDs make retry safe and future host retention may reap unreferenced blobs.
pub async fn spill_tool_result(
    session: &mut SessionLog,
    journal: &dyn SessionPersistencePort,
    spills: &dyn SpillStorePort,
    request: ToolResultSpillRequest<'_>,
) -> CoreResult<Option<ToolResultSpillReceipt>> {
    let blocks = [request.text_block];
    let receipt = spill_tool_result_blocks(
        session,
        journal,
        spills,
        ToolResultBlocksSpillRequest {
            target_seq: request.target_seq,
            text_blocks: &blocks,
            inline_bytes: request.inline_bytes,
            timestamp_ms: request.timestamp_ms,
            generation_digest: request.generation_digest,
        },
    )
    .await?;
    Ok(receipt.and_then(|r| {
        let (_, spill_id) = r.spilled_blocks.into_iter().next()?;
        Some(ToolResultSpillReceipt {
            replacement_seq: r.replacement_seq,
            spill_id,
        })
    }))
}
