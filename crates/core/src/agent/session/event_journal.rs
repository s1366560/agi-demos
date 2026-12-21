use std::sync::{Arc, OnceLock};

use super::SessionEventEnvelope;

#[derive(Clone, Debug)]
struct Segment {
    start: usize,
    visible: usize,
    events: Arc<Vec<SessionEventEnvelope>>,
}

impl Segment {
    fn slice(&self) -> &[SessionEventEnvelope] {
        &self.events[..self.visible]
    }
}

/// Own a writable tail. Once sealed, a contiguous allocation can be shared
/// by multiple journals, each viewing only its selected prefix of the segment.
#[derive(Debug, Default)]
pub(super) struct EventJournal {
    sealed: Vec<Segment>,
    sealed_len: usize,
    tail: Vec<SessionEventEnvelope>,
    flat: OnceLock<Vec<SessionEventEnvelope>>,
}

impl Clone for EventJournal {
    fn clone(&self) -> Self {
        Self {
            sealed: self.sealed.clone(),
            sealed_len: self.sealed_len,
            tail: self.tail.clone(),
            flat: OnceLock::new(),
        }
    }
}

impl EventJournal {
    pub(super) fn len(&self) -> usize {
        self.sealed_len + self.tail.len()
    }

    pub(super) fn get(&self, index: usize) -> Option<&SessionEventEnvelope> {
        if index >= self.sealed_len {
            return self.tail.get(index - self.sealed_len);
        }
        let next = self
            .sealed
            .partition_point(|segment| segment.start <= index);
        let segment = &self.sealed[next - 1];
        segment.slice().get(index - segment.start)
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &SessionEventEnvelope> + '_ {
        self.sealed
            .iter()
            .flat_map(|segment| segment.slice())
            .chain(self.tail.iter())
    }

    pub(super) fn last(&self) -> Option<&SessionEventEnvelope> {
        self.tail
            .last()
            .or_else(|| self.sealed.last().and_then(|s| s.slice().last()))
    }

    /// Iterate events starting at `start_index` without materializing `flat`.
    pub(super) fn iter_from(
        &self,
        start_index: usize,
    ) -> impl Iterator<Item = &SessionEventEnvelope> + '_ {
        let len = self.len();
        let clamped = start_index.min(len);
        let first_seg = if clamped >= self.sealed_len {
            self.sealed.len()
        } else {
            self.sealed
                .partition_point(|seg| seg.start + seg.visible <= clamped)
        };
        let sealed_iter = self.sealed[first_seg..].iter().flat_map(move |seg| {
            let skip = clamped.saturating_sub(seg.start).min(seg.visible);
            &seg.slice()[skip..]
        });
        let tail_skip = clamped.saturating_sub(self.sealed_len).min(self.tail.len());
        sealed_iter.chain(self.tail[tail_skip..].iter())
    }

    pub(super) fn push(&mut self, event: SessionEventEnvelope) {
        self.flat.take();
        self.tail.push(event);
    }

    pub(super) fn writable_tail(&self) -> &[SessionEventEnvelope] {
        &self.tail
    }

    pub(super) fn seal_tail(&mut self) {
        if self.tail.is_empty() {
            return;
        }
        // Arc wraps the Vec header; moving the Vec does not move its elements.
        let visible = self.tail.len();
        self.sealed.push(Segment {
            start: self.sealed_len,
            visible,
            events: Arc::new(std::mem::take(&mut self.tail)),
        });
        self.sealed_len += visible;
    }

    pub(super) fn shared_prefix(&mut self, length: usize) -> Self {
        assert!(length <= self.len());
        self.seal_tail();
        let sealed = self
            .sealed
            .iter()
            .take_while(|segment| segment.start < length)
            .map(|segment| Segment {
                start: segment.start,
                visible: segment.visible.min(length - segment.start),
                events: Arc::clone(&segment.events),
            })
            .collect();
        Self {
            sealed,
            sealed_len: length,
            ..Self::default()
        }
    }

    /// Contiguous compatibility view for export. A multi-segment journal only
    /// materializes when a caller explicitly requires a slice.
    pub(super) fn as_slice(&self) -> &[SessionEventEnvelope] {
        match self.sealed.as_slice() {
            [] => &self.tail,
            [segment] if self.tail.is_empty() => segment.slice(),
            _ => self.flat.get_or_init(|| self.iter().cloned().collect()),
        }
    }
}
