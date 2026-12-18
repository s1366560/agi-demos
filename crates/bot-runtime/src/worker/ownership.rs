//! Bridge handles are process-local. The journal carries the control intent
//! across Hosts, but only the owner dispatches it to a live process.
use super::*;

// Normal polls are 0.5s apart (2s during approval). In-flight RPCs also
// retain their full worker lease, checked independently via Job::due.
const OWNER_GRACE_MS: i64 = 8_000;

#[derive(Clone, Copy)]
pub(super) enum ClaimScope<'a> {
    Published(Option<&'a str>),
    Continuing(&'a str),
}

impl<'a> ClaimScope<'a> {
    pub(super) fn instance(self) -> Option<&'a str> {
        match self {
            Self::Published(id) => id,
            Self::Continuing(id) => Some(id),
        }
    }

    pub(super) fn accepts(self, j: &Job, t: i64) -> bool {
        match self {
            Self::Published(id) => j.can_claim_bridge(id, t),
            Self::Continuing(id) => {
                j.bridge_epoch().is_some_and(|(owner, _)| owner == id)
                    && (j.awaiting_peer()
                        || matches!(&j.phase,Phase::Bridge(action)
                    if matches!(action.as_str(),"approve"|"deny"|"steer"|"cancel"|"poll")))
            }
        }
    }
}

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

// A suspended worker can outlive its PostgreSQL ownership. Only the
// originating process has the pipe. Release it after a confirmed takeover,
// without committing a result or sending another start to the new owner.
pub(super) struct Channel {
    caller: Caller,
    instance: String,
    generation: u64,
    task: String,
    target: String,
    topic: &'static str,
}

impl Channel {
    pub(super) fn launched(key: &Owner, job: &Job) -> Option<Self> {
        let (instance, generation) = job.bridge_epoch()?;
        if !matches!(&job.phase,Phase::Bridge(action) if action=="start") {
            return None;
        }
        Some(Self {
            caller: Caller {
                owner: key.clone(),
                auth: job.auth.clone(),
            },
            instance: instance.to_owned(),
            generation,
            task: job.task.task_id.clone(),
            target: job.task.target.clone(),
            topic: job.provider(),
        })
    }

    pub(super) async fn live(&self, rt: &Runtime) -> bool {
        if !rt.ports.authorized(&self.caller, self.topic) {
            // Revocation is handled by the transport's own authority checks.
            return false;
        }
        let Ok(account) = rt.store.read(&self.caller.owner).await else {
            // An unavailable database is not proof of a takeover.
            return true;
        };
        let Some(job) = account.jobs.get(&self.task) else {
            return false;
        };
        if job.bridge_epoch() == Some((self.instance.as_str(), self.generation)) {
            return true;
        }
        if job.bridge_owner.is_some() || job.task.state == BotState::Unknown {
            let cancel = json!({"action":"cancel","task_id":self.task,"target":self.target});
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                rt.ports.request(&self.caller, self.topic, cancel),
            )
            .await;
        }
        false
    }

    pub(super) async fn watch(self, rt: Runtime, binding: Option<ExecutionBinding>) {
        let monitor = async {
            loop {
                tokio::time::sleep(Duration::from_millis(OWNER_GRACE_MS as u64)).await;
                if !self.live(&rt).await {
                    return;
                }
            }
        };
        if let Some(binding) = binding {
            binding.run(monitor).await;
        } else {
            monitor.await;
        }
    }
}
