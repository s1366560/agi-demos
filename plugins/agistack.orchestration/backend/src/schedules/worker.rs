//! First reserve the exact occurrence with its frozen message and next UTC
//! instant. An interrupted delivery always consults the Agent's receipt before
//! sending. CAS losers and replaced instances cannot start work.
use super::ledger::Delivery;
use super::*;
use crate::{policy, ManagedSchedule};
use agistack_agent_runtime_contracts::{
    AuthorizeSession, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_AUTHORIZE,
};

fn stale() -> RuntimeError {
    RuntimeError::Other("stale schedule or operation".into())
}

pub(super) fn principal(tenant: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: normalize_tenant_id(tenant),
        user_id: "scheduler".into(),
        email: String::new(),
        role: "member".into(),
        permissions: BTreeSet::from([
            "agistack.agent-runtime:read".into(),
            "agistack.agent-runtime:write".into(),
        ]),
        auth_method: "schedule".into(),
    }
}

pub(super) async fn session_stamp(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    sid: &str,
) -> RuntimeResult<u64> {
    let v = host
        .events_request_to(
            p,
            AGENT_RUNTIME_PLUGIN_ID,
            TOPIC_AGENT_CMD_AUTHORIZE,
            AuthorizeSession::existing(sid).payload(),
        )
        .await?;
    v["session_created_at_ms"]
        .as_u64()
        .filter(|_| v["session_id"] == sid && v["tenant_id"] == p.tenant_id)
        .ok_or_else(stale)
}

pub(crate) fn spawn_scheduler_loop(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: &ScopedHostApi,
) -> RuntimeResult<()> {
    // Standalone ScheduleService clients can manage records manually. Only
    // the embedding Host can supply a transactional dispatch journal.
    if schedules.ledger.is_none() {
        let h = host.clone();
        return host.on_published(move || async move {
            let interval = h
                .settings_get()
                .get("poll_interval_secs")
                .and_then(Value::as_u64)
                .unwrap_or(1)
                .clamp(1, 300);
            shared::spawn(&h, interval);
        });
    }
    let h = host.clone();
    host.on_published(move || async move {
        // Only a published candidate can replace or join a shared writer.
        if let Some(ledger) = &schedules.ledger {
            let _ = schedules.authority.enter(ledger.as_ref(), &h).await;
        }
        let interval_secs = h
            .settings_get()
            .get("poll_interval_secs")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .clamp(1, 300);
        let background = h.clone();
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut deliveries = Deliveries::default();
            loop {
                ticker.tick().await;
                if !background.is_current() {
                    break;
                }
                let _ = tick(
                    &schedules,
                    &owners,
                    &background,
                    &mut deliveries,
                    chrono::Utc::now().timestamp_millis(),
                )
                .await;
            }
            // Retirement closes admission. Keep the existing execution leases
            // alive until their Agent receipts settle. Revocation or shutdown
            // still aborts this owner (and the JoinSet) through on_dispose_sync.
            while deliveries.workers.join_next().await.is_some() {}
        });
        h.on_dispose_sync(move || handle.abort());
    })
}

// Each activation owns its deliveries. Dropping the JoinSet on unload
// aborts outstanding calls, leaving the journal available to the next owner.
#[derive(Default)]
struct Deliveries {
    workers: tokio::task::JoinSet<()>,
    active: std::collections::HashMap<String, tokio::task::AbortHandle>,
}

async fn tick(
    root: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    deliveries: &mut Deliveries,
    now: i64,
) -> RuntimeResult<()> {
    if let Some(ledger) = &root.ledger {
        root.authority.enter(ledger.as_ref(), host).await?;
    }
    let (view, metas) = root
        .view(owners, host, super::ledger::system_scope(host))
        .await?;
    for item in view.due_schedules(now) {
        let Some(meta) = metas.lock().await.get(&item.id).cloned().filter(|m| {
            !m.purged && !m.owner_tenant_id.trim().is_empty() && m.scope_id == item.scope_id
        }) else {
            continue;
        };
        let p = principal(&meta.owner_tenant_id);
        if !host.is_current() {
            return Err(stale());
        }
        let Ok(binding) = host.bind_execution(&p) else {
            continue;
        };
        let _ = binding.run(claim(root, owners, host, &p, item, now)).await;
    }
    let (view, _) = root
        .view(owners, host, super::ledger::system_scope(host))
        .await?;
    let revision = view.revision.ok_or_else(stale)?;
    while deliveries.workers.try_join_next().is_some() {}
    deliveries.active.retain(|_, task| !task.is_finished());
    for d in revision.pending.values().filter(|d| d.retry_at_ms <= now) {
        if deliveries.active.len() >= 32 {
            break;
        }
        if deliveries.active.contains_key(&d.operation_id) {
            continue;
        }
        if !host.is_current() {
            return Err(stale());
        }
        let p = principal(&d.tenant);
        let Ok(binding) = host.bind_execution(&p) else {
            continue;
        };
        let (root, owners, host) = (root.clone(), owners.clone(), host.clone());
        let id = d.operation_id.clone();
        let task = deliveries.workers.spawn(async move {
            let _ = binding
                .run(deliver(&root, &owners, &host, &p, &id, now))
                .await;
        });
        deliveries.active.insert(d.operation_id.clone(), task);
    }
    Ok(())
}

async fn claim(
    root: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    p: &PrincipalContext,
    item: ManagedSchedule,
    now: i64,
) -> RuntimeResult<()> {
    let (mut view, metas) = root.view(owners, host, &p.tenant_id).await?;
    // Guard the next occurrence using the same revision as the claim.
    // Only terminal Agent receipts remove the preceding delivery.
    if view
        .revision
        .as_ref()
        .ok_or_else(stale)?
        .pending
        .values()
        .any(|d| d.schedule_id == item.id && d.tenant == p.tenant_id)
    {
        return Ok(());
    }
    if root.ledger.as_ref().is_some_and(|ledger| !ledger.shared())
        && delivery::unresolved_legacy(host, &p.tenant_id, &item.id).await?
    {
        return Ok(());
    }
    let guard = metas.lock().await;
    let meta = guard
        .get(&item.id)
        .filter(|m| {
            !m.purged
                && normalize_tenant_id(&m.owner_tenant_id) == p.tenant_id
                && item.scope_id == m.scope_id
        })
        .ok_or_else(stale)?;
    let due = item.next_fire_at_ms.ok_or_else(stale)?;
    let require_existing = !meta.is_tenant_wide();
    let session_created_at_ms = if require_existing {
        let current = session_stamp(host, p, &item.scope_id).await?;
        if meta.session_created_at_ms.is_some_and(|v| v != current) {
            return Err(stale());
        }
        Some(current)
    } else {
        None
    };
    let next = policy::projected(&item.spec, now).map_err(|_| stale())?;
    let input = json!({
        "kind":item.spec.kind_name(),
        "projected_ms":next,
        "now_ms":now,
        "due_ms":due,
        "id":item.id,
        "title":item.title,
        "prompt":item.prompt,
    });
    let response = policy::evaluate(host, p, "schedule.occurrence", input).await?;
    if response.get("next_ms") != Some(&json!(next)) {
        return Err(stale());
    }
    let message = response["message"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(stale)?;
    {
        let mut records = view.records.write().map_err(|_| stale())?;
        let row = records
            .get_mut(&item.id)
            .filter(|r| {
                r.active
                    && r.next_fire_at_ms == Some(due)
                    && r.scope_id == item.scope_id
                    && r.spec == item.spec
            })
            .ok_or_else(stale)?;
        row.next_fire_at_ms = next;
        row.active = next.is_some();
    }
    if !item.prompt.trim().is_empty() {
        let operation_id = format!("sched-{}", uuid::Uuid::new_v4());
        let session_id = if require_existing {
            item.scope_id.clone()
        } else {
            format!("sched-{}", item.id)
        };
        view.revision.as_mut().ok_or_else(stale)?.pending.insert(
            operation_id.clone(),
            Delivery {
                operation_id,
                tenant: p.tenant_id.clone(),
                schedule_id: item.id.clone(),
                session_id,
                due_ms: due,
                require_existing,
                session_created_at_ms,
                title: item.title.clone(),
                message: message.to_owned(),
                cancelled: false,
                received: false,
                retry_at_ms: now,
            },
        );
    }
    if !view.persist(&guard, host, &p.tenant_id, None).await? {
        return Err(stale());
    }
    if item.prompt.trim().is_empty() {
        host.events_publish(p,TOPIC_SCHEDULE_FIRED,json!({"schedule_id":item.id,"session_id":item.scope_id,"title":item.title,"due_ms":due,"confirmed":true})).await?;
    }
    Ok(())
}

async fn deliver(
    root: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    p: &PrincipalContext,
    id: &str,
    now: i64,
) -> RuntimeResult<()> {
    let (mut view, metas) = root.view(owners, host, &p.tenant_id).await?;
    let d = view
        .revision
        .as_mut()
        .and_then(|rev| rev.pending.get_mut(id))
        .filter(|d| d.retry_at_ms <= now && d.tenant == p.tenant_id && d.operation_id == id)
        .ok_or_else(stale)?;
    // This short poll lease limits duplicate queries across nodes. Agent CAS,
    // not lease time or an in-memory “sent” flag, guards the actual effect.
    d.retry_at_ms = now.saturating_add(3000);
    let d = d.clone();
    let snapshot = metas.lock().await;
    if !view.persist(&snapshot, host, &p.tenant_id, None).await? {
        return Err(stale());
    }
    drop(snapshot);
    let mut command = json!({"session_id":d.session_id,"operation_id":id,"require_existing":d.require_existing,"session_created_at_ms":d.session_created_at_ms,"query_only":true});
    let mut reply = host
        .events_request_to(
            p,
            AGENT_RUNTIME_PLUGIN_ID,
            TOPIC_AGENT_CMD_SEND,
            command.clone(),
        )
        .await?;
    let decision = classify(host, p, &d, &reply).await?;
    if decision == "send" && !d.cancelled && !d.received {
        if d.require_existing
            && Some(session_stamp(host, p, &d.session_id).await?) != d.session_created_at_ms
        {
            return Err(stale());
        }
        let (latest, _) = root.view(owners, host, &p.tenant_id).await?;
        if !host.is_current()
            || !latest
                .revision
                .as_ref()
                .and_then(|rev| rev.pending.get(id))
                .is_some_and(|row| {
                    !row.cancelled && !row.received && row.retry_at_ms == d.retry_at_ms
                })
        {
            return Err(stale());
        }
        command["query_only"] = json!(false);
        command["message"] = json!(d.message);
        reply = host
            .events_request_to(p, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_SEND, command)
            .await?;
    }
    let final_action = classify(host, p, &d, &reply).await?;
    let cancelled = final_action == "send" && d.cancelled && !d.received;
    if final_action == "send" && !cancelled {
        return Err(stale());
    }
    let confirmed = reply["status"] == "completed";
    let status = if cancelled {
        json!("cancelled")
    } else {
        reply["status"].clone()
    };
    let receipt = json!({"code":reply["failure"]["code"],"revision":reply["revision"],"tenant":d.tenant,"schedule_id":d.schedule_id,"session_id":d.session_id,"due_ms":d.due_ms,"operation_id":id,"status":status});
    for _ in 0..8 {
        let (mut latest, metas) = root.view(owners, host, &p.tenant_id).await?;
        let revision = latest.revision.as_mut().ok_or_else(stale)?;
        if revision.pending.get(id).is_none_or(|row| {
            row.schedule_id != d.schedule_id
                || row.due_ms != d.due_ms
                || row.tenant != d.tenant
                || row.session_id != d.session_id
                || row.retry_at_ms != d.retry_at_ms
        }) {
            return Err(stale());
        }
        if final_action == "done" || cancelled {
            let finished = revision.pending.remove(id).ok_or_else(stale)?;
            revision
                .failures
                .record(&finished, status.as_str().ok_or_else(stale)?);
        } else {
            let row = revision.pending.get_mut(id).ok_or_else(stale)?;
            if row.received {
                return Ok(());
            }
            row.received = true;
        }
        let guard = metas.lock().await;
        if latest
            .persist(
                &guard,
                host,
                &p.tenant_id,
                Some((id.to_owned(), receipt.to_string())),
            )
            .await?
        {
            if final_action == "done" {
                host.events_publish(p,TOPIC_SCHEDULE_FIRED,json!({"schedule_id":d.schedule_id,"session_id":d.session_id,"title":d.title,"due_ms":d.due_ms,"confirmed":confirmed,"operation_id":id})).await?;
            }
            return Ok(());
        }
    }
    Err(stale())
}

async fn classify(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    d: &Delivery,
    r: &Value,
) -> RuntimeResult<String> {
    if r["operation_id"] != d.operation_id || r["session_id"] != d.session_id {
        return Err(stale());
    }
    let result = policy::evaluate(
        host,
        p,
        "schedule.receipt",
        json!({"session_id":d.session_id,"operation_id":d.operation_id,"receipt":r}),
    )
    .await?;
    let action = result["action"].as_str().ok_or_else(stale)?;
    match (action, r["status"].as_str()) {
        ("send", Some("not_found"))
        | ("done", Some("completed" | "failed" | "rejected" | "cancelled"))
        | (
            "wait",
            Some("unknown" | "pending" | "accepted" | "running" | "awaiting_user" | "cancelling"),
        ) => Ok(action.to_owned()),
        _ => Err(stale()),
    }
}
