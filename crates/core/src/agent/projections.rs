//! SessionProjectionRegistry: deterministic fold of SessionLog events into
//! UI/client state snapshots (task board, usage, header, subagents, tool cards, inbox)
//! alongside the transient AssistantStreamFrame (ADR-0018).

mod builtin;
mod inbox;
mod types;

#[cfg(test)]
mod checkpoint_tests;
#[cfg(test)]
mod tail_tests;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use crate::agent::session::{SessionEventEnvelope, SessionLog, SessionSeq};
use crate::ports::{CoreError, CoreResult};

use builtin::BuiltinFoldState;

pub use inbox::{
    claim_session_step_batch, enqueue_session_input, fold_session_inbox, SessionInboxSnapshot,
};
pub use types::{
    AssistantStreamFrame, BuiltinProjectionCheckpoint, ProjectionCheckpoint,
    ProjectionCheckpointRow, ProjectionUnit, PtcDispatchProjection, SessionProjectionsSnapshot,
    ToolCardProjection, ToolCardStatus, BUILTIN_PROJECTION_STATE_VERSION,
    PROJECTION_CHECKPOINT_SCHEMA_VERSION,
};

#[derive(Debug, Clone)]
struct UnitCell {
    state_version: u32,
    inherited_event_count: u64,
    next_seq: SessionSeq,
    state: Value,
}

/// Incremental, watermark-cached session projection registry supporting
/// plugin-registered `ProjectionUnit`s and persisted checkpoints (ADR-0018).
#[derive(Default)]
pub struct SessionProjectionRegistry {
    units: BTreeMap<String, Arc<dyn ProjectionUnit>>,
    builtin_cache: BTreeMap<String, BuiltinFoldState>,
    unit_cache: BTreeMap<String, BTreeMap<String, UnitCell>>,
}

impl SessionProjectionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_unit(&mut self, unit: Arc<dyn ProjectionUnit>) -> CoreResult<()> {
        let key = unit.key().trim().to_string();
        if key.is_empty() {
            return Err(CoreError::Plan(
                "projection unit key cannot be empty".into(),
            ));
        }
        if let Some(existing) = self.units.get(&key) {
            if existing.state_version() != unit.state_version() {
                return Err(CoreError::Plan(format!(
                    "projection unit {key} version mismatch: existing={} new={}",
                    existing.state_version(),
                    unit.state_version()
                )));
            }
        }
        self.units.insert(key, unit);
        Ok(())
    }

    /// Refresh the active units without discarding matching fold watermarks.
    pub fn set_units(&mut self, units: impl IntoIterator<Item = Arc<dyn ProjectionUnit>>) {
        self.units = units
            .into_iter()
            .map(|unit| (unit.key().to_owned(), unit))
            .collect();
        for cells in self.unit_cache.values_mut() {
            cells.retain(|key, cell| {
                self.units
                    .get(key)
                    .is_some_and(|unit| unit.state_version() == cell.state_version)
            });
        }
    }

    pub fn unregister_unit(&mut self, key: &str) -> bool {
        self.units.remove(key).is_some()
    }

    pub fn remove_session(&mut self, session_id: &str) {
        self.builtin_cache.remove(session_id);
        self.unit_cache.remove(session_id);
    }

    pub fn summary_keys(&self) -> Vec<String> {
        self.units
            .values()
            .filter(|u| u.include_in_summary())
            .map(|u| u.key().to_string())
            .collect()
    }

    /// Incremental O(new) snapshot folding only events appended since the last
    /// watermark for `session.id()` without flattening `EventJournal` segments.
    pub fn snapshot(&mut self, session: &SessionLog) -> CoreResult<SessionProjectionsSnapshot> {
        let sid = session.id().to_string();
        let session_len = session.next_seq();
        let session_inherited = session.inherited_event_count();

        let builtin_stale = self.builtin_cache.get(&sid).is_some_and(|st| {
            st.next_seq > session_len || st.inherited_event_count != session_inherited
        });
        let unit_stale = self.unit_cache.get(&sid).is_some_and(|cells| {
            cells.values().any(|cell| {
                cell.next_seq > session_len || cell.inherited_event_count != session_inherited
            })
        });
        if builtin_stale || unit_stale {
            self.builtin_cache.remove(&sid);
            self.unit_cache.remove(&sid);
        }

        let state = self.builtin_cache.entry(sid.clone()).or_default();
        state.advance(session)?;

        let mut custom_views = BTreeMap::new();
        let unit_cells = self.unit_cache.entry(sid.clone()).or_default();
        for (key, unit) in &self.units {
            let cell = unit_cells.entry(key.clone()).or_insert_with(|| UnitCell {
                state_version: unit.state_version(),
                inherited_event_count: session_inherited,
                next_seq: 0,
                state: unit.init(session.id(), session_inherited),
            });
            if cell.state_version != unit.state_version()
                || cell.inherited_event_count != session_inherited
                || cell.next_seq > session_len
            {
                *cell = UnitCell {
                    state_version: unit.state_version(),
                    inherited_event_count: session_inherited,
                    next_seq: 0,
                    state: unit.init(session.id(), session_inherited),
                };
            }
            while cell.next_seq < session_len {
                if let Some(ev) = session.event(cell.next_seq) {
                    let prev = std::mem::replace(&mut cell.state, Value::Null);
                    cell.state = unit.apply_event(prev, ev);
                }
                cell.next_seq += 1;
            }
            custom_views.insert(key.clone(), unit.view(&cell.state));
        }

        let state = &self.builtin_cache[&sid];
        Ok(SessionProjectionsSnapshot {
            session_id: sid,
            event_count: session_len as usize,
            active_surface_count: session.surface().nodes().len(),
            current_turn: state.current_turn,
            active_header: state.active_header.clone(),
            active_context: state.active_context.clone(),
            workspace_root: state.workspace_root.clone(),
            total_usage: state.total_usage.clone(),
            team_tasks: state.task_board.visible().cloned().collect(),
            write_scope_warnings: state.task_board.write_scope_warnings(),
            subagent_catalog: state.subagent_catalog.clone(),
            tool_cards: state.cards.clone(),
            pending_inbox_next_turn: state.inbox.next_turn.len(),
            pending_inbox_next_step: state.inbox.next_step.len(),
            interrupted_compaction: state.open_compaction.clone(),
            last_turn_end_reason: state.last_turn_end_reason,
            pending_hitl_calls: state.pending_hitl_calls.clone(),
            custom_views,
        })
    }

    /// Compute the one-below anchor `floor_seq` from the in-memory cache for `session_id`
    /// when both builtin (with known `active_surface_count`) and all registered units
    /// match `inherited_event_count` and current `state_version`. Returns `None` if a
    /// full replay is required.
    pub fn cached_restore_floor(
        &self,
        session_id: &str,
        inherited_event_count: u64,
    ) -> Option<SessionSeq> {
        let builtin = self.builtin_cache.get(session_id)?;
        if builtin.inherited_event_count != inherited_event_count {
            return None;
        }
        builtin.active_surface_count?;
        if builtin.next_seq == 0 {
            return Some(0);
        }
        let mut floor = builtin.next_seq - 1;
        let unit_cells = self.unit_cache.get(session_id);
        for (key, unit) in &self.units {
            let cell = unit_cells.and_then(|m| m.get(key))?;
            if cell.state_version != unit.state_version()
                || cell.inherited_event_count != inherited_event_count
                || cell.next_seq == 0
            {
                return None;
            }
            floor = floor.min(cell.next_seq - 1);
        }
        Some(floor)
    }

    /// Current cached builtin watermark (`next_seq`) for `session_id`, if warm.
    pub fn cached_next_seq(&self, session_id: &str) -> Option<SessionSeq> {
        self.builtin_cache.get(session_id).map(|b| b.next_seq)
    }

    /// Fold strictly the half-open tail slice loaded from
    /// `load_events_range(session_id, floor_seq, None)` onto cached/restored state
    /// without loading prefix events `0..floor_seq`.
    ///
    /// Fails closed with [`CoreError::Checkpoint`] and clears `session_id`'s cache on
    /// any anchor mismatch, truncation, non-contiguous sequence, or fold violation.
    pub fn snapshot_tail(
        &mut self,
        session_id: &str,
        inherited_event_count: u64,
        floor_seq: SessionSeq,
        tail_events: &[SessionEventEnvelope],
    ) -> CoreResult<SessionProjectionsSnapshot> {
        let res =
            self.snapshot_tail_inner(session_id, inherited_event_count, floor_seq, tail_events);
        if res.is_err() {
            self.remove_session(session_id);
        }
        res
    }

    fn snapshot_tail_inner(
        &mut self,
        session_id: &str,
        inherited_event_count: u64,
        floor_seq: SessionSeq,
        tail_events: &[SessionEventEnvelope],
    ) -> CoreResult<SessionProjectionsSnapshot> {
        let (builtin_next, builtin_inherited, builtin_surface) = self
            .builtin_cache
            .get(session_id)
            .map(|b| (b.next_seq, b.inherited_event_count, b.active_surface_count))
            .ok_or_else(|| {
                CoreError::Checkpoint(format!(
                    "no cached builtin projection for session '{session_id}'"
                ))
            })?;
        if builtin_inherited != inherited_event_count {
            return Err(CoreError::Checkpoint(format!(
                "cached inherited_event_count {builtin_inherited} != {inherited_event_count}"
            )));
        }
        if builtin_surface.is_none() {
            return Err(CoreError::Checkpoint(
                "cached builtin projection lacks active_surface_count (legacy checkpoint)".into(),
            ));
        }

        if let Some(first) = tail_events.first() {
            if first.seq != floor_seq {
                return Err(CoreError::Checkpoint(format!(
                    "tail slice starts at seq {} instead of floor_seq {floor_seq}",
                    first.seq
                )));
            }
            let mut expected = floor_seq;
            for ev in tail_events {
                if ev.seq != expected {
                    return Err(CoreError::Checkpoint(format!(
                        "non-contiguous tail slice seq {} (expected {expected})",
                        ev.seq
                    )));
                }
                expected = expected
                    .checked_add(1)
                    .ok_or_else(|| CoreError::Checkpoint("tail slice sequence overflow".into()))?;
            }
        }

        let session_len = tail_events.last().map_or(0, |e| e.seq + 1);
        if builtin_next > 0 {
            if tail_events.is_empty() {
                return Err(CoreError::Checkpoint(format!(
                    "anchor event missing at floor_seq {floor_seq} (possible truncation)"
                )));
            }
            if floor_seq >= builtin_next {
                return Err(CoreError::Checkpoint(format!(
                    "floor_seq {floor_seq} is not below cached builtin next_seq {builtin_next}"
                )));
            }
            if session_len < builtin_next {
                return Err(CoreError::Checkpoint(format!(
                    "tail end {session_len} precedes cached builtin next_seq {builtin_next}"
                )));
            }
        } else if floor_seq != 0 {
            return Err(CoreError::Checkpoint(format!(
                "non-zero floor_seq {floor_seq} for empty cached session"
            )));
        }

        if floor_seq > 0 {
            let unit_cells = self.unit_cache.get(session_id);
            for (key, unit) in &self.units {
                let cell = unit_cells.and_then(|m| m.get(key)).ok_or_else(|| {
                    CoreError::Checkpoint(format!(
                        "missing cached unit '{key}' for floor_seq {floor_seq}"
                    ))
                })?;
                if cell.state_version != unit.state_version()
                    || cell.inherited_event_count != inherited_event_count
                    || cell.next_seq <= floor_seq
                    || cell.next_seq > session_len
                {
                    return Err(CoreError::Checkpoint(format!(
                        "cached unit '{key}' incompatible with tail fold"
                    )));
                }
            }
        }

        let state = self
            .builtin_cache
            .get_mut(session_id)
            .ok_or_else(|| CoreError::Checkpoint("builtin cache vanished".into()))?;
        state.advance_tail(tail_events)?;
        let active_surface_count = state.active_surface_count.ok_or_else(|| {
            CoreError::Checkpoint("missing active_surface_count after tail fold".into())
        })?;

        let mut custom_views = BTreeMap::new();
        let unit_cells = self.unit_cache.entry(session_id.to_string()).or_default();
        for (key, unit) in &self.units {
            let cell = unit_cells.entry(key.clone()).or_insert_with(|| UnitCell {
                state_version: unit.state_version(),
                inherited_event_count,
                next_seq: 0,
                state: unit.init(session_id, inherited_event_count),
            });
            if cell.state_version != unit.state_version()
                || cell.inherited_event_count != inherited_event_count
                || cell.next_seq > session_len
            {
                if floor_seq > 0 {
                    return Err(CoreError::Checkpoint(format!(
                        "cached unit '{key}' state mismatch during tail fold"
                    )));
                }
                *cell = UnitCell {
                    state_version: unit.state_version(),
                    inherited_event_count,
                    next_seq: 0,
                    state: unit.init(session_id, inherited_event_count),
                };
            }
            for ev in tail_events {
                if ev.seq < cell.next_seq {
                    continue;
                }
                let prev = std::mem::replace(&mut cell.state, Value::Null);
                cell.state = unit.apply_event(prev, ev);
                cell.next_seq = ev.seq + 1;
            }
            custom_views.insert(key.clone(), unit.view(&cell.state));
        }

        let state = &self.builtin_cache[session_id];
        Ok(SessionProjectionsSnapshot {
            session_id: session_id.to_string(),
            event_count: state.next_seq as usize,
            active_surface_count,
            current_turn: state.current_turn,
            active_header: state.active_header.clone(),
            active_context: state.active_context.clone(),
            workspace_root: state.workspace_root.clone(),
            total_usage: state.total_usage.clone(),
            team_tasks: state.task_board.visible().cloned().collect(),
            write_scope_warnings: state.task_board.write_scope_warnings(),
            subagent_catalog: state.subagent_catalog.clone(),
            tool_cards: state.cards.clone(),
            pending_inbox_next_turn: state.inbox.next_turn.len(),
            pending_inbox_next_step: state.inbox.next_step.len(),
            interrupted_compaction: state.open_compaction.clone(),
            last_turn_end_reason: state.last_turn_end_reason,
            pending_hitl_calls: state.pending_hitl_calls.clone(),
            custom_views,
        })
    }

    /// Build a [`ProjectionCheckpoint`] directly from in-memory cached state
    /// without requiring a full [`SessionLog`].
    pub fn checkpoint_cached(&self, session_id: &str) -> Option<ProjectionCheckpoint> {
        let builtin_state = self.builtin_cache.get(session_id)?;
        let mut rows = BTreeMap::new();
        if let Some(cells) = self.unit_cache.get(session_id) {
            for (key, cell) in cells {
                if cell.next_seq > 0 {
                    rows.insert(
                        key.clone(),
                        ProjectionCheckpointRow {
                            state_version: cell.state_version,
                            as_of_seq: cell.next_seq - 1,
                            state: cell.state.clone(),
                        },
                    );
                }
            }
        }
        Some(ProjectionCheckpoint {
            schema_version: PROJECTION_CHECKPOINT_SCHEMA_VERSION,
            session_id: session_id.to_string(),
            inherited_event_count: builtin_state.inherited_event_count,
            builtin: Some(builtin_state.to_checkpoint()),
            rows,
        })
    }

    pub fn checkpoint(&mut self, session: &SessionLog) -> CoreResult<ProjectionCheckpoint> {
        let _ = self.snapshot(session)?;
        let sid = session.id();
        let builtin = self
            .builtin_cache
            .get(sid)
            .map(BuiltinFoldState::to_checkpoint);
        let mut rows = BTreeMap::new();
        if let Some(cells) = self.unit_cache.get(sid) {
            for (key, cell) in cells {
                if cell.next_seq > 0 {
                    rows.insert(
                        key.clone(),
                        ProjectionCheckpointRow {
                            state_version: cell.state_version,
                            as_of_seq: cell.next_seq - 1,
                            state: cell.state.clone(),
                        },
                    );
                }
            }
        }
        Ok(ProjectionCheckpoint {
            schema_version: PROJECTION_CHECKPOINT_SCHEMA_VERSION,
            session_id: sid.to_string(),
            inherited_event_count: session.inherited_event_count(),
            builtin,
            rows,
        })
    }

    /// Atomically validate and restore both builtin and custom unit caches from
    /// a persisted [`ProjectionCheckpoint`]. On any validation error, existing
    /// registry caches are left untouched.
    pub fn restore_from_checkpoint(&mut self, checkpoint: &ProjectionCheckpoint) -> CoreResult<()> {
        if checkpoint.session_id.trim().is_empty() {
            return Err(CoreError::Checkpoint(
                "projection checkpoint session_id cannot be empty".into(),
            ));
        }
        if checkpoint.schema_version != PROJECTION_CHECKPOINT_SCHEMA_VERSION {
            return Err(CoreError::Checkpoint(format!(
                "unsupported projection checkpoint schema_version {} (expected {})",
                checkpoint.schema_version, PROJECTION_CHECKPOINT_SCHEMA_VERSION
            )));
        }

        let staged_builtin = match &checkpoint.builtin {
            Some(cp) => Some(BuiltinFoldState::from_checkpoint(
                cp,
                checkpoint.inherited_event_count,
            )?),
            None => None,
        };

        let mut staged_units = BTreeMap::new();
        for (key, row) in &checkpoint.rows {
            if key.trim().is_empty() {
                return Err(CoreError::Checkpoint(
                    "projection checkpoint unit key cannot be empty".into(),
                ));
            }
            let next_seq = row.as_of_seq.checked_add(1).ok_or_else(|| {
                CoreError::Checkpoint(format!(
                    "projection checkpoint row '{key}' as_of_seq overflow"
                ))
            })?;
            if next_seq < checkpoint.inherited_event_count {
                return Err(CoreError::Checkpoint(format!(
                    "projection checkpoint row '{key}' next_seq {next_seq} precedes inherited_event_count {}",
                    checkpoint.inherited_event_count
                )));
            }
            if self
                .units
                .get(key)
                .is_some_and(|unit| unit.state_version() != row.state_version)
            {
                continue;
            }
            staged_units.insert(
                key.clone(),
                UnitCell {
                    state_version: row.state_version,
                    inherited_event_count: checkpoint.inherited_event_count,
                    next_seq,
                    state: row.state.clone(),
                },
            );
        }

        let sid = checkpoint.session_id.clone();
        match staged_builtin {
            Some(state) => {
                self.builtin_cache.insert(sid.clone(), state);
            }
            None => {
                self.builtin_cache.remove(&sid);
            }
        }
        if staged_units.is_empty() {
            self.unit_cache.remove(&sid);
        } else {
            self.unit_cache.insert(sid, staged_units);
        }
        Ok(())
    }

    /// Lowest seq offset required to restore builtin + all registered units from
    /// `checkpoint` using the one-below anchor invariant (DSH `restoreFloor`).
    pub fn restore_floor(&self, checkpoint: &ProjectionCheckpoint) -> SessionSeq {
        if checkpoint.schema_version != PROJECTION_CHECKPOINT_SCHEMA_VERSION {
            return 0;
        }
        let Some(builtin) = &checkpoint.builtin else {
            return 0;
        };
        if builtin.state_version != BUILTIN_PROJECTION_STATE_VERSION || builtin.next_seq == 0 {
            return 0;
        }
        let mut floor = builtin.next_seq - 1;
        for (key, unit) in &self.units {
            match checkpoint.rows.get(key) {
                Some(row) if row.state_version == unit.state_version() => {
                    floor = floor.min(row.as_of_seq);
                }
                _ => return 0,
            }
        }
        floor
    }

    /// Stateless one-shot convenience wrapper over a fresh registry.
    pub fn project(session: &SessionLog) -> CoreResult<SessionProjectionsSnapshot> {
        let mut reg = Self::new();
        reg.snapshot(session)
    }
}
