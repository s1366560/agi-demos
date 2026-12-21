//! Inputs for one named, already-running operation. Unlike a normal steer,
//! these can never wake an idle actor or roll into the next operation.
//! Queueing is provisional. Only a persisted InboxSpliced event is a receipt.
use super::{HarnessRuntime, InputFence};
use crate::session_ops::normalize_tenant_id;
use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::{ContentBlock, MessageSource, QueuedInput};
use std::collections::BTreeMap;
use std::sync::Mutex;

#[derive(Default)]
pub(crate) struct Mailbox(Mutex<Option<Live>>);

struct Live {
    run: String,
    session_created_at_ms: u64,
    cancel: LoopCancellation,
    pending: Option<QueuedInput>,
    seen: BTreeMap<String, String>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum LiveInput {
    Queued,
    Rejected,
    Unknown,
}

impl Mailbox {
    pub(super) fn open(&self, operation: Option<&InputFence<'_>>, cancel: &LoopCancellation) {
        let Some(operation) = operation else { return };
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Live {
            run: operation.message_id.to_owned(),
            session_created_at_ms: operation.session_created_at_ms,
            cancel: cancel.clone(),
            pending: None,
            seen: BTreeMap::new(),
        });
    }
    pub(super) fn close(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    pub(super) fn take(&self) -> Option<QueuedInput> {
        let mut locked = self.0.lock().ok()?;
        let live = locked.as_mut().filter(|l| !l.cancel.is_cancelled())?;
        live.pending.take()
    }

    fn request(
        &self,
        fence: &InputFence<'_>,
        id: &str,
        message_id: &str,
        text: Option<&str>,
    ) -> LiveInput {
        let authorized = (fence.authorized)();
        let Ok(mut guard) = self.0.lock() else {
            return LiveInput::Unknown;
        };
        let Some(live) = guard.as_mut().filter(|l| {
            authorized
                && l.run == fence.message_id
                && l.session_created_at_ms == fence.session_created_at_ms
                && !l.cancel.is_cancelled()
        }) else {
            return if text.is_some() {
                LiveInput::Rejected
            } else {
                LiveInput::Unknown
            };
        };
        if let Some(previous) = live.seen.get(id) {
            return if previous == message_id {
                LiveInput::Queued
            } else {
                LiveInput::Rejected
            };
        }
        let Some(text) = text else {
            return LiveInput::Unknown;
        };
        if live.pending.is_some() || text.trim().is_empty() {
            return LiveInput::Rejected;
        }
        live.pending = Some(QueuedInput {
            message_id: message_id.to_owned(),
            content: vec![ContentBlock::Text {
                text: text.to_owned(),
            }],
            source: MessageSource::Injected {
                producer: "private-delegation".into(),
            },
        });
        live.seen.insert(id.to_owned(), message_id.to_owned());
        LiveInput::Queued
    }
}

impl HarnessRuntime {
    /// A lookup with no text never creates an actor or queues input.
    pub async fn live_input_for_tenant(
        &self,
        session_id: &str,
        tenant: &str,
        fence: &InputFence<'_>,
        id: &str,
        message_id: &str,
        text: Option<&str>,
    ) -> LiveInput {
        let Some(slot) = self.actors.get_existing(session_id).await else {
            return LiveInput::Unknown;
        };
        let tenant = normalize_tenant_id(tenant);
        if slot.is_deleted()
            || slot.has_pending_delete_for_tenant(&tenant)
            || !slot.is_turn_running()
            || slot.active_tenant_snapshot().as_deref() != Some(tenant.as_str())
        {
            return if text.is_some() {
                LiveInput::Rejected
            } else {
                LiveInput::Unknown
            };
        }
        slot.inbox.live.request(fence, id, message_id, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_session_and_revoked_capability_cannot_reuse_a_run_id() {
        let queue = Mailbox::default();
        let cancel = LoopCancellation::new();
        let mut request = InputFence {
            operation_attempt: None,
            admission: None,
            message_id: "run",
            session_created_at_ms: 1,
            sender: None,
            authorized: &|| true,
        };
        queue.open(Some(&request), &cancel);
        let submit = |f: &InputFence<'_>| queue.request(f, "id", "proof", Some("More"));
        request.session_created_at_ms = 2;
        assert_eq!(submit(&request), LiveInput::Rejected);
        request.session_created_at_ms = 1;
        request.authorized = &|| false;
        assert_eq!(submit(&request), LiveInput::Rejected);
        assert!(queue.take().is_none());
    }

    #[test]
    fn only_the_pinned_execution_can_drain_once_and_cancellation_closes_it() {
        let queue = Mailbox::default();
        let cancel = LoopCancellation::new();
        let mut fence = InputFence {
            operation_attempt: None,
            admission: None,
            message_id: "run-1",
            session_created_at_ms: 1,
            sender: None,
            authorized: &|| true,
        };
        queue.open(Some(&fence), &cancel);
        let submit = |run, proof| {
            let request = InputFence {
                operation_attempt: None,
                admission: None,
                message_id: run,
                session_created_at_ms: 1,
                sender: None,
                authorized: &|| true,
            };
            queue.request(&request, "one", proof, Some("More"))
        };
        assert_eq!(submit("old", "p"), LiveInput::Rejected);
        assert_eq!(submit("run-1", "p"), LiveInput::Queued);
        assert_eq!(submit("run-1", "conflict"), LiveInput::Rejected);
        assert_eq!(queue.take().unwrap().message_id, "p");
        assert_eq!(submit("run-1", "p"), LiveInput::Queued);
        assert!(queue.take().is_none());
        queue.close();
        assert_eq!(queue.request(&fence, "one", "p", None), LiveInput::Unknown);
        fence.message_id = "run-2";
        queue.open(Some(&fence), &cancel);
        assert_eq!(submit("run-1", "p"), LiveInput::Rejected);
        assert_eq!(submit("run-2", "other"), LiveInput::Queued);
        cancel.cancel();
        assert!(queue.take().is_none());
        assert_eq!(submit("run-2", "other"), LiveInput::Rejected);
    }
}
