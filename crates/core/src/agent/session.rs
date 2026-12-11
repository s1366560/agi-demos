//! Event-sourced append-only Session log and SessionSurface projection (ADR-0013).
//!
//! Model-visible iff logged: every input that reaches a model call must first be
//! appended as an immutable [`SessionEventEnvelope`] with contiguous `seq`.
//! `derive_messages()` projects model history purely from the active surface.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;

pub use crate::agent::session_types::*;
use crate::ports::{CoreError, CoreResult};

mod event_journal;
#[cfg(test)]
mod shared_prefix_tests;
use event_journal::EventJournal;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionSurface {
    nodes: Vec<SessionSeq>,
    replace_generation: u64,
    content_generation: u64,
    offloaded_images: BTreeMap<SessionSeq, BTreeSet<usize>>,
}

impl SessionSurface {
    pub fn nodes(&self) -> &[SessionSeq] {
        &self.nodes
    }

    pub fn replace_generation(&self) -> u64 {
        self.replace_generation
    }

    pub fn content_generation(&self) -> u64 {
        self.content_generation
    }

    fn apply_event(&mut self, event: &SessionEventEnvelope) -> CoreResult<()> {
        match (&event.payload, &event.surface_op) {
            (payload, Some(op)) if payload.is_surface_event() => {
                if matches!(payload, SessionEventPayload::AssistantMessage { .. })
                    && !event.source_event_seqs.is_empty()
                {
                    return Err(CoreError::Storage(
                        "assistant/message cannot cite source_event_seqs".into(),
                    ));
                }
                match op {
                    SurfaceOp::Append => self.nodes.push(event.seq),
                    SurfaceOp::Replace {
                        start_seq,
                        end_seq,
                        shadowed_seqs,
                    } => {
                        let start_idx =
                            self.nodes
                                .iter()
                                .position(|s| s == start_seq)
                                .ok_or_else(|| {
                                    CoreError::Storage(format!(
                                        "replace start_seq {start_seq} not on active surface"
                                    ))
                                })?;
                        let end_idx =
                            self.nodes
                                .iter()
                                .position(|s| s == end_seq)
                                .ok_or_else(|| {
                                    CoreError::Storage(format!(
                                        "replace end_seq {end_seq} not on active surface"
                                    ))
                                })?;
                        if start_idx > end_idx {
                            return Err(CoreError::Storage(
                                "replace start_seq appears after end_seq on surface".into(),
                            ));
                        }
                        let actual_span = &self.nodes[start_idx..=end_idx];
                        if actual_span != shadowed_seqs.as_slice() {
                            return Err(CoreError::Storage(
                                "replace shadowed_seqs must match active surface span".into(),
                            ));
                        }
                        self.nodes.splice(start_idx..=end_idx, [event.seq]);
                        self.replace_generation += 1;
                        self.content_generation += 1;
                    }
                }
            }
            (payload, None) if payload.is_surface_event() => {
                return Err(CoreError::Storage(format!(
                    "surface event at seq {} requires surface_op",
                    event.seq
                )));
            }
            (payload, Some(_)) if !payload.is_surface_event() => {
                return Err(CoreError::Storage(format!(
                    "non-surface event at seq {} cannot carry surface_op",
                    event.seq
                )));
            }
            (
                SessionEventPayload::ImageOffload {
                    target_seq,
                    image_indexes,
                },
                None,
            ) => {
                if !self.nodes.contains(target_seq) {
                    return Err(CoreError::Storage(format!(
                        "image_offload target {target_seq} is not on active surface"
                    )));
                }
                let set = self.offloaded_images.entry(*target_seq).or_default();
                for idx in image_indexes {
                    set.insert(*idx);
                }
                self.content_generation += 1;
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SessionLog {
    id: String,
    events: EventJournal,
    surface: SessionSurface,
    inherited_event_count: u64,
    cached_messages: Vec<DerivedModelMessage>,
    cached_node_len: usize,
    cached_content_generation: u64,
}

impl SessionLog {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            events: EventJournal::default(),
            surface: SessionSurface::default(),
            inherited_event_count: 0,
            cached_messages: Vec::new(),
            cached_node_len: 0,
            cached_content_generation: 0,
        }
    }

    pub fn from_events(
        id: impl Into<String>,
        events: Vec<SessionEventEnvelope>,
        inherited_event_count: u64,
    ) -> CoreResult<Self> {
        let mut session = Self::new(id);
        if inherited_event_count > events.len() as u64 {
            return Err(CoreError::Storage(
                "inherited event count exceeds the session log".into(),
            ));
        }
        session.inherited_event_count = inherited_event_count;
        for (expected_seq, event) in events.into_iter().enumerate() {
            if event.seq != expected_seq as u64 {
                return Err(CoreError::Storage(format!(
                    "non-contiguous session seq: expected {expected_seq}, got {}",
                    event.seq
                )));
            }
            session.apply_event(&event)?;
            session.events.push(event);
        }
        Ok(session)
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    /// Contiguous export view. Core readers should prefer borrowed iteration
    /// or indexed event access, which never flatten shared segments.
    pub fn events(&self) -> &[SessionEventEnvelope] {
        self.events.as_slice()
    }

    pub fn iter_events(&self) -> impl DoubleEndedIterator<Item = &SessionEventEnvelope> + '_ {
        self.events.iter()
    }

    pub fn event(&self, seq: SessionSeq) -> Option<&SessionEventEnvelope> {
        usize::try_from(seq)
            .ok()
            .and_then(|index| self.events.get(index))
    }

    pub(super) fn image_is_offloaded(&self, seq: SessionSeq, image_index: usize) -> bool {
        self.surface
            .offloaded_images
            .get(&seq)
            .is_some_and(|indexes| indexes.contains(&image_index))
    }

    pub(super) fn seal_event_tail(&mut self) {
        self.events.seal_tail();
    }

    pub(super) fn event_tail(&self) -> &[SessionEventEnvelope] {
        self.events.writable_tail()
    }

    pub fn surface(&self) -> &SessionSurface {
        &self.surface
    }

    pub fn inherited_event_count(&self) -> u64 {
        self.inherited_event_count
    }

    pub fn next_seq(&self) -> SessionSeq {
        self.events.len() as u64
    }

    pub fn append(
        &mut self,
        payload: SessionEventPayload,
        timestamp_ms: u64,
        surface_op: Option<SurfaceOp>,
        source_event_seqs: Vec<SessionSeq>,
        generation_digest: impl Into<String>,
        ignorable: bool,
    ) -> CoreResult<SessionEventEnvelope> {
        let seq = self.next_seq();
        let event = SessionEventEnvelope {
            seq,
            timestamp_ms,
            ignorable,
            surface_op,
            source_event_seqs,
            generation_digest: generation_digest.into(),
            payload,
        };
        self.apply_event(&event)?;
        self.events.push(event.clone());
        Ok(event)
    }

    fn apply_event(&mut self, event: &SessionEventEnvelope) -> CoreResult<()> {
        if matches!(
            event.payload,
            SessionEventPayload::Unknown { .. } | SessionEventPayload::FutureWire(_)
        ) && !event.ignorable
        {
            return Err(CoreError::Storage(format!(
                "unrecognized required event at seq {}",
                event.seq
            )));
        }
        if let Some(cited) = event
            .source_event_seqs
            .iter()
            .find(|&&seq| seq >= event.seq)
        {
            return Err(CoreError::Storage(format!(
                "source_event_seq {cited} must precede event seq {}",
                event.seq
            )));
        }
        if let SessionEventPayload::ImageOffload {
            target_seq,
            image_indexes,
        } = &event.payload
        {
            let image_count = self.event(*target_seq).map_or(0, |source| {
                source
                    .payload
                    .content_blocks()
                    .iter()
                    .filter(|block| matches!(block, ContentBlock::ImageRef { .. }))
                    .count()
            });
            if image_indexes.is_empty() || image_indexes.iter().any(|&index| index >= image_count) {
                return Err(CoreError::Storage(
                    "image offload has invalid image indexes".into(),
                ));
            }
        }
        self.surface.apply_event(event)
    }

    pub fn derive_messages(&mut self) -> Vec<DerivedModelMessage> {
        let gen = self.surface.content_generation();
        if self.cached_content_generation != gen {
            self.cached_messages.clear();
            self.cached_node_len = 0;
            self.cached_content_generation = gen;
        }
        let nodes = self.surface.nodes();
        if self.cached_node_len < nodes.len() {
            for &seq in &nodes[self.cached_node_len..] {
                if let Some(msg) = self.project_node(seq) {
                    self.cached_messages.push(msg);
                }
            }
            self.cached_node_len = nodes.len();
        }
        self.cached_messages.clone()
    }

    fn project_node(&self, seq: SessionSeq) -> Option<DerivedModelMessage> {
        let event = self.event(seq)?;
        let offloaded = self.surface.offloaded_images.get(&seq);
        let apply_offload = |blocks: &[ContentBlock]| -> Vec<ContentBlock> {
            let mut img_idx = 0usize;
            blocks
                .iter()
                .map(|b| match b {
                    ContentBlock::ImageRef {
                        offloaded: stored, ..
                    } => {
                        let omitted =
                            *stored || offloaded.is_some_and(|set| set.contains(&img_idx));
                        img_idx += 1;
                        if omitted {
                            // Do not hand the provider a resolvable media ID or URL.
                            ContentBlock::Text {
                                text: "[Earlier image omitted]".into(),
                            }
                        } else {
                            b.clone()
                        }
                    }
                    other => other.clone(),
                })
                .collect()
        };

        match &event.payload {
            SessionEventPayload::SystemMessage { content, .. } => {
                if content.is_empty() {
                    None
                } else {
                    Some(DerivedModelMessage {
                        seq,
                        role: DerivedRole::System,
                        content: apply_offload(content),
                        tool_calls: Vec::new(),
                        call_id: None,
                        is_error: false,
                    })
                }
            }
            SessionEventPayload::UserMessage { content, .. } => Some(DerivedModelMessage {
                seq,
                role: DerivedRole::User,
                content: apply_offload(content),
                tool_calls: Vec::new(),
                call_id: None,
                is_error: false,
            }),
            SessionEventPayload::AssistantMessage {
                content,
                tool_calls,
                ..
            } => {
                if content.is_empty() && tool_calls.is_empty() {
                    None
                } else {
                    Some(DerivedModelMessage {
                        seq,
                        role: DerivedRole::Assistant,
                        content: apply_offload(content),
                        tool_calls: tool_calls.clone(),
                        call_id: None,
                        is_error: false,
                    })
                }
            }
            SessionEventPayload::ToolResult {
                call_id,
                is_error,
                content,
                ..
            } => Some(DerivedModelMessage {
                seq,
                role: DerivedRole::Tool,
                content: apply_offload(content),
                tool_calls: Vec::new(),
                call_id: Some(call_id.clone()),
                is_error: *is_error,
            }),
            _ => None,
        }
    }

    pub fn transcript_events(&self) -> Vec<&SessionEventEnvelope> {
        self.events
            .iter()
            .filter(|e| matches!(e.surface_op, Some(SurfaceOp::Append)))
            .collect()
    }

    pub fn fold_request_header(&self) -> Option<&EpochHeader> {
        self.events.iter().rev().find_map(|e| match &e.payload {
            SessionEventPayload::RequestHeader { header, .. } => Some(header),
            _ => None,
        })
    }

    pub fn is_in_open_turn(&self) -> bool {
        turn_is_open(self.events.iter())
    }

    /// Share immutable event allocations with the child. Fork copies segment
    /// descriptors and rebuilds the child's surface, not any event payload.
    pub fn fork(
        &mut self,
        child_id: impl Into<String>,
        boundary_seq: Option<SessionSeq>,
        timestamp_ms: u64,
    ) -> CoreResult<Self> {
        let end = boundary_seq
            .or_else(|| self.next_seq().checked_sub(1))
            .ok_or_else(|| CoreError::Storage("cannot fork an empty session".into()))?;
        if end >= self.next_seq() {
            return Err(CoreError::Storage(format!(
                "fork boundary {end} out of bounds"
            )));
        }
        let inherited = end + 1;
        let prefix = || self.events.iter().take(inherited as usize);
        if turn_is_open(prefix()) {
            return Err(CoreError::Storage(
                "cannot fork inside an open turn boundary".into(),
            ));
        }
        let mut child = Self::new(child_id);
        for event in prefix() {
            child.surface.apply_event(event)?;
        }
        child.events = self.events.shared_prefix(inherited as usize);
        child.inherited_event_count = inherited;
        child.append(
            SessionEventPayload::SessionEndSeed { inherited: true },
            timestamp_ms,
            None,
            Vec::new(),
            "",
            false,
        )?;
        Ok(child)
    }
}

fn turn_is_open<'a>(events: impl Iterator<Item = &'a SessionEventEnvelope>) -> bool {
    let mut open = false;
    for event in events {
        match event.payload {
            SessionEventPayload::TurnStart { .. } => open = true,
            SessionEventPayload::TurnEnd { .. } | SessionEventPayload::SessionEndSeed { .. } => {
                open = false
            }
            _ => {}
        }
    }
    open
}

fn normalize_tenant(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        DEFAULT_TENANT_ID
    } else {
        trimmed
    }
}

#[async_trait]
pub trait SessionPersistencePort: Send + Sync {
    /// Append a contiguous batch at the current tail, or persist none of it.
    /// Implementations must serialize conflicting writes within the same session.
    async fn append_events(
        &self,
        session_id: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()>;

    /// Append with an explicit optimistic `expected_next_seq` check.
    async fn append_events_checked(
        &self,
        session_id: &str,
        expected_next_seq: SessionSeq,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        if let Some(first) = events.first() {
            if first.seq != expected_next_seq {
                return Err(CoreError::Storage(format!(
                    "expected next seq {expected_next_seq} for session {session_id}, got {}",
                    first.seq
                )));
            }
        }
        self.append_events(session_id, events).await
    }

    /// Atomically verify that `session_id` exists and is owned by `expected_tenant`
    /// before appending `events`. Fails closed on deleted or reassigned sessions
    /// without ever fabricating a `'default'` header.
    async fn append_events_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        events: &[SessionEventEnvelope],
    ) -> CoreResult<()> {
        let target = normalize_tenant(expected_tenant);
        let Some(header) = self.read_header(session_id).await? else {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' no longer exists"
            )));
        };
        if normalize_tenant(&header.tenant_id) != target {
            return Err(CoreError::Storage(format!(
                "session '{session_id}' tenant ownership changed"
            )));
        }
        self.append_events(session_id, events).await
    }

    async fn load_events(&self, session_id: &str) -> CoreResult<Vec<SessionEventEnvelope>>;

    /// Load a half-open slice `[start_seq, end_seq_exclusive)` for checkpointed resume.
    async fn load_events_range(
        &self,
        session_id: &str,
        start_seq: SessionSeq,
        end_seq_exclusive: Option<SessionSeq>,
    ) -> CoreResult<Vec<SessionEventEnvelope>> {
        let all = self.load_events(session_id).await?;
        Ok(all
            .into_iter()
            .filter(|ev| ev.seq >= start_seq && end_seq_exclusive.is_none_or(|end| ev.seq < end))
            .collect())
    }

    async fn read_header(&self, _session_id: &str) -> CoreResult<Option<SessionHeader>> {
        Ok(None)
    }

    async fn write_header(&self, _header: &SessionHeader) -> CoreResult<()> {
        Ok(())
    }

    /// Atomically insert a session header only when `header.session_id` does not
    /// already exist. Returns `Ok(true)` if inserted, or `Ok(false)` without
    /// modifying the existing row.
    async fn create_header_if_absent(&self, header: &SessionHeader) -> CoreResult<bool> {
        if self.read_header(&header.session_id).await?.is_some() {
            return Ok(false);
        }
        self.write_header(header).await?;
        Ok(true)
    }

    /// Perform an O(1) zero-copy segment fork when supported by the backend.
    /// Returns `Ok(true)` if the backend created the child session directly,
    /// or `Ok(false)` so callers fall back to generic event append.
    async fn fork_session_zero_copy(
        &self,
        _parent_id: &str,
        _child_id: &str,
        _inherited_event_count: u64,
        _now_ms: u64,
    ) -> CoreResult<bool> {
        Ok(false)
    }

    /// Atomically verify `parent_session_id` exists and is owned by
    /// `expected_tenant` before creating `child_session_id` via zero-copy
    /// segment sharing. Fails closed on deleted or cross-tenant reclaimed
    /// parents with zero rows written.
    async fn fork_session_zero_copy_for_tenant(
        &self,
        parent_session_id: &str,
        expected_tenant: &str,
        child_session_id: &str,
        inherited_event_count: u64,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let target = normalize_tenant(expected_tenant);
        let Some(header) = self.read_header(parent_session_id).await? else {
            return Err(CoreError::Storage(format!(
                "session '{parent_session_id}' no longer exists"
            )));
        };
        if normalize_tenant(&header.tenant_id) != target {
            return Err(CoreError::Storage(format!(
                "session '{parent_session_id}' tenant ownership changed"
            )));
        }
        self.fork_session_zero_copy(
            parent_session_id,
            child_session_id,
            inherited_event_count,
            now_ms,
        )
        .await
    }

    async fn list_session_ids(&self) -> CoreResult<Vec<String>>;

    /// Optional full-text search across sessions returning `(session_id, seq, snippet)`.
    async fn search_sessions(
        &self,
        _query: &str,
        _limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        Ok(Vec::new())
    }

    /// Full-text search restricted to sessions owned by `tenant_id`.
    async fn search_sessions_for_tenant(
        &self,
        query: &str,
        tenant_id: &str,
        limit: usize,
    ) -> CoreResult<Vec<(String, u64, String)>> {
        let target_tenant = normalize_tenant(tenant_id);
        let hits = self
            .search_sessions(query, limit.saturating_mul(4).max(limit))
            .await?;
        let mut out = Vec::with_capacity(limit);
        for (sid, seq, snippet) in hits {
            if let Some(h) = self.read_header(&sid).await? {
                if normalize_tenant(&h.tenant_id) == target_tenant {
                    out.push((sid, seq, snippet));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }

    /// Rename a session's display title in its persisted header.
    async fn rename_session(
        &self,
        _session_id: &str,
        _title: &str,
        _now_ms: u64,
    ) -> CoreResult<bool> {
        Ok(false)
    }

    /// Atomically rename `session_id` only when currently owned by `expected_tenant`.
    async fn rename_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        title: &str,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let target = normalize_tenant(expected_tenant);
        let Some(header) = self.read_header(session_id).await? else {
            return Ok(false);
        };
        if normalize_tenant(&header.tenant_id) != target {
            return Ok(false);
        }
        self.rename_session(session_id, title, now_ms).await
    }

    /// Update mutable session metadata (`title`, `workspace_root`, `pinned`, `archived`).
    async fn update_session_meta(
        &self,
        _session_id: &str,
        _update: &SessionMetaUpdate,
        _now_ms: u64,
    ) -> CoreResult<bool> {
        Ok(false)
    }

    /// Atomically update mutable metadata on `session_id` only when currently
    /// owned by `expected_tenant`. Never resurrects a deleted session header.
    async fn update_session_meta_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
        update: &SessionMetaUpdate,
        now_ms: u64,
    ) -> CoreResult<bool> {
        let target = normalize_tenant(expected_tenant);
        let Some(header) = self.read_header(session_id).await? else {
            return Ok(false);
        };
        if normalize_tenant(&header.tenant_id) != target {
            return Ok(false);
        }
        self.update_session_meta(session_id, update, now_ms).await
    }

    /// Delete a session and its associated metadata/index rows.
    async fn delete_session(&self, _session_id: &str) -> CoreResult<bool> {
        Ok(false)
    }

    /// Atomically delete `session_id` only when currently owned by `expected_tenant`.
    async fn delete_session_for_tenant(
        &self,
        session_id: &str,
        expected_tenant: &str,
    ) -> CoreResult<bool> {
        let target = normalize_tenant(expected_tenant);
        let Some(header) = self.read_header(session_id).await? else {
            return Ok(false);
        };
        if normalize_tenant(&header.tenant_id) != target {
            return Ok(false);
        }
        self.delete_session(session_id).await
    }

    /// Return ordered session headers (falls back to `list_session_ids` + `read_header`).
    async fn list_session_headers(&self) -> CoreResult<Vec<SessionHeader>> {
        let ids = self.list_session_ids().await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(h) = self.read_header(&id).await? {
                out.push(h);
            } else {
                out.push(SessionHeader {
                    session_id: id,
                    tenant_id: DEFAULT_TENANT_ID.to_string(),
                    format_version: 3,
                    parent_session_id: None,
                    inherited_event_count: 0,
                    agent_preset: None,
                    title: None,
                    workspace_root: None,
                    pinned: false,
                    archived: false,
                    created_at_ms: 0,
                    updated_at_ms: 0,
                });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text { text: s.into() }]
    }

    #[test]
    fn surface_append_replace_and_transcript_preserve_history() {
        let mut log = SessionLog::new("s-1");
        let e0 = log
            .append(
                SessionEventPayload::TurnStart { turn: 1 },
                1,
                None,
                vec![],
                "g1",
                false,
            )
            .unwrap();
        let e1 = log
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "m1".into(),
                    content: text("hello"),
                    source: MessageSource::User,
                },
                2,
                Some(SurfaceOp::Append),
                vec![],
                "g1",
                false,
            )
            .unwrap();
        let e2 = log
            .append(
                SessionEventPayload::AssistantMessage {
                    turn: 1,
                    step: 1,
                    content: text("hi there"),
                    tool_calls: vec![],
                    stream: vec![CompactStreamFrame::TextDelta {
                        text: "hi there".into(),
                    }],
                    usage: Some(TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 5,
                        cached_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    interrupted: false,
                },
                3,
                Some(SurfaceOp::Append),
                vec![],
                "g1",
                false,
            )
            .unwrap();
        log.append(
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Completed,
            },
            4,
            None,
            vec![],
            "g1",
            false,
        )
        .unwrap();

        assert_eq!(e0.seq, 0);
        assert_eq!(log.derive_messages().len(), 2);

        // Replace e1..=e2 with compaction summary while transcript retains original appends.
        log.append(
            SessionEventPayload::UserMessage {
                message_id: "cmp-1".into(),
                content: text("summary"),
                source: MessageSource::CompactionCheckpoint {
                    compaction_id: "c1".into(),
                },
            },
            5,
            Some(SurfaceOp::Replace {
                start_seq: e1.seq,
                end_seq: e2.seq,
                shadowed_seqs: vec![e1.seq, e2.seq],
            }),
            vec![e1.seq, e2.seq],
            "g1",
            false,
        )
        .unwrap();

        let derived = log.derive_messages();
        assert_eq!(derived.len(), 1);
        assert_eq!(derived[0].content, text("summary"));
        assert_eq!(log.transcript_events().len(), 2);
        assert_eq!(log.surface().replace_generation(), 1);

        // Verify replay from serialized events, not the live projection cache.
        let persisted = serde_json::to_vec(log.events()).unwrap();
        let events = serde_json::from_slice(&persisted).unwrap();
        let mut restored = SessionLog::from_events("restored", events, 0).unwrap();
        assert_eq!(restored.derive_messages(), derived);
        assert_eq!(restored.transcript_events(), log.transcript_events());
        assert_eq!(restored.surface(), log.surface());
    }

    #[test]
    fn shared_session_append_replay_fixture() {
        use serde_json::{json, Value};

        #[derive(serde::Deserialize)]
        struct Row {
            event_id: String,
            event_time_us: u64,
            event_counter: u64,
            rust_seq: u64,
            rust_payload: SessionEventPayload,
            surface_op: SurfaceOp,
        }

        #[derive(serde::Deserialize)]
        struct Fixture {
            events: Vec<Row>,
            expected_messages: Vec<Value>,
            resume_after_event_id: String,
        }

        let mut fixture: Fixture =
            serde_json::from_str(include_str!("session_append_replay_v1.json")).unwrap();
        fixture
            .events
            .sort_by_key(|row| (row.event_time_us, row.event_counter));
        let mut resume_after = None;
        let mut events = Vec::new();
        for (position, row) in fixture.events.into_iter().enumerate() {
            assert_eq!(position as u64, row.rust_seq);
            if row.event_id == fixture.resume_after_event_id {
                resume_after = Some(row.rust_seq);
            }
            events.push(SessionEventEnvelope {
                seq: row.rust_seq,
                timestamp_ms: row.event_time_us / 1000,
                ignorable: false,
                surface_op: Some(row.surface_op),
                source_event_seqs: vec![],
                generation_digest: "test-generation".into(),
                payload: row.rust_payload,
            });
        }
        let mut log = SessionLog::from_events("fixture", events, 0).unwrap();
        let messages = log.derive_messages();
        let normalized: Vec<_> =
            messages
                .iter()
                .map(|message| {
                    let content: String = message
                        .content
                        .iter()
                        .map(|block| match block {
                            ContentBlock::Text { text } => text.as_str(),
                            _ => panic!("append-only parity fixture expects plain text"),
                        })
                        .collect();
                    let mut normalized = json!({"role": message.role, "content": content});
                    if let Some(id) = &message.call_id {
                        normalized["tool_call_id"] = json!(id);
                    }
                    if !message.tool_calls.is_empty() {
                        normalized["tool_calls"] =
                            json!(message.tool_calls.iter().map(|call| json!({
                        "id": call.call_id,
                        "type": "function",
                        "function": {"name": call.name, "arguments": call.raw_arguments},
                    })).collect::<Vec<_>>());
                    }
                    normalized
                })
                .collect();
        assert_eq!(normalized, fixture.expected_messages);
        let resume_after = resume_after.expect("fixture resume UUID must map to its sequence");
        let suffix: Vec<_> = messages
            .iter()
            .zip(&normalized)
            .filter_map(|(message, normalized)| (message.seq > resume_after).then_some(normalized))
            .collect();
        assert_eq!(
            suffix,
            fixture.expected_messages[resume_after as usize + 1..]
                .iter()
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn from_events_rejects_unrecognized_non_ignorable_event() {
        let bad = SessionEventEnvelope {
            seq: 0,
            timestamp_ms: 1,
            ignorable: false,
            surface_op: None,
            source_event_seqs: vec![],
            generation_digest: "".into(),
            payload: SessionEventPayload::Unknown {
                event_type: "future/required".into(),
                raw: serde_json::json!({}),
            },
        };
        assert!(SessionLog::from_events("s", vec![bad], 0).is_err());

        let ok = SessionEventEnvelope {
            seq: 0,
            timestamp_ms: 1,
            ignorable: true,
            surface_op: None,
            source_event_seqs: vec![],
            generation_digest: "".into(),
            payload: SessionEventPayload::Unknown {
                event_type: "future/info".into(),
                raw: serde_json::json!({}),
            },
        };
        assert!(SessionLog::from_events("s", vec![ok], 0).is_ok());
    }

    #[test]
    fn append_and_replay_enforce_identical_source_order() {
        let mut log = SessionLog::new("s");
        let payload = SessionEventPayload::TurnStart { turn: 1 };
        assert!(log
            .append(payload.clone(), 0, None, vec![0], "", false)
            .is_err());
        assert_eq!(log.next_seq(), 0);
        let mut event = log.append(payload, 0, None, vec![], "", false).unwrap();
        assert!(SessionLog::from_events("s", vec![event.clone()], 2).is_err());
        event.source_event_seqs.push(0);
        assert!(SessionLog::from_events("s", vec![event], 0).is_err());
    }

    #[test]
    fn fork_enforces_closed_turn_and_preserves_prefix() {
        let mut parent = SessionLog::new("p1");
        parent
            .append(
                SessionEventPayload::TurnStart { turn: 1 },
                1,
                None,
                vec![],
                "",
                false,
            )
            .unwrap();
        parent
            .append(
                SessionEventPayload::UserMessage {
                    message_id: "m1".into(),
                    content: text("q"),
                    source: MessageSource::User,
                },
                2,
                Some(SurfaceOp::Append),
                vec![],
                "",
                false,
            )
            .unwrap();
        assert!(parent.fork("c1", None, 3).is_err());

        let end = parent
            .append(
                SessionEventPayload::TurnEnd {
                    turn: 1,
                    reason: TurnEndReason::Completed,
                },
                3,
                None,
                vec![],
                "",
                false,
            )
            .unwrap();
        let mut child = parent.fork("c1", Some(end.seq), 4).unwrap();
        assert_eq!(child.inherited_event_count(), 3);
        assert_eq!(child.derive_messages().len(), 1);
    }
}
