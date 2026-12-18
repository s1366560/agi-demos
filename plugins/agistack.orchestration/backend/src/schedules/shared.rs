//! One CAS per owner protects each original due time and all pending sends.
//! No local SQLite copy is scheduled for a shared occurrence.
use super::*;
use crate::ManagedSchedule;
use agistack_agent_runtime_contracts::{AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE};
use agistack_core::ports::ScheduledTriggerInfo;
use agistack_plugin_sdk::native::journal::{JournalBatch, ScopedJournal};

#[derive(Default, Serialize, Deserialize)]
struct State {
    entries: BTreeMap<String, Entry>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    schedule: ManagedSchedule,
    session_identity: String,
    session_id: String,
    pending: Option<i64>,
}

impl State {
    fn due(&self) -> Option<i64> {
        self.entries
            .values()
            .filter(|e| e.pending.is_none() && e.schedule.active)
            .filter_map(|e| e.schedule.next_fire_at_ms)
            .min()
    }
    fn reserve(&mut self, id: &str, due: i64, now: i64) -> Option<Entry> {
        let entry = self.entries.get_mut(id)?;
        let record = &mut entry.schedule;
        if !record.active
            || record.next_fire_at_ms != Some(due)
            || due > now
            || entry.pending.is_some()
        {
            return None;
        }
        record.next_fire_at_ms = crate::service::next_after_occurrence(&record.spec, now)?;
        entry.pending = Some(due);
        record.active = record.next_fire_at_ms.is_some();
        Some(entry.clone())
    }
}

fn unavailable() -> RuntimeError {
    RuntimeError::Other("shared schedule state unavailable".into())
}
async fn read(j: &ScopedJournal, p: &PrincipalContext) -> RuntimeResult<(i64, State)> {
    match j.load(&p.tenant_id, &p.user_id).await? {
        Some((rev, body)) => Ok((rev, serde_json::from_str(&body).map_err(|_| unavailable())?)),
        None => Ok((0, State::default())),
    }
}
async fn change<T>(
    j: &ScopedJournal,
    p: &PrincipalContext,
    edit: impl Fn(&mut State) -> Option<T>,
) -> RuntimeResult<Option<T>> {
    for _ in 0..16 {
        let (rev, mut state) = read(j, p).await?;
        let Some(out) = edit(&mut state) else {
            return Ok(None);
        };
        let batch = JournalBatch {
            expected_revision: rev,
            due: state.due(),
            body: serde_json::to_string(&state).map_err(|_| unavailable())?,
            ..Default::default()
        };
        if j.compare_and_append(&p.tenant_id, &p.user_id, batch)
            .await?
        {
            return Ok(Some(out));
        }
    }
    Err(unavailable())
}

async fn identity(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    sid: &str,
    create: bool,
) -> RuntimeResult<String> {
    let reply = host
        .events_request_to(
            p,
            AGENT_RUNTIME_PLUGIN_ID,
            TOPIC_AGENT_CMD_AUTHORIZE,
            json!({"session_id":sid,"create_if_missing":create}),
        )
        .await?;
    if reply["session_id"] != sid || reply["tenant_id"] != p.tenant_id {
        return Err(unavailable());
    }
    reply["session_identity"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(unavailable)
}

pub(super) async fn create(
    host: &ScopedHostApi,
    j: &ScopedJournal,
    p: &PrincipalContext,
    scope: &str,
    wide: bool,
    payload: Value,
) -> RuntimeResult<ScheduledTriggerInfo> {
    let (title, prompt, spec) = crate::service::parse_schedule_create_payload(payload)
        .map_err(|_| RuntimeError::Other("invalid schedule".into()))?;
    let mut schedule = ScheduleService::new()
        .create(scope, title, prompt, spec)
        .map_err(|_| unavailable())?;
    schedule.id = format!("shared-{}", uuid::Uuid::new_v4());
    let sid = if wide {
        format!("sched-{}", schedule.id)
    } else {
        scope.into()
    };
    let session_identity = identity(host, p, &sid, wide).await?;
    let entry = Entry {
        schedule: schedule.clone(),
        session_id: sid,
        session_identity,
        pending: None,
    };
    change(j, p, |state| {
        state.entries.insert(schedule.id.clone(), entry.clone());
        Some(())
    })
    .await?
    .ok_or_else(unavailable)?;
    Ok(info(schedule))
}

fn info(record: ManagedSchedule) -> ScheduledTriggerInfo {
    ScheduledTriggerInfo {
        id: record.id,
        title: record.title,
        kind: record.spec.kind_name().into(),
        next_fire_at_ms: record.next_fire_at_ms,
        active: record.active,
    }
}

pub(super) async fn cancel(
    j: &ScopedJournal,
    p: &PrincipalContext,
    id: &str,
) -> RuntimeResult<bool> {
    Ok(change(j, p, |state| {
        let e = state.entries.get_mut(id)?;
        let active = e.schedule.active;
        e.schedule.active = false;
        e.schedule.next_fire_at_ms = None;
        Some(active)
    })
    .await?
    .unwrap_or(false))
}

pub(super) async fn list(
    host: &ScopedHostApi,
    j: &ScopedJournal,
    p: &PrincipalContext,
    scope: Option<&str>,
) -> RuntimeResult<Vec<ScheduledTriggerInfo>> {
    let mut result = Vec::new();
    for e in read(j, p).await?.1.entries.into_values() {
        if scope.is_some_and(|s| s != e.schedule.scope_id) {
            continue;
        }
        if identity(host, p, &e.session_id, false)
            .await
            .is_ok_and(|v| v == e.session_identity)
        {
            result.push(info(e.schedule));
        }
    }
    Ok(result)
}

async fn fire(
    host: ScopedHostApi,
    j: ScopedJournal,
    p: PrincipalContext,
    entry: Entry,
    now: i64,
) -> RuntimeResult<()> {
    let id = &entry.schedule.id;
    let due = entry.schedule.next_fire_at_ms.ok_or_else(unavailable)?;
    if entry.session_identity != identity(&host, &p, &entry.session_id, false).await? {
        return Err(unavailable());
    }
    let Some(claim) = change(&j, &p, |s| s.reserve(id, due, now)).await? else {
        return Ok(());
    };
    j.check(&p.tenant_id, &p.user_id)?;
    let reply=host.events_request_to(&p,AGENT_RUNTIME_PLUGIN_ID,TOPIC_AGENT_CMD_SEND,json!({
        "session_id":claim.session_id, "require_existing":true,
        "message":format!("[Scheduled Trigger: {}]\n[Occurrence {}@{}]\n{}",claim.schedule.title,id,due,claim.schedule.prompt),
        "expected_session_identity":claim.session_identity, "occurrence_id":format!("schedule:{id}:{due}"),
    })).await?;
    let confirmed = delivery::confirmed_reply(&reply, &claim.session_id);
    if confirmed || delivery::conclusive_failure(&reply, &claim.session_id) {
        change(&j, &p, |s| {
            let row = s.entries.get_mut(id)?;
            if row.pending != Some(due) {
                return None;
            }
            row.pending = None;
            Some(())
        })
        .await?;
    }
    host.events_publish(&p,TOPIC_SCHEDULE_FIRED,json!({"schedule_id":id,"session_id":claim.session_id,"title":claim.schedule.title,"due_ms":due,"confirmed":confirmed})).await?;
    Ok(())
}

pub(super) fn spawn(host: &ScopedHostApi, interval: u64) {
    let Ok(j) = host.journal("agistack.orchestration:write") else {
        return;
    };
    if !j.shared_scheduling() {
        return;
    }
    let h = host.clone();
    let handle = tokio::spawn(async move {
        let mut workers = tokio::task::JoinSet::new();
        let mut ticker = tokio::time::interval(Duration::from_secs(interval));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            while workers.try_join_next().is_some() {}
            let now = chrono::Utc::now().timestamp_millis();
            let mut cursor = None;
            loop {
                let Ok((keys, next)) = j.due(now, cursor.take()).await else {
                    break;
                };
                for (_, owner) in keys {
                    let Ok(p) = owner.bound_principal() else {
                        continue;
                    };
                    let Ok((_, state)) = read(&owner, &p).await else {
                        continue;
                    };
                    for entry in state.entries.into_values().filter(|e| {
                        e.pending.is_none()
                            && e.schedule.active
                            && e.schedule.next_fire_at_ms.is_some_and(|t| t <= now)
                    }) {
                        if workers.len() >= 32 {
                            break;
                        }
                        workers.spawn(fire(h.clone(), owner.clone(), p.clone(), entry, now));
                    }
                }
                cursor = next;
                if cursor.is_none() || workers.len() >= 32 {
                    break;
                }
            }
        }
    });
    host.on_dispose_sync(move || handle.abort());
}
