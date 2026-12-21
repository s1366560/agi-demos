//! One compare-and-append boundary covers definitions, ownership, tombstones,
//! frozen occurrences and receipts. The adapter fixes the project namespace.
use super::authority::Writer;
use super::*;
use crate::ManagedSchedule;
pub use agistack_plugin_sdk::native::journal::{
    AggregateLedger as ScheduleLedger, CommitCheck as Check,
};
use std::sync::RwLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Delivery {
    pub tenant: String,
    pub schedule_id: String,
    pub session_id: String,
    pub due_ms: i64,
    pub require_existing: bool,
    pub operation_id: String,
    pub message: String,
    pub session_created_at_ms: Option<u64>,
    pub retry_at_ms: i64,
    pub title: String,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub received: bool,
    #[serde(default)]
    pub attempts: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Failures(BTreeMap<String, Failure>);

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Failure {
    tenant: String,
    pub(super) session_created_at_ms: Option<u64>,
    pub(super) session_id: String,
    pub(super) due_ms: i64,
    pub(super) schedule_id: String,
}

impl Failures {
    pub(super) fn record(&mut self, delivery: &Delivery, status: &str) {
        let id = &delivery.schedule_id;
        if !delivery.cancelled && matches!(status, "failed" | "rejected") {
            self.0.insert(
                id.clone(),
                Failure {
                    tenant: delivery.tenant.clone(),
                    session_created_at_ms: delivery.session_created_at_ms,
                    session_id: delivery.session_id.clone(),
                    due_ms: delivery.due_ms,
                    schedule_id: id.clone(),
                },
            );
        } else {
            self.0.remove(id);
        }
    }

    pub(super) fn notices<'a>(&'a self, tenant: &'a str) -> impl Iterator<Item = &'a Failure> {
        self.0.values().filter(move |f| f.tenant == tenant)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct State {
    #[serde(default)]
    pub writer: Option<Writer>,
    pub records: BTreeMap<String, ManagedSchedule>,
    pub owners: BTreeMap<String, ScheduleOwnerMeta>,
    pub pending: BTreeMap<String, Delivery>,
    #[serde(default)]
    pub failures: Failures,
}

#[derive(Clone)]
pub(crate) struct Revision {
    caller_tenant: String,
    pub(super) writer: Option<Writer>,
    pub(super) number: i64,
    pub(super) pending: BTreeMap<String, Delivery>,
    pub(super) failures: Failures,
}

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid schedule journal".into())
}

impl State {
    pub(super) fn decode(raw: &str) -> RuntimeResult<Self> {
        serde_json::from_str(raw).map_err(|_| invalid())
    }
    pub(super) fn encode(&self) -> RuntimeResult<String> {
        serde_json::to_string(self).map_err(|_| invalid())
    }
}

pub(super) fn system_scope(host: &ScopedHostApi) -> &str {
    host.scope().tenant_id().unwrap_or("*")
}

pub(super) fn granted(host: &ScopedHostApi, caller: &str, owner: &str) -> Check {
    let caller = caller.to_owned();
    let owner = owner.to_owned();
    let h = host.clone();
    Arc::new(move || {
        h.is_current()
            && h.require_capability(&caller, "storage:kv:self").is_ok()
            && h.require_capability(&owner, "storage:kv:self").is_ok()
    })
}

impl ScheduleService {
    pub(super) async fn view(
        &self,
        owners: &ScheduleOwnersMap,
        host: &ScopedHostApi,
        tenant: &str,
    ) -> RuntimeResult<(Self, ScheduleOwnersMap)> {
        let Some(ledger) = &self.ledger else {
            return Ok((self.clone(), owners.clone()));
        };
        host.require_capability(tenant, "storage:kv:self")?;
        let (number, state) = match ledger.load().await? {
            Some((n, raw)) => (n, State::decode(&raw)?),
            None if ledger.shared() => (0, State::default()),
            None => (
                0,
                State {
                    owners: owners.lock().await.clone(),
                    records: self.records.read().map_err(|_| invalid())?.clone(),
                    ..State::default()
                },
            ),
        };
        host.require_capability(tenant, "storage:kv:self")?;
        if ledger.shared() {
            self.authority.verify(&state.writer)?;
        }
        Ok((
            Self {
                authority: self.authority.clone(),
                records: Arc::new(RwLock::new(state.records)),
                ledger: self.ledger.clone(),
                revision: Some(Revision {
                    caller_tenant: tenant.to_owned(),
                    writer: state.writer,
                    number,
                    pending: state.pending,
                    failures: state.failures,
                }),
                ..Self::default()
            },
            Arc::new(Mutex::new(state.owners)),
        ))
    }

    pub(super) async fn http_view(
        &self,
        owners: &ScheduleOwnersMap,
        host: &ScopedHostApi,
        tenant: &str,
    ) -> Result<(Self, ScheduleOwnersMap), PluginHttpResponse> {
        self.view(owners, host, tenant)
            .await
            .map_err(|err| match err {
                RuntimeError::PermissionDenied { .. } => {
                    PluginHttpResponse::error(403, "schedule access denied")
                }
                RuntimeError::Other(s) if s == "schedule writer changed" => {
                    PluginHttpResponse::error(409, s)
                }
                _ => PluginHttpResponse::error(503, "schedule journal unavailable"),
            })
    }

    pub(super) async fn persist(
        &self,
        owners: &BTreeMap<String, ScheduleOwnerMeta>,
        host: &ScopedHostApi,
        owner: &str,
        receipt: Option<(String, String)>,
    ) -> RuntimeResult<bool> {
        let ledger = self.ledger.as_ref().ok_or_else(invalid)?;
        let revision = self.revision.as_ref().ok_or_else(invalid)?;
        host.require_capability(owner, "storage:kv:self")?;
        let mut state = State {
            writer: revision.writer.clone(),
            records: self.records.read().map_err(|_| invalid())?.clone(),
            owners: owners.clone(),
            pending: revision.pending.clone(),
            failures: revision.failures.clone(),
        };
        state
            .failures
            .0
            .retain(|id, f| is_schedule_owned_by(owners, id, &f.tenant));
        for delivery in state.pending.values_mut() {
            if !is_schedule_owned_by(owners, &delivery.schedule_id, &delivery.tenant) {
                delivery.cancelled = true;
            }
        }
        ledger
            .commit(
                revision.number,
                state.encode()?,
                receipt,
                granted(host, &revision.caller_tenant, owner),
            )
            .await
    }

    pub(super) async fn tombstone(
        &self,
        owners: &ScheduleOwnersMap,
        host: &ScopedHostApi,
        tenant: &str,
        filter: impl Fn(&str, &ScheduleOwnerMeta) -> bool,
    ) {
        for _ in 0..16 {
            let Ok((view, local)) = self.view(owners, host, tenant).await else {
                return;
            };
            let mut guard = local.lock().await;
            let mut changed = false;
            for (id, meta) in guard.iter_mut().filter(|(id, m)| filter(id, m)) {
                changed = true;
                meta.purged = true;
                view.evict_ids(std::slice::from_ref(id));
            }
            if !changed || !matches!(view.persist(&guard, host, tenant, None).await, Ok(false)) {
                return;
            }
        }
    }

    pub(super) async fn cancel(
        &mut self,
        owners: &BTreeMap<String, ScheduleOwnerMeta>,
        host: &ScopedHostApi,
        scope: &str,
        id: &str,
    ) -> RuntimeResult<bool> {
        let changed = self
            .cancel_schedule(scope, id)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        if changed {
            if let Some(rev) = &mut self.revision {
                rev.failures.0.remove(id);
                for d in rev.pending.values_mut().filter(|d| d.schedule_id == id) {
                    d.cancelled = true;
                }
                let owner = owners
                    .get(id)
                    .map(|m| m.owner_tenant_id.as_str())
                    .unwrap_or(&rev.caller_tenant)
                    .to_owned();
                if !self.persist(owners, host, &owner, None).await? {
                    return Err(super::authority::conflict());
                }
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_occurrences_survive_reload_without_prompts_and_clear_on_success() {
        let mut state = State::decode(r#"{"records":{},"owners":{},"pending":{}}"#).unwrap();
        let delivery = Delivery {
            tenant: "tenant".into(),
            schedule_id: "a".into(),
            session_id: "s".into(),
            due_ms: 17,
            require_existing: true,
            operation_id: "op".into(),
            message: "private prompt".into(),
            session_created_at_ms: Some(3),
            retry_at_ms: 0,
            title: "private title".into(),
            cancelled: false,
            received: true,
            attempts: 0,
        };
        for status in ["failed", "rejected"] {
            state.failures.record(&delivery, status);
            let raw = state.encode().unwrap();
            assert!(!raw.contains("private"));
            let mut restored = State::decode(&raw).unwrap();
            assert_eq!(
                restored.failures.notices("tenant").next().unwrap().due_ms,
                17
            );
            assert!(restored.failures.notices("other").next().is_none());
            restored.failures.record(&delivery, "completed");
            assert!(restored.failures.notices("tenant").next().is_none());
        }
    }
}
