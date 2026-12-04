//! Stage 1: substitute a bounded view of a logged tool result without
//! destroying its original transcript or changing its tool-call identity.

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
    let index = usize::try_from(request.target_seq)
        .map_err(|_| CoreError::Plan("spill target is not addressable".into()))?;
    let original = session
        .events()
        .get(index)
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
    let Some(ContentBlock::Text { text }) = content.get(request.text_block) else {
        return Err(CoreError::Plan("spill target block is not text".into()));
    };

    let spill_id = format!("tool-{}-{}", request.target_seq, request.text_block);
    let ToolText::Spilled {
        total_bytes,
        head,
        tail,
        omitted_bytes,
        ..
    } = spill_if_needed(spills, session.id(), &spill_id, text, request.inline_bytes).await?
    else {
        return Ok(None);
    };
    let preview = format!("{head}\n… [{omitted_bytes} bytes omitted] …\n{tail}");
    let mut replacement_content = content.clone();
    replacement_content[request.text_block] = ContentBlock::SpillPreview {
        spill_id: spill_id.clone(),
        preview,
        total_lines: text.lines().count(),
        total_bytes,
    };
    let payload = SessionEventPayload::ToolResult {
        turn: *turn,
        step: *step,
        call_id: call_id.clone(),
        is_error: *is_error,
        content: replacement_content,
        error: error.clone(),
        meta: meta.clone(),
    };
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
    Ok(Some(ToolResultSpillReceipt {
        replacement_seq: replaced.seq,
        spill_id,
    }))
}
