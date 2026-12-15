//! Bridge handles are process-local. The journal carries the control intent
//! across Hosts, but only the owner dispatches it to a live process.
use super::*;

// Normal polls are 0.5s apart (2s during approval). In-flight RPCs also
// retain their full worker lease, checked independently via Job::due.
const OWNER_GRACE_MS: i64 = 8_000;

impl Job {
    pub(super) fn bridge_epoch(&self) -> Option<(&str, u64)> {
        self.bridge_owner
            .as_ref()
            .map(|o| (o.instance.as_str(), o.generation))
    }

    pub(super) fn can_claim_bridge(&self, instance: Option<&str>, t: i64) -> bool {
        self.bridge_owner.as_ref().is_none_or(|o| {
            instance == Some(&o.instance) || t.saturating_sub(o.heartbeat) >= OWNER_GRACE_MS
        })
    }

    pub(super) fn claim_bridge(&mut self, instance: Option<&str>, t: i64) {
        if !matches!(self.phase, Phase::Bridge(_)) && !self.awaiting_peer() {
            return;
        }
        let Some(instance) = instance else { return };
        if let Some(owner) = &mut self.bridge_owner {
            if owner.instance == instance {
                owner.heartbeat = t;
                return;
            }
            // The previous process may already have dispatched an effect.
            // Reconcile by the original execution key, never replay a command.
            self.phase = Phase::Bridge("poll".into());
            self.answer = None;
            self.fence.clear();
            owner.generation = owner.generation.saturating_add(1);
            self.audit
                .push(json!({"action":"bridge_reconcile","generation":owner.generation,"at":t}));
            owner.instance = instance.into();
            owner.heartbeat = t;
        } else {
            self.bridge_owner = Some(BridgeOwner {
                instance: instance.into(),
                generation: 1,
                heartbeat: t,
            });
        }
    }
}
