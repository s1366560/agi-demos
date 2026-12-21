//! Older SQLite rows have tenant ownership but no actor. A matching Agent
//! operation and its successful provider result can recover that missing link.
//! The old scheduler stays fenced from the moment PG is selected.
use super::*;

pub(crate) async fn restore_local(
    host: &ScopedHostApi,
    journal: &ScopedJournal,
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    scope: Option<&str>,
) -> RuntimeResult<()> {
    let rows = schedules.due_schedules(i64::MAX);
    if rows.is_empty() {
        return Ok(());
    }
    let Ok(j) = journal.with_permission("agistack.orchestration:write") else {
        return Ok(());
    };
    let p = j.bound_principal()?;
    let mut unresolved = BTreeSet::new();
    let tenant = &p.tenant_id;
    for key in host.storage_list(tenant, "schedule_unconfirmed:").await? {
        if let Some(row) = host.storage_get(tenant, &key).await? {
            unresolved.insert(
                row["schedule_id"]
                    .as_str()
                    .ok_or_else(unavailable)?
                    .to_owned(),
            );
        }
    }
    for mut schedule in rows {
        let sid = schedule.scope_id.clone();
        let old = schedule.id.clone();
        if scope.is_some_and(|s| s != sid)
            || unresolved.contains(&old)
            || is_tenant_schedule_scope(&sid)
        {
            continue;
        }
        let eligible = |m: &ScheduleOwnerMeta| {
            !m.purged && !m.is_tenant_wide() && m.scope_id == sid && m.owner_tenant_id == *tenant
        };
        if !owners.lock().await.get(&old).is_some_and(eligible) {
            continue;
        }
        let Ok(proof) = host
            .events_request_to(
                &p,
                AGENT_RUNTIME_PLUGIN_ID,
                TOPIC_AGENT_CMD_AUTHORIZE,
                json!({
                    "session_id":sid,"legacy_schedule_id":old
                }),
            )
            .await
        else {
            continue;
        };
        if proof["legacy_schedule_owned"] != true
            || proof["tenant_id"] != *tenant
            || proof["session_id"] != sid
        {
            continue;
        }
        let session_identity = proof["session_identity"]
            .as_str()
            .ok_or_else(unavailable)?
            .to_owned();
        let mut guard = owners.lock().await;
        if !guard.get(&old).is_some_and(eligible)
            || !schedules.due_schedules(i64::MAX).iter().any(|s| {
                s.id == old && s.scope_id == sid && s.next_fire_at_ms == schedule.next_fire_at_ms
            })
        {
            continue;
        }
        let id = format!("shared-{old}");
        schedule.id = id.clone();
        let row = Entry {
            schedule,
            session_id: sid.clone(),
            session_identity,
            pending: None,
            operation: None,
            probe_at: None,
            attempts: 0,
            failed_due: None,
        };
        // A crash after this CAS can only leave the local cleanup outstanding.
        // Never reset a newer occurrence or revive a cancelled shared row.
        change(&j, &p, |s| {
            if s.entries.contains_key(&id) {
                return None;
            }
            s.entries.insert(id.clone(), row.clone());
            Some(())
        })
        .await?;
        schedules
            .cancel_schedule(&sid, &old)
            .await
            .map_err(|_| unavailable())?;
        if let Some(meta) = guard.get_mut(&old) {
            meta.purged = true;
        }
        save_schedule_owners(schedules, host, &guard, tenant).await?;
        schedules.evict_ids(&[old]);
    }
    Ok(())
}
