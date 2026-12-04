//! Deterministically omit older referenced images from model history.
//! An offload does not delete the original blob, grant access to an attachment,
//! or change the append-only transcript. Hosts opt in after scoping authority.

use std::collections::BTreeSet;

use async_trait::async_trait;

use crate::ports::{CoreError, CoreResult};

use super::session::{
    ContentBlock, SessionEventPayload, SessionLog, SessionPersistencePort, SessionSeq,
};

const MAX_IMAGES_PER_EVENT: usize = 64;

#[async_trait]
pub trait ImageOffloadAuthority: Send + Sync {
    /// The trusted host checks current authorization for the session, generation,
    /// and exact already-attached image reference. No pixel bytes are fetched.
    async fn permits(&self, session_id: &str, generation: &str, media_id: &str)
        -> CoreResult<bool>;
}

pub struct ImageOffloadRequest<'a> {
    pub target_seq: SessionSeq,
    /// Zero-based among image references, not among all content blocks.
    pub image_indexes: &'a [usize],
    pub timestamp_ms: u64,
    pub generation_digest: &'a str,
}

/// Stage 1 projection, with no model call. Nothing is published unless the
/// session event is durably committed, even when the input is already projected
/// into a cached model context. Returns no event for an already-applied change.
pub async fn offload_session_images(
    session: &mut SessionLog,
    journal: &dyn SessionPersistencePort,
    authority: &dyn ImageOffloadAuthority,
    request: ImageOffloadRequest<'_>,
) -> CoreResult<Option<SessionSeq>> {
    let target = request.target_seq;
    if !(1..=MAX_IMAGES_PER_EVENT).contains(&request.image_indexes.len())
        || request.generation_digest.trim().is_empty()
    {
        return Err(CoreError::Plan("invalid image offload request".into()));
    }
    let indexes: BTreeSet<_> = request.image_indexes.iter().copied().collect();
    if indexes.len() != request.image_indexes.len() {
        return Err(CoreError::Plan("duplicate image indexes".into()));
    }
    if !session.surface().nodes().contains(&target) {
        return Err(CoreError::NotFound);
    }
    let source = session.event(target).ok_or(CoreError::NotFound)?;
    let mut wanted = indexes.into_iter().peekable();
    let mut changes = Vec::new();
    let mut image_index = 0;
    for block in source.payload.content_blocks() {
        let ContentBlock::ImageRef {
            media_id,
            mime_type,
            offloaded,
        } = block
        else {
            continue;
        };
        if wanted.peek().copied() == Some(image_index) {
            wanted.next();
            if media_id.trim().is_empty() || !mime_type.starts_with("image/") {
                return Err(CoreError::NotFound);
            }
            if !*offloaded && !session.image_is_offloaded(target, image_index) {
                changes.push((image_index, media_id.as_str()));
            }
        }
        image_index += 1;
    }
    if wanted.peek().is_some() {
        return Err(CoreError::Plan(
            "image index is not present on the target".into(),
        ));
    }
    for (_, media_id) in &changes {
        if !authority
            .permits(session.id(), request.generation_digest, media_id)
            .await
            .unwrap_or(false)
        {
            return Err(CoreError::NotFound);
        }
    }
    if changes.is_empty() {
        return Ok(None);
    }
    let image_indexes = changes.into_iter().map(|(index, _)| index).collect();
    session.seal_event_tail();
    let mut candidate = session.clone();
    let event = candidate.append(
        SessionEventPayload::ImageOffload {
            target_seq: target,
            image_indexes,
        },
        request.timestamp_ms,
        None,
        vec![target],
        request.generation_digest,
        false,
    )?;
    journal
        .append_events(session.id(), std::slice::from_ref(&event))
        .await?;
    *session = candidate;
    Ok(Some(event.seq))
}
