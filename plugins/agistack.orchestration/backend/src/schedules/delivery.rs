//! Recovery is bound to one tenant, schedule, due instant and operation.
//! Legacy notices remain read-only. Only the worker advances the recurrence.
use super::ledger::Delivery;
use super::*;
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_orchestration_contracts::ScheduleDeliveryNoticeDto as Notice;

pub(super) fn denied_write(reason: impl Into<String>) -> RuntimeError {
    RuntimeError::PermissionDenied {
        plugin: PLUGIN_ID.to_string(),
        capability: format!("{PLUGIN_ID}:write"),
        reason: reason.into(),
    }
}

const PREFIX: &str = "schedule_unconfirmed:";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadView {
    Legacy,
    Attention,
    Review,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Intervention {
    pub schedule_id: String,
    pub due_ms: i64,
    pub operation_id: String,
    pub current_operation_id: Option<String>,
    pub supervision: Value,
}

pub(super) fn project(row: &mut Value, reply: &Value) {
    if row["operation_id"] != reply["operation_id"] || row["session_id"] != reply["session_id"] {
        return;
    }
    row["status"] = reply["status"].clone();
    row["revision"] = reply["revision"].clone();
    row["code"] = reply["failure"]["code"].clone();
    row["actions"] = reply["failure"]["actions"].clone();
    row["supervision_target"] = reply["supervision_target"].clone();
    row["supervision_restriction"] = reply["supervision_restriction"].clone();
    row["reserved_supervision_action"] = reply["reserved_supervision_action"].clone();
    row["current_operation_id"] = reply["current_operation_id"].clone();
}

fn owned(owners: &BTreeMap<String, ScheduleOwnerMeta>, d: &Delivery, p: &PrincipalContext) -> bool {
    d.tenant == p.tenant_id
        && owners.get(&d.schedule_id).is_some_and(|m| {
            m.owner_tenant_id == d.tenant
                && !m.purged
                && m.owner_user_id
                    .as_ref()
                    .map_or_else(|| p.is_platform_superadmin(), |user| user == &p.user_id)
        })
}

async fn local(
    host: &ScopedHostApi,
    d: &Delivery,
    request: Option<&Intervention>,
) -> RuntimeResult<Value> {
    let p = worker::principal(&d.tenant);
    let binding = host.bind_execution(&p)?;
    let command = json!({"session_id":d.session_id,"operation_id":d.operation_id,
        "require_existing":d.require_existing,"session_created_at_ms":d.session_created_at_ms,
        "query_only":true,"supervision":request.map(|r| &r.supervision),
        "current_operation_id":request.and_then(|r| r.current_operation_id.as_deref())});
    binding
        .run(host.events_request_to(&p, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_CMD_SEND, command))
        .await
}

pub(super) async fn intervene(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    req: &PluginHttpRequest,
    journal: Option<&ScopedJournal>,
) -> PluginHttpResponse {
    let p = &req.principal;
    let Ok(input) = req.json_body::<Intervention>() else {
        return PluginHttpResponse::error(400, "invalid intervention");
    };
    if req.body.len() > 32 * 1024
        || !input.supervision.is_object()
        || !host.is_current()
        || host
            .check_principal_permission(p, "agistack.agent-runtime:write")
            .is_err()
    {
        return PluginHttpResponse::error(403, "schedule review denied");
    }
    let stale = || PluginHttpResponse::error(409, "check the original schedule occurrence");
    let result = if let Some(j) = journal {
        shared::intervene(host, j, p, &input).await
    } else {
        let (view, actors) = match schedules.http_view(owners, host, &p.tenant_id).await {
            Ok(v) => v,
            Err(e) => return e,
        };
        let Some(d) = view
            .revision
            .as_ref()
            .and_then(|r| r.pending.get(&input.operation_id))
        else {
            return stale();
        };
        if d.schedule_id != input.schedule_id
            || d.due_ms != input.due_ms
            || d.operation_id != input.operation_id
            || input.supervision["session_id"] != d.session_id
            || !owned(&*actors.lock().await, d, p)
            || !authorize_session_via_bus(host, p, &d.session_id)
                .await
                .is_ok_and(|t| t == d.tenant)
        {
            return stale();
        }
        local(host, d, Some(&input)).await
    };
    match result {
        Ok(reply)
            if reply["operation_id"] == input.operation_id
                && reply["session_id"] == input.supervision["session_id"] =>
        {
            let mut row = json!({"schedule_id":input.schedule_id,"session_id":reply["session_id"],"due_ms":input.due_ms,"operation_id":input.operation_id});
            project(&mut row, &reply);
            PluginHttpResponse::ok_json(&row).with_header("Cache-Control", "no-store")
        }
        _ => stale(),
    }
}

/// Pre-ledger SQLite deliveries have no Agent operation key to query.
/// Never advance their schedule while a possible write is unresolved.
pub(super) async fn unresolved_legacy(
    host: &ScopedHostApi,
    tenant: &str,
    id: &str,
) -> RuntimeResult<bool> {
    for key in host.storage_list(tenant, PREFIX).await? {
        if let Some(raw) = host.storage_get(tenant, &key).await? {
            let row: Notice = serde_json::from_value(raw)
                .map_err(|_| RuntimeError::Other("invalid schedule delivery notice".into()))?;
            if row.schedule_id == id {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) async fn unconfirmed(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    journal: Option<&ScopedJournal>,
    view: ReadView,
) -> PluginHttpResponse {
    let mut rows = Vec::new();
    if let Some(j) = journal {
        let Ok(shared) = shared::unconfirmed(host, j, principal, view).await else {
            return PluginHttpResponse::error(503, "shared schedules unavailable");
        };
        rows = shared;
        if view == ReadView::Review || !principal.is_platform_superadmin() {
            return PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store");
        }
    }
    if view != ReadView::Review {
        if !principal.is_platform_superadmin() {
            return PluginHttpResponse::error(
                403,
                "schedule recovery requires platform administrator",
            );
        }
        let unavailable = || PluginHttpResponse::error(503, "schedule recovery data unavailable");
        let tenant = &principal.tenant_id;
        let Ok(keys) = host.storage_list(tenant, PREFIX).await else {
            return unavailable();
        };
        for key in keys {
            match host.storage_get(tenant, &key).await {
                Ok(Some(raw)) => match serde_json::from_value::<Notice>(raw) {
                    Ok(row) => rows.push(json!(row)),
                    Err(_) => return unavailable(),
                },
                Ok(None) => continue,
                Err(_) => return unavailable(),
            }
        }
        if let Some(revision) = &schedules.revision {
            if view == ReadView::Attention {
                let pending: BTreeSet<_> =
                    revision.pending.values().map(|d| &d.schedule_id).collect();
                for f in revision.failures.notices(tenant) {
                    if pending.contains(&f.schedule_id) {
                        continue;
                    }
                    if let Some(stamp) = f.session_created_at_ms {
                        if worker::session_stamp(host, principal, &f.session_id)
                            .await
                            .ok()
                            != Some(stamp)
                        {
                            continue;
                        }
                    }
                    rows.push(json!(Notice {
                        schedule_id: f.schedule_id.clone(),
                        session_id: f.session_id.clone(),
                        due_ms: f.due_ms,
                        failed: Some(true)
                    }));
                }
            }
            rows.extend(
                revision
                    .pending
                    .values()
                    .filter(|d| d.tenant == *tenant)
                    .map(|d| {
                        json!(Notice {
                            schedule_id: d.schedule_id.clone(),
                            session_id: d.session_id.clone(),
                            due_ms: d.due_ms,
                            failed: None,
                        })
                    }),
            );
        }
        return PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store");
    }
    if let Some(revision) = &schedules.revision {
        let actors = owners.lock().await.clone();
        for d in revision
            .pending
            .values()
            .filter(|d| owned(&actors, d, principal))
        {
            if !authorize_session_via_bus(host, principal, &d.session_id)
                .await
                .is_ok_and(|t| t == d.tenant)
            {
                continue;
            }
            let mut row = json!({"schedule_id":d.schedule_id,"session_id":d.session_id,"due_ms":d.due_ms,"operation_id":d.operation_id});
            if let Ok(reply) = local(host, d, None).await {
                project(&mut row, &reply);
            }
            rows.push(row);
        }
    }
    PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store")
}
pub(super) fn conclusive_failure(reply: &Value, sid: &str) -> bool {
    reply["session_id"] == sid
        && reply["turn"].as_u64().is_some()
        && reply["effect_unconfirmed"] == false
        && matches!(
            reply["reason"].as_str(),
            Some("error" | "aborted" | "refusal" | "max_steps")
        )
}

pub(super) fn confirmed_reply(reply: &Value, sid: &str) -> bool {
    reply["session_id"] == sid && reply["turn"].as_u64().is_some() && reply["reason"] == "completed"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconfirmed_dispatch_is_never_treated_as_a_completed_turn() {
        for invalid in [
            json!({"handled":true}),
            json!({"session_id":"s","reason":"completed"}),
            json!({"turn":1,"session_id":"another","reason":"completed"}),
            json!({"turn":1,"session_id":"s","reason":"aborted"}),
        ] {
            assert!(!confirmed_reply(&invalid, "s"));
        }
        assert!(confirmed_reply(
            &json!({"turn":1,"session_id":"s","reason":"completed"}),
            "s"
        ));
    }
}
