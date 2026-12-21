//! Child pauses use a separate durable notice and never masquerade as
//! SubagentSettled. Only the directly owning parent may end a paused child.
use super::*;
use crate::runtime::{HarnessEvent, SessionSlot, SupervisionPause};
use serde_json::json;
use std::collections::BTreeMap;

const PREFIX: &str = "sub-pause-v1:";
const PRODUCER: &str = "runtime-subagent";
const RUNTIME: &str = "agistack.agent-runtime";
const ENDED: &str = "subagent.ended.v1";

pub(super) async fn reason(runtime: &HarnessRuntime, child: &str) -> &'static str {
    let log = runtime.load_session(child).await;
    match log.ok().and_then(|log| SupervisionPause::read(&log, child)) {
        Some(pause) if pause.unavailable => "SUPERVISOR_UNAVAILABLE",
        Some(_) => "LOOP_PAUSED",
        None => "awaiting_human",
    }
}

pub(super) fn notice(
    runtime: &HarnessRuntime,
    parent: &str,
    tenant: &str,
    ev: &SubagentSettledEvent,
) -> Option<QueuedInput> {
    let mut summary = runtime
        .list_subagents_for_tenant(parent, Some(tenant))
        .into_iter()
        .find(|record| {
            record.child_session_id == ev.child_session_id
                && record.parent_session_id == parent
                && record.status == SubagentStatus::AwaitingHuman
        })?;
    summary.summary = None;
    Some(QueuedInput {
        message_id: format!("{PREFIX}{}", serde_json::to_string(&summary).ok()?),
        content: vec![ContentBlock::Text {
            text: ev.tool_result().to_string(),
        }],
        source: MessageSource::Injected {
            producer: PRODUCER.into(),
        },
    })
}

pub(super) fn parse(input: &QueuedInput, parent: &str) -> Option<SubagentRecordSummary> {
    if !matches!(&input.source,MessageSource::Injected{producer} if producer==PRODUCER) {
        return None;
    }
    let record: SubagentRecordSummary =
        serde_json::from_str(input.message_id.strip_prefix(PREFIX)?).ok()?;
    (record.parent_session_id == parent
        && record.status == SubagentStatus::AwaitingHuman
        && record
            .stop_reason
            .as_deref()
            .is_some_and(SubagentSettledEvent::is_pause))
    .then_some(record)
}

pub(super) fn waiting(record: SubagentRecordSummary) -> SubagentSettledEvent {
    SubagentSettledEvent {
        path: record.path,
        child_session_id: record.child_session_id,
        parent_path: record.parent_path,
        stop_reason: record
            .stop_reason
            .unwrap_or_else(|| "awaiting_human".into()),
        failed: false,
        summary: String::new(),
    }
}

fn stale() -> CoreError {
    CoreError::Plan("subagent pause no longer current".into())
}

fn bound_to_parent(log: &SessionLog, parent: &str) -> bool {
    log.iter_events()
        .skip(log.inherited_event_count() as usize)
        .any(|e| {
            matches!(
                &e.payload,
                SessionEventPayload::UserMessage {
                    message_id,
                    source: MessageSource::AgentMessage { sender_session_id },
                    ..
                } if message_id == log.id() && sender_session_id == parent
            )
        })
}

fn mark_ended(receipt: &mut SubagentSettledEvent) {
    receipt.stop_reason = "aborted".into();
    receipt.summary = "Child task ended while awaiting review.".into();
    receipt.failed = true;
}

impl HarnessRuntime {
    // Check the child's authoritative end marker against both immutable
    // session incarnations and the actual pause immediately preceding it.
    // No attempt to continue the child or to impersonate the end user.
    async fn verified_child_end(
        &self,
        parent: &str,
        child: &str,
        tenant: Option<&str>,
    ) -> CoreResult<Option<String>> {
        let Some(owner) = self.persistence.read_header(parent).await? else {
            return Ok(None);
        };
        if tenant.is_some_and(|t| normalize_tenant_id(t) != owner.tenant_id) {
            return Err(stale());
        }
        let tenant = &owner.tenant_id;
        let Some(header) = self.persistence.read_header(child).await? else {
            return Ok(None);
        };
        if header.tenant_id != *tenant || header.parent_session_id.as_deref() != Some(parent) {
            return Err(stale());
        }
        let mut events = self.persistence.load_events(child).await?;
        let Some(SessionEventPayload::PluginCustom {
            plugin_id,
            event_type,
            payload,
        }) = events.pop().map(|e| e.payload)
        else {
            return Ok(None);
        };
        if plugin_id != RUNTIME || event_type != ENDED {
            return Ok(None);
        }
        let prior = SessionLog::from_events(child, events, header.inherited_event_count)?;
        let pause = SupervisionPause::read(&prior, child).ok_or_else(stale)?;
        if payload["parent"] != parent
            || payload["operation_id"] != child
            || payload["reason"] != "aborted"
            || payload["parent_created_at_ms"] != owner.created_at_ms
            || payload["child_created_at_ms"] != header.created_at_ms
            || payload["turn"] != pause.turn
            || payload["step"] != pause.step
            || !bound_to_parent(&prior, parent)
            || self
                .verify_session_tenant(parent, tenant)
                .await?
                .created_at_ms
                != owner.created_at_ms
            || self
                .verify_session_tenant(child, tenant)
                .await?
                .created_at_ms
                != header.created_at_ms
        {
            return Err(stale());
        }
        Ok(Some(owner.tenant_id))
    }

    pub(super) async fn reconcile_child_end(
        &self,
        parent: &str,
        tenant: Option<&str>,
        receipt: &mut SubagentSettledEvent,
    ) -> CoreResult<()> {
        if !matches!(
            receipt.stop_reason.as_str(),
            "SUPERVISOR_UNAVAILABLE" | "LOOP_PAUSED"
        ) {
            return Ok(());
        }
        let Some(tenant) = self
            .verified_child_end(parent, &receipt.child_session_id, tenant)
            .await?
        else {
            return Ok(());
        };
        let log = self.parent_history(parent, Some(&tenant)).await?;
        let current = recovery::settlement(&log, &receipt.child_session_id)?.ok_or_else(stale)?;
        let waiting = current == *receipt;
        mark_ended(receipt);
        if waiting {
            // Use the same deterministic receipt id as normal delivery. A
            // recovery query must never wake the parent into a fresh turn.
            deliver_parent_receipt_with_wakeup(self, parent, Some(&tenant), receipt, false).await;
        } else if current != *receipt {
            return Err(stale());
        }
        Ok(())
    }

    /// List live children plus durable pauses after eviction or process restart.
    pub async fn list_subagents_with_pauses(
        &self,
        parent: &str,
        tenant: Option<&str>,
    ) -> CoreResult<Vec<SubagentRecordSummary>> {
        let result = self.scoped_children(parent, tenant).await;
        // LIST hides a deleted or reclaimed parent. Confirm the ownership
        // change so an unrelated storage failure never looks like an empty list.
        if let (Err(_), Some(expected)) = (&result, tenant) {
            let owner = self.persistence.read_header(parent).await?;
            if owner
                .is_none_or(|h| normalize_tenant_id(&h.tenant_id) != normalize_tenant_id(expected))
            {
                return Ok(Vec::new());
            }
        }
        result
    }

    async fn scoped_children(
        &self,
        parent: &str,
        tenant: Option<&str>,
    ) -> CoreResult<Vec<SubagentRecordSummary>> {
        let mut live = self.list_subagents_for_tenant(parent, tenant);
        let log = self.parent_history(parent, tenant).await?;
        let mut stored = BTreeMap::new();
        for event in log.iter_events().skip(log.inherited_event_count() as usize) {
            if let SessionEventPayload::InboxSpliced { inserted, .. } = &event.payload {
                for input in inserted {
                    if let Some(summary) = parse(input, parent) {
                        stored.insert(summary.child_session_id.clone(), summary);
                    } else if let MessageSource::SubagentSettled {
                        sender_session_id,
                        stop_reason,
                        summary,
                    } = &input.source
                    {
                        if stop_reason == "aborted" {
                            if let Some(record) = stored.get_mut(sender_session_id) {
                                record.stop_reason = Some(stop_reason.clone());
                                record.summary = Some(summary.clone());
                                record.status = SubagentStatus::Failed;
                            }
                        } else {
                            stored.remove(sender_session_id);
                        }
                    }
                }
            }
        }
        for mut summary in stored.into_values() {
            if !live
                .iter()
                .any(|r| r.child_session_id == summary.child_session_id)
            {
                if summary.status == SubagentStatus::AwaitingHuman
                    && summary.mode != SubagentMode::External
                {
                    let mut receipt = waiting(summary.clone());
                    self.reconcile_child_end(parent, tenant, &mut receipt)
                        .await?;
                    if receipt.failed {
                        summary.status = SubagentStatus::Failed;
                        summary.stop_reason = Some(receipt.stop_reason);
                        summary.summary = Some(receipt.summary);
                    }
                }
                live.push(summary);
            }
        }
        Ok(live)
    }

    pub(in crate::runtime) async fn end_paused_subagent(
        &self,
        parent: &str,
        target: &str,
        tenant: Option<&str>,
    ) -> CoreResult<Option<String>> {
        // Cancellation must propagate stale ownership as an authorization error.
        let mut records = self
            .scoped_children(parent, tenant)
            .await?
            .into_iter()
            .filter(|r| r.path == target || r.child_session_id == target);
        let Some(record) = records.next() else {
            return Ok(None);
        };
        if records.next().is_some() {
            return Err(stale());
        }
        if record.status == SubagentStatus::Failed
            && record.stop_reason.as_deref() == Some("aborted")
            && record.child_session_id == target
            && record.parent_session_id == parent
            && record.mode != SubagentMode::External
            && self
                .verified_child_end(parent, target, tenant)
                .await?
                .is_some()
        {
            return Ok(Some(record.child_session_id));
        }
        if record.status != SubagentStatus::AwaitingHuman {
            return Ok(None);
        }
        if record.parent_session_id != parent || record.mode == SubagentMode::External {
            return Err(stale());
        }
        let mut receipt = waiting(record);
        let child = receipt.child_session_id.clone();
        let owner = self
            .persistence
            .read_header(parent)
            .await?
            .ok_or_else(stale)?;
        if tenant.is_some_and(|t| normalize_tenant_id(t) != owner.tenant_id) {
            return Err(stale());
        }
        let tenant = &owner.tenant_id;
        let slot = self.actors.slot_for(&child).await;
        let _lock = SessionSlot::try_lock_slot(&slot).ok_or_else(stale)?;
        if !self.actors.is_current_slot(&child, &slot).await
            || slot.is_deleted()
            || slot.has_pending_delete_for_tenant(tenant)
        {
            return Err(stale());
        }
        let (lease, store) = self
            .acquire_turn_lease_and_persistence(&child, Some(tenant))
            .await?;
        let ended = async {
            let header = self.verify_session_tenant(&child, tenant).await?;
            let current = self.verify_session_tenant(parent, tenant).await?;
            if header.parent_session_id.as_deref() != Some(parent)
                || current.created_at_ms != owner.created_at_ms
                || header.created_at_ms < owner.created_at_ms
                || !self.approvals.allows_resume(&child)
            {
                return Err(stale());
            }
            let mut log = self.load_session(&child).await?;
            let pause = SupervisionPause::read(&log, &child).ok_or_else(stale)?;
            if !bound_to_parent(&log, parent) {
                return Err(stale());
            }
            let event = log.append(
                SessionEventPayload::PluginCustom {
                    plugin_id: RUNTIME.into(),
                    event_type: ENDED.into(),
                    payload: json!({
                        "turn": pause.turn, "step": pause.step,
                        "parent_created_at_ms": owner.created_at_ms,
                        "child_created_at_ms": header.created_at_ms,
                        "operation_id": child, "parent": parent, "reason": "aborted"
                    }),
                },
                chrono::Utc::now().timestamp_millis().max(0) as u64,
                None,
                vec![],
                "harness-v2",
                true,
            )?;
            store
                .append_events_for_tenant(&child, tenant, std::slice::from_ref(&event))
                .await?;
            self.broadcast_event(HarnessEvent::SessionEvent {
                session_id: child.clone(),
                tenant_id: Some(tenant.to_owned()),
                event,
            });
            Ok(())
        }
        .await;
        if let Some(lease) = lease {
            lease.release().await;
        }
        drop(_lock);
        ended?;
        mark_ended(&mut receipt);
        deliver_parent_receipt(self, parent, Some(tenant), &receipt).await;
        if let Ok(mut state) = self.subagents.state.lock() {
            let root = state.root_for_tenant(parent, Some(tenant)).to_owned();
            if let Some(tree) = state
                .trees
                .get_mut(&root)
                .filter(|tree| tree.tenant_id == *tenant)
            {
                if tree.tree.resolve(&receipt.path).is_some_and(|r| {
                    r.child_session_id == child && r.status == SubagentStatus::AwaitingHuman
                }) {
                    tree.tree.settle_detached(
                        &receipt.path,
                        &receipt.summary,
                        &receipt.stop_reason,
                        true,
                    )?;
                    if let Some(sender) = state.settled_channels.get(&child) {
                        sender.send_replace(Some(receipt));
                    }
                }
            }
        }
        Ok(Some(child))
    }
}
