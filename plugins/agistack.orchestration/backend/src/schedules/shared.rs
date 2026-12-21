//! One CAS per owner protects each original due time and all pending sends.
//! No local SQLite copy is scheduled for a shared occurrence.
use super::*;
use crate::ManagedSchedule;
use agistack_agent_runtime_contracts::{AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE};
use agistack_core::ports::ScheduledTriggerInfo;
use agistack_plugin_sdk::native::journal::{JournalBatch, ScopedJournal};

mod restore;
pub(crate) use restore::restore_local;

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
    #[serde(default)]
    operation: Option<Occurrence>,
    #[serde(default)]
    probe_at: Option<i64>,
    #[serde(default)]
    attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed_due: Option<i64>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Occurrence {
    schedule_id: String,
    due_ms: i64,
    operation_id: String,
}

impl Entry {
    fn key(&self, due: i64) -> Option<&str> {
        self.operation
            .as_ref()
            .filter(|o| o.schedule_id == self.schedule.id && o.due_ms == due)
            .map(|o| o.operation_id.as_str())
    }

    fn due(&self) -> Option<i64> {
        if let Some(occurrence) = self.pending {
            return Some(self.probe_at.unwrap_or(occurrence));
        }
        self.schedule
            .next_fire_at_ms
            .filter(|_| self.schedule.active)
    }
}

impl State {
    fn due(&self) -> Option<i64> {
        self.entries.values().filter_map(Entry::due).min()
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
        entry.operation = Some(Occurrence {
            schedule_id: id.into(),
            due_ms: due,
            operation_id: format!("sched-{}", uuid::Uuid::new_v4()),
        });
        entry.probe_at = Some(now.saturating_add(30_000));
        entry.attempts = 0;
        record.active = record.next_fire_at_ms.is_some();
        Some(entry.clone())
    }
}

/// The tool still runs as the synthetic session principal. Only the host
/// can bind this journal to the verified user behind the operation.
pub(crate) fn register_tool(host: &ScopedHostApi, name: &'static str) -> RuntimeResult<()> {
    let h = host.clone();
    let permission = if name == "schedule_list" {
        "agistack.orchestration:read"
    } else {
        "agistack.orchestration:write"
    };
    host.events_handle_with_journal(
        &agistack_agent_runtime_contracts::tool_invoke_topic(name),
        permission,
        move |env, j| {
            let host = h.clone();
            async move {
                if env.source_plugin != AGENT_RUNTIME_PLUGIN_ID
                    || env.caller_auth_method != "session_tool"
                {
                    return Err(
                        env.reject_tool("schedule creation requires an authenticated operation")
                    );
                }
                let j = j.map_err(|_| env.reject_tool("schedule authorization unavailable"))?;
                let p = j.bound_principal()?;
                let sid = env.payload["session_id"]
                    .as_str()
                    .filter(|s| validate_session_id(s).is_ok() && !is_tenant_schedule_scope(s))
                    .ok_or_else(unavailable)?;
                if env.tenant_id != p.tenant_id
                    || env.user_id != format!("session:{sid}")
                    || !j.shared_scheduling()
                {
                    return Err(env.reject_tool("invalid schedule scope"));
                }
                let args = &env.payload["arguments"];
                let result = match name {
                    "schedule_create" => {
                        json!(create(&host, &j, &p, sid, false, args.clone()).await?)
                    }
                    "schedule_list" => json!(list(&host, &j, &p, Some(sid)).await?),
                    "schedule_cancel" => {
                        let id = args["schedule_id"].as_str().ok_or_else(unavailable)?;
                        let entry = read(&j, &p)
                            .await?
                            .1
                            .entries
                            .remove(id)
                            .ok_or_else(unavailable)?;
                        if entry.session_id != sid
                            || entry.schedule.scope_id != sid
                            || identity(&host, &p, sid, false).await? != entry.session_identity
                        {
                            return Err(env.reject_tool("invalid schedule scope"));
                        }
                        json!({"cancelled":cancel(&j,&p,id).await?})
                    }
                    _ => return Err(unavailable()),
                };
                Ok(json!({"output":result.to_string()}))
            }
        },
    )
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
        operation: None,
        probe_at: None,
        attempts: 0,
        failed_due: None,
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
        e.failed_due = None;
        e.schedule.next_fire_at_ms = None;
        Some(active)
    })
    .await?
    .unwrap_or(false))
}

// Old pending rows had no due index. On first authenticated inspection,
// restore a probe only (never the original send).
async fn inspect(j: &ScopedJournal, p: &PrincipalContext) -> RuntimeResult<State> {
    let state = read(j, p).await?.1;
    let missing = |e: &Entry| e.pending.is_some() && e.probe_at.is_none();
    if state.entries.values().any(missing) {
        if let Ok(write) = j.with_permission("agistack.orchestration:write") {
            change(&write, p, |s| {
                let mut changed = None;
                for row in s.entries.values_mut().filter(|e| missing(e)) {
                    row.probe_at = Some(0);
                    changed = Some(());
                }
                changed
            })
            .await?;
        }
    }
    Ok(state)
}

pub(super) async fn unconfirmed(
    host: &ScopedHostApi,
    j: &ScopedJournal,
    p: &PrincipalContext,
    view: delivery::ReadView,
) -> RuntimeResult<Vec<Value>> {
    let mut result = Vec::new();
    // Background reads must not repair indexes, schedule probes or start work.
    let attention = view == delivery::ReadView::Attention;
    let state = if attention {
        read(j, p).await?.1
    } else {
        inspect(j, p).await?
    };
    for e in state.entries.into_values() {
        let due = e.pending.or(if attention { e.failed_due } else { None });
        if let Some(due_ms) = due {
            if identity(host, p, &e.session_id, false)
                .await
                .is_ok_and(|v| v == e.session_identity)
            {
                let mut row = json!(
                    agistack_orchestration_contracts::ScheduleDeliveryNoticeDto {
                        schedule_id: e.schedule.id.clone(),
                        session_id: e.session_id.clone(),
                        due_ms,
                        failed: e.pending.is_none().then_some(true)
                    }
                );
                if let Some(op) = e.key(due_ms).filter(|_| view == delivery::ReadView::Review) {
                    row["operation_id"] = json!(op);
                    if let Ok(reply) = command(host, p, &e, due_ms, None, None).await {
                        delivery::project(&mut row, &reply);
                    }
                }
                result.push(row);
            }
        }
    }
    Ok(result)
}

pub(super) async fn list(
    host: &ScopedHostApi,
    j: &ScopedJournal,
    p: &PrincipalContext,
    scope: Option<&str>,
) -> RuntimeResult<Vec<ScheduledTriggerInfo>> {
    let mut result = Vec::new();
    for e in inspect(j, p).await?.entries.into_values() {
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

const MAX_SHARED_PROBE_ATTEMPTS: u32 = 12;

fn shared_probe_backoff_ms(attempt: u32) -> i64 {
    (30_000i64 << attempt.min(4)).min(300_000)
}

async fn fire(
    host: ScopedHostApi,
    j: ScopedJournal,
    p: PrincipalContext,
    entry: Entry,
    now: i64,
) -> RuntimeResult<()> {
    let id = &entry.schedule.id;
    if let Some(due) = entry.pending {
        // A lost reply is not permission to redispatch. Elect one observer
        // each interval with exponential backoff and a dead-letter ceiling.
        let probe_state = change(&j, &p, |state| {
            let row = state.entries.get_mut(id)?;
            if row.pending != Some(due) || row.due()? > now {
                return None;
            }
            if row.attempts >= MAX_SHARED_PROBE_ATTEMPTS {
                row.failed_due = Some(due);
                row.pending = None;
                row.probe_at = None;
                row.attempts = 0;
                return Some(true);
            }
            let delay = shared_probe_backoff_ms(row.attempts);
            row.attempts = row.attempts.saturating_add(1);
            row.probe_at = Some(now.saturating_add(delay));
            Some(false)
        })
        .await?;
        match probe_state {
            None => return Ok(()),
            Some(true) => {
                let _ = host
                    .events_publish(
                        &p,
                        TOPIC_SCHEDULE_FIRED,
                        json!({
                            "schedule_id": id,
                            "session_id": entry.session_id,
                            "title": entry.schedule.title,
                            "due_ms": due,
                            "confirmed": false,
                            "dead_letter": true,
                        }),
                    )
                    .await;
                return Ok(());
            }
            Some(false) => {}
        }
        if entry.key(due).is_some() {
            let reply = command(&host, &p, &entry, due, None, None).await?;
            return settle(&host, &j, &p, &entry, due, &reply).await;
        }
        let response=host.events_request_to(&p,AGENT_RUNTIME_PLUGIN_ID,TOPIC_AGENT_CMD_AUTHORIZE,json!({
            "session_id":entry.session_id,"expected_session_identity":entry.session_identity,
            "occurrence_id":format!("schedule:{id}:{due}")
        })).await?;
        if response["session_identity"] != entry.session_identity
            || response["tenant_id"] != p.tenant_id
        {
            return Err(unavailable());
        }
        return settle(&host, &j, &p, &entry, due, &response["receipt"]).await;
    }
    let due = entry.schedule.next_fire_at_ms.ok_or_else(unavailable)?;
    if entry.session_identity != identity(&host, &p, &entry.session_id, false).await? {
        return Err(unavailable());
    }
    let Some(claim) = change(&j, &p, |s| s.reserve(id, due, now)).await? else {
        return Ok(());
    };
    j.check(&p.tenant_id, &p.user_id)?;
    let message = format!(
        "[Scheduled Trigger: {}]\n[Occurrence {}@{}]\n{}",
        claim.schedule.title, id, due, claim.schedule.prompt
    );
    let reply = command(&host, &p, &claim, due, Some(message), None).await?;
    settle(&host, &j, &p, &claim, due, &reply).await
}

async fn command(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    e: &Entry,
    due: i64,
    message: Option<String>,
    request: Option<&delivery::Intervention>,
) -> RuntimeResult<Value> {
    let op = e.key(due).ok_or_else(unavailable)?;
    let reply = host
        .events_request_to(
            p,
            AGENT_RUNTIME_PLUGIN_ID,
            TOPIC_AGENT_CMD_SEND,
            json!({
                "session_id":e.session_id, "require_existing":true,
                "query_only":message.is_none(),"message":message,"supervision":request.map(|r| &r.supervision),
                "current_operation_id":request.and_then(|r| r.current_operation_id.as_deref()),
                "expected_session_identity":e.session_identity, "operation_id":op,
            }),
        )
        .await?;
    if reply["session_id"] != e.session_id || reply["operation_id"] != op {
        return Err(unavailable());
    }
    Ok(reply)
}

pub(super) async fn intervene(
    host: &ScopedHostApi,
    j: &ScopedJournal,
    p: &PrincipalContext,
    req: &delivery::Intervention,
) -> RuntimeResult<Value> {
    let entry = read(j, p)
        .await?
        .1
        .entries
        .remove(&req.schedule_id)
        .filter(|e| {
            e.schedule.id == req.schedule_id
                && e.pending == Some(req.due_ms)
                && e.key(req.due_ms) == Some(req.operation_id.as_str())
                && req.supervision["session_id"] == e.session_id
        })
        .ok_or_else(unavailable)?;
    if entry.session_identity != identity(host, p, &entry.session_id, false).await? {
        return Err(unavailable());
    }
    j.check(&p.tenant_id, &p.user_id)?;
    let reply = command(host, p, &entry, req.due_ms, None, Some(req)).await?;
    settle(host, j, p, &entry, req.due_ms, &reply).await?;
    Ok(reply)
}

async fn settle(
    host: &ScopedHostApi,
    j: &ScopedJournal,
    p: &PrincipalContext,
    claim: &Entry,
    due: i64,
    reply: &Value,
) -> RuntimeResult<()> {
    let id = &claim.schedule.id;
    let (confirmed, failed) = if let Some(op) = claim.key(due) {
        if reply["operation_id"] != op || reply["session_id"] != claim.session_id {
            return Err(unavailable());
        }
        (
            reply["status"] == "completed",
            matches!(
                reply["status"].as_str(),
                Some("failed" | "rejected" | "cancelled")
            ),
        )
    } else {
        (
            delivery::confirmed_reply(reply, &claim.session_id)
                && reply["effect_unconfirmed"] == false,
            delivery::conclusive_failure(reply, &claim.session_id),
        )
    };
    if confirmed || failed {
        if change(j, p, |s| {
            let row = s.entries.get_mut(id)?;
            if row.pending != Some(due) || row.operation != claim.operation {
                return None;
            }
            row.failed_due = (!confirmed && reply["status"] != "cancelled").then_some(due);
            row.pending = None;
            row.probe_at = None;
            row.attempts = 0;
            Some(())
        })
        .await?
        .is_none()
        {
            return Ok(());
        }
    } else {
        return Ok(());
    }
    host.events_publish(p,TOPIC_SCHEDULE_FIRED,json!({"schedule_id":id,"session_id":claim.session_id,"title":claim.schedule.title,"due_ms":due,"confirmed":confirmed})).await?;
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
                    for entry in state
                        .entries
                        .into_values()
                        .filter(|e| e.due().is_some_and(|t| t <= now))
                    {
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

/// Preserve /legacy's existing explicit claim protocol. The actor and the
/// session generation are part of the reservation, so another owner cannot
/// acquire a second copy of a previously reviewed local source.
pub(super) async fn claim_reviewed(
    schedules: &ScheduleService,
    host: &ScopedHostApi,
    j: &ScopedJournal,
    owners: &ScheduleOwnersMap,
    scope: &str,
    source: &str,
    payload: Value,
) -> RuntimeResult<ScheduledTriggerInfo> {
    let p = j.bound_principal()?;
    let session_identity = identity(host, &p, scope, false).await?;
    let digest = agistack_core::tool_permission::permission_input_digest(
        &json!([
            p.tenant_id,
            p.user_id,
            source,
            scope,
            session_identity,
            payload
        ])
        .to_string(),
    )
    .map_err(|_| unavailable())?;
    let id = format!("shared-legacy-{digest}");
    let (title, prompt, spec) =
        crate::service::parse_schedule_create_payload(payload).map_err(|_| unavailable())?;
    let mut schedule = ScheduleService::new()
        .create(scope, title, prompt, spec)
        .map_err(|_| unavailable())?;
    schedule.id = id.clone();
    let mut guard = owners.lock().await;
    if let Some((key, meta)) = guard
        .iter()
        .find(|(_, m)| m.owner_tenant_id == p.tenant_id && m.legacy_id.as_deref() == Some(source))
    {
        if key != &id || meta.purged {
            return Err(unavailable());
        }
    } else {
        guard.insert(
            id.clone(),
            ScheduleOwnerMeta {
                owner_tenant_id: p.tenant_id.clone(),
                owner_user_id: Some(p.user_id.clone()),
                scope_id: scope.into(),
                purged: false,
                tenant_wide: Some(false),
                legacy_id: Some(source.into()),
                session_created_at_ms: None,
            },
        );
        if let Err(e) = save_schedule_owners(schedules, host, &guard, &p.tenant_id).await {
            guard.remove(&id);
            return Err(e);
        }
    }
    let entry = Entry {
        schedule,
        session_id: scope.into(),
        session_identity,
        pending: None,
        operation: None,
        probe_at: None,
        attempts: 0,
        failed_due: None,
    };
    let row = change(j, &p, |s| {
        Some(
            s.entries
                .entry(id.clone())
                .or_insert_with(|| entry.clone())
                .schedule
                .clone(),
        )
    })
    .await?
    .ok_or_else(unavailable)?;
    Ok(info(row))
}
