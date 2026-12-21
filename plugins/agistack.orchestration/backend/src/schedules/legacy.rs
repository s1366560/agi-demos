//! Old HTTP writes recorded a placeholder tenant and no actor. Never dispatch
//! from that data alone. Require administrator confirmation and reauthorize the
//! selected session against the same tenant as the original KV partition.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Claim {
    id: String,
    session_id: String,
    created_at_ms: i64,
    activate: bool,
}

pub(crate) async fn handle(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
    journal: Option<ScopedJournal>,
) -> PluginHttpResponse {
    response(schedules, owners, host, req, journal)
        .await
        .with_header("Cache-Control", "no-store")
}

async fn response(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
    journal: Option<ScopedJournal>,
) -> PluginHttpResponse {
    let p = &req.principal;
    if !p.is_platform_superadmin() {
        return PluginHttpResponse::error(
            403,
            "legacy schedule review requires platform administrator",
        );
    }
    // The old Cloud SQLite file has no trustworthy project binding. Do
    // not enqueue or import these rows. Only an operator may export them.
    if req.method == "GET" && req.query_param("export") == Some("local") {
        if host
            .require_capability(&p.tenant_id, "storage:kv:self")
            .is_err()
        {
            return PluginHttpResponse::error(403, "legacy schedule export denied");
        }
        return match schedules.store.as_ref().map(|s| s.load_schedules()) {
            Some(Ok(rows)) => PluginHttpResponse::ok_json(&rows),
            _ => PluginHttpResponse::error(503, "legacy schedule data unavailable"),
        };
    }
    let rows = match host.storage_get(&p.tenant_id, "schedules:v1").await {
        Ok(Some(Value::Array(rows))) => rows,
        Ok(None) => Vec::new(),
        _ => return PluginHttpResponse::error(503, "legacy schedules unavailable"),
    };
    if req.method == "GET" {
        return PluginHttpResponse::ok_json(&rows);
    }
    let claim: Claim = match req.json_body() {
        Ok(body) => body,
        Err(_) => return PluginHttpResponse::error(400, "invalid legacy schedule confirmation"),
    };
    let scope = claim.session_id.as_str();
    if !claim.activate
        || claim.id.is_empty()
        || validate_session_id(scope).is_err()
        || is_tenant_schedule_scope(scope)
    {
        return PluginHttpResponse::error(400, "confirm activation for an existing session");
    }
    let mut matches = rows.iter().filter(|row| row["id"] == claim.id);
    let Some(row) = matches.next() else {
        return PluginHttpResponse::error(404, "legacy schedule unavailable");
    };
    if matches.next().is_some()
        || row["created_at_ms"] != claim.created_at_ms
        || row["enabled"] != true
    {
        return PluginHttpResponse::error(409, "stale or inactive legacy schedule");
    }
    if (row["scope_id"] != "default" && row["scope_id"] != scope)
        || (row["owner_tenant_id"] != "default" && row["owner_tenant_id"] != p.tenant_id)
        || !authorize_session_via_bus(&host, p, scope)
            .await
            .is_ok_and(|owner| owner == p.tenant_id)
    {
        return PluginHttpResponse::error(403, "session unavailable for this legacy schedule");
    }
    let (schedules, owners) = match schedules
        .http_view(&owners, &host, &req.principal.tenant_id)
        .await
    {
        Ok(v) => v,
        Err(e) => return e,
    };
    let payload = match legacy_payload(row) {
        Some(payload) => payload,
        None => {
            return PluginHttpResponse::error(
                422,
                "review and recreate unsupported legacy schedule",
            )
        }
    };
    if let Some(j) = journal {
        return match shared::claim_reviewed(
            &schedules, &host, &j, &owners, scope, &claim.id, payload,
        )
        .await
        {
            Ok(item) => PluginHttpResponse::ok_json(&item),
            Err(_) => {
                PluginHttpResponse::error(409, "legacy schedule unavailable or already assigned")
            }
        };
    }
    let meta = ScheduleOwnerMeta {
        session_created_at_ms: None,
        owner_tenant_id: p.tenant_id.clone(),
        owner_user_id: Some(p.user_id.clone()),
        scope_id: scope.into(),
        tenant_wide: Some(false),
        purged: false,
        legacy_id: Some(claim.id),
    };
    let info = match insert_owned(&schedules, &owners, &host, meta, payload).await {
        Ok(info) => info,
        Err(_) => {
            return PluginHttpResponse::error(
                409,
                "legacy schedule unavailable or already assigned",
            )
        }
    };
    if let Err(error) = verify_session_schedule_or_rollback(
        &schedules,
        &owners,
        &host,
        p,
        scope,
        &info.id,
        &p.tenant_id,
    )
    .await
    {
        return error;
    }
    PluginHttpResponse::ok_json(&info)
}

fn legacy_payload(row: &Value) -> Option<Value> {
    let name = row["name"].as_str().filter(|s| !s.trim().is_empty())?;
    let prompt = row["prompt"].as_str().filter(|s| !s.trim().is_empty())?;
    let spec = &row["spec"];
    if serde_json::from_value::<agistack_schedule::ScheduleSpec>(spec.clone()).is_ok() {
        return Some(json!({"title":name, "prompt":prompt, "spec":spec}));
    }
    // A missing or malformed interval must never silently become an every-5m job.
    let (kind, key) = match spec["kind"].as_str()? {
        "after" => ("after", "after_seconds"),
        "every" => ("every", "every_seconds"),
        _ => return None,
    };
    let seconds = spec[key]
        .as_u64()
        .filter(|n| *n > 0 && *n <= i32::MAX as u64)?;
    Some(json!({"title":name,"prompt":prompt,"kind":kind,(key):seconds}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_schedule_never_defaults_to_recurring_execution() {
        for spec in [
            json!({}),
            json!({"kind":"every"}),
            json!({"kind":"after","after_seconds":"30"}),
        ] {
            assert!(legacy_payload(&json!({"name":"a","prompt":"b","spec":spec})).is_none());
        }
        let payload = legacy_payload(
            &json!({"name":"a","prompt":"b","spec":{"kind":"after","after_seconds":30}}),
        )
        .unwrap();
        assert_eq!(payload["after_seconds"], 30);
    }
}
