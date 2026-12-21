//! Read-only correlation shared by operation lookup, review and discovery.
//! Keep only result references, never tool arguments or provider messages.
use super::{
    error, review::valid_call_id, Event, OperationBinding, Operations, Record, RuntimeResult,
    Status,
};
use agistack_contracts::recovery::{AgentToolReview, AgentToolReviewItem};
use agistack_core::agent::session::{MessageSource, SessionEventEnvelope};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct Attempts {
    pub unknown: bool,
    pub items: Vec<AgentToolReviewItem>,
}

pub(super) fn candidate(record: &Record) -> bool {
    !record.remote
        && record.cancel_turn.is_none()
        && record.receipt.status != Status::Rejected
        && record
            .receipt
            .message_id
            .as_deref()
            .is_some_and(|m| m.strip_prefix("op-") == Some(record.receipt.operation_id.as_str()))
}

#[derive(Default)]
struct Turn {
    owner: Option<usize>,
    open: BTreeSet<(u32, String)>,
    ended: bool,
}

struct Scan<'a> {
    messages: BTreeMap<&'a str, (usize, &'a Record)>,
    // An explicit binding takes precedence over every user/steer message.
    owners: BTreeMap<u32, Turn>,
    legacy_turn: Option<u32>,
    bindings: Vec<OperationBinding>,
    results: Vec<Attempts>,
}

impl<'a> Scan<'a> {
    fn new(records: &[&'a Record]) -> Self {
        Self {
            messages: records
                .iter()
                .enumerate()
                .filter_map(|(index, &record)| {
                    Some((record.receipt.message_id.as_deref()?, (index, record)))
                })
                .collect(),
            owners: BTreeMap::new(),
            legacy_turn: None,
            bindings: records
                .iter()
                .map(|_| OperationBinding::default())
                .collect(),
            results: records.iter().map(|_| Attempts::default()).collect(),
        }
    }

    fn bind(&mut self, seq: u64, payload: &serde_json::Value) -> Option<usize> {
        let message = payload["message"].as_str()?;
        let &(index, record) = self.messages.get(message)?;
        if seq < record.floor {
            return None;
        }
        let binding = &mut self.bindings[index];
        let reset =
            !binding.present || (!binding.modern && payload.get("operation_attempt").is_some());
        let owned = binding.bind(record, message, payload);
        if reset || binding.ambiguous {
            // Discard inferred ownership, including unfinished calls that may
            // receive late crash-repair results on a different event page.
            self.results[index] = Attempts::default();
            for state in self.owners.values_mut().filter(|t| t.owner == Some(index)) {
                state.owner = None;
            }
        }
        owned.then_some(index)
    }

    fn read(&mut self, e: &SessionEventEnvelope) {
        match &e.payload {
            Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == crate::AGENT_RUNTIME_PLUGIN_ID
                && event_type == "operation.bound.v1" =>
            {
                let owner = self.bind(e.seq, payload);
                let Some(turn) = payload["turn"].as_u64().and_then(|v| u32::try_from(v).ok())
                else {
                    return;
                };
                // Reserve foreign turns too so a later steer cannot claim them.
                self.owners.insert(
                    turn,
                    Turn {
                        owner,
                        ..Default::default()
                    },
                );
            }
            Event::TurnStart { turn } => {
                self.legacy_turn = (!self.owners.contains_key(turn)).then_some(*turn);
            }
            Event::UserMessage {
                message_id,
                source: MessageSource::User,
                ..
            } => {
                // Older turns have no binding. Only the first human message
                // after TurnStart can own a turn, never a continuation.
                if let Some(turn) = self.legacy_turn.take() {
                    if let Some((index, record)) = self.messages.get(message_id.as_str()) {
                        if record.parent.is_none()
                            && e.seq >= record.floor
                            && !self.bindings[*index].present
                        {
                            self.owners.insert(
                                turn,
                                Turn {
                                    owner: Some(*index),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                }
            }
            Event::AssistantMessage {
                turn,
                step,
                tool_calls,
                ..
            } => {
                if let Some(state) = self.owners.get_mut(turn).filter(|s| s.owner.is_some()) {
                    state
                        .open
                        .extend(tool_calls.iter().map(|call| (*step, call.call_id.clone())));
                }
            }
            Event::ToolCall {
                turn,
                step,
                call_id,
                ..
            } => {
                if let Some(state) = self.owners.get_mut(turn).filter(|s| s.owner.is_some()) {
                    state.open.insert((*step, call_id.clone()));
                }
            }
            Event::ToolResult {
                turn,
                step,
                call_id,
                error,
                ..
            } => {
                let Some(state) = self.owners.get_mut(turn) else {
                    return;
                };
                let Some(index) = state.owner else { return };
                // Only an outstanding call can acquire a late crash-repair
                // result. Do not carry ownership into another user's turn.
                let open = state.open.remove(&(*step, call_id.clone()));
                if state.ended {
                    if !open {
                        return;
                    }
                    if state.open.is_empty() {
                        self.owners.remove(turn);
                    }
                }
                let Some(err) = error.as_ref().filter(|e| e.outcome_unknown()) else {
                    return;
                };
                let result = &mut self.results[index];
                result.unknown = true;
                // A denied replay refers to an earlier attempt. It does not
                // create another observation or authorize a new dispatch.
                if err.code != "TOOL_OUTCOME_UNKNOWN" && valid_call_id(call_id) {
                    result.items.push(AgentToolReviewItem {
                        seq: e.seq,
                        turn: *turn,
                        step: *step,
                        summary: AgentToolReview {
                            call_id: call_id.clone(),
                            tracking_stopped: false,
                            outcome: None,
                            evidence_chars: 0,
                        },
                    });
                }
            }
            Event::TurnEnd { turn, .. } => {
                self.legacy_turn = None;
                if let Some(state) = self.owners.get_mut(turn) {
                    if state.open.is_empty() {
                        self.owners.remove(turn);
                    } else {
                        state.ended = true;
                    }
                }
            }
            _ => {}
        }
    }
}

pub(super) fn from_events(record: &Record, rows: &[SessionEventEnvelope]) -> Attempts {
    let mut scan = Scan::new(&[record]);
    for e in rows {
        scan.read(e);
    }
    scan.results.remove(0)
}

impl Operations {
    /// Read each session page once per receipt batch. An upgrade may append
    /// a linked continuation after TurnEnd, even on a later page.
    pub(super) async fn attempts(
        &self,
        store: &super::Store,
        sid: &str,
        records: &[&Record],
    ) -> RuntimeResult<Vec<Attempts>> {
        const BATCH: u64 = 256;
        let mut start = records.iter().map(|r| r.floor).min().unwrap_or_default();
        let mut scan = Scan::new(records);
        loop {
            if !store.authorized() {
                return Err(error("OPERATION_STORAGE"));
            }
            let end = start
                .checked_add(BATCH)
                .ok_or_else(|| error("OPERATION_STORAGE"))?;
            let rows = self
                .rt
                .load_events_range(sid, start, Some(end))
                .await
                .map_err(|_| error("OPERATION_STORAGE"))?;
            for row in &rows {
                scan.read(row);
            }
            if rows.len() < BATCH as usize {
                break;
            }
            start = end;
        }
        Ok(scan.results)
    }
}
