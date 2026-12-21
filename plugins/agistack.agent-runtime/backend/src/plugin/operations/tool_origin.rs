//! A pre-journal tool result can establish ownership only together with the
//! original input receipt and matching provider intent in the same turn.
use super::{Event, OperationBinding, Operations, Store};
use agistack_core::agent::session::{ContentBlock, SessionEventEnvelope};
use agistack_plugin_sdk::native::{journal::ScopedJournal, EventEnvelope};
use serde_json::Value;

fn find_origin<'a>(events: &'a [SessionEventEnvelope], id: &str) -> Option<(&'a str, u64, u32)> {
    let mut current = None;
    let mut input = None;
    let mut pending = std::collections::BTreeMap::new();
    let mut result = None;
    for event in events {
        match &event.payload {
            Event::TurnStart { turn } => {
                current = Some(*turn);
                input = None;
                pending.clear();
            }
            Event::TurnEnd { .. } => current = None,
            Event::UserMessage { message_id, .. } if current.is_some() => {
                input = message_id.strip_prefix("op-").map(|op| (op, event.seq));
            }
            Event::PluginCustom {
                plugin_id,
                event_type,
                payload,
            } if plugin_id == "agistack.agent-runtime"
                && event_type == "tool.dispatch.v1"
                && payload["provider"] == "agistack.orchestration"
                && payload["tool"] == "schedule_create"
                && current.is_some_and(|turn| payload["turn"] == turn) =>
            {
                let call = payload["call_id"].as_str()?;
                if pending.insert(call, payload["step"].as_u64()?).is_some() {
                    return None;
                }
            }
            Event::ToolResult {
                turn,
                step,
                call_id,
                is_error: false,
                error: None,
                content,
                ..
            } if current == Some(*turn)
                && pending.remove(call_id.as_str()) == Some(u64::from(*step)) =>
            {
                let [ContentBlock::Text { text }] = content.as_slice() else {
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(text) else {
                    continue;
                };
                if value["id"] == id && value["active"] == true {
                    if result.is_some() {
                        return None;
                    }
                    let (op, seq) = input?;
                    result = Some((op, seq, *turn));
                }
            }
            _ => (),
        }
    }
    result
}

impl Operations {
    pub(super) async fn schedule_origin(
        &self,
        host: &agistack_plugin_sdk::native::ScopedHostApi,
        env: &EventEnvelope,
        answer: &Value,
        journal: ScopedJournal,
    ) -> Option<bool> {
        if env.source_plugin != "agistack.orchestration" || env.payload["create_if_missing"] == true
        {
            return None;
        }
        let sid = answer["session_id"].as_str()?;
        let id = env.payload["legacy_schedule_id"]
            .as_str()?
            .strip_prefix("sched-")?;
        let id = format!("sched-{}", uuid::Uuid::parse_str(id).ok()?);
        let principal = journal.bound_principal().ok()?;
        if principal.tenant_id != env.tenant_id
            || principal.user_id != env.user_id
            || answer["tenant_id"] != env.tenant_id
        {
            return None;
        }
        let store = Store {
            host: host.clone(),
            principal,
            journal,
            project: self.rt.session_project_id().to_owned(),
        };
        let events = self.rt.load_events_range(sid, 0, None).await.ok()?;
        let (op, seq, turn) = find_origin(&events, &id)?;
        let record = store.lookup(op).await.ok()??;
        let binding = OperationBinding::read(&record, &events);
        let owns_turn = if binding.present {
            binding.owned_turn == Some(turn)
        } else {
            // Only pre-binding history can use a unique user input as proof.
            // A different turn owner or another same-ID input is ambiguous.
            !events.iter().any(|e| match &e.payload {
                Event::PluginCustom {
                    plugin_id,
                    event_type,
                    payload,
                } => {
                    plugin_id == "agistack.agent-runtime"
                        && event_type == "operation.bound.v1"
                        && payload["turn"] == turn
                }
                Event::UserMessage { message_id, .. } => {
                    e.seq >= record.floor
                        && e.seq != seq
                        && Some(message_id) == record.receipt.message_id.as_ref()
                }
                _ => false,
            })
        };
        let header = self.rt.read_session_header(sid).await.ok()??;
        Some(
            header.visibility.is_public()
                && record.session_owner == env.tenant_id
                && header.tenant_id == env.tenant_id
                && record.session_created == header.created_at_ms
                && answer["session_identity"]
                    == format!("{}:{}", store.project, header.created_at_ms)
                && record.receipt.session_id.as_deref() == Some(sid)
                && record.receipt.message_id == Some(format!("op-{op}"))
                && seq >= record.floor
                && owns_turn
                && store.authorized(),
        )
    }
}
