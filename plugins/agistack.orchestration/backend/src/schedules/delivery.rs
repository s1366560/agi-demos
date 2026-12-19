//! Administrator recovery view. Legacy notices have no operation ID and
//! must remain read-only. Journaled operations reconcile in the worker.
use super::*;

const PREFIX: &str = "schedule_unconfirmed:";

#[derive(Serialize, Deserialize)]
struct Notice {
    schedule_id: String,
    session_id: String,
    due_ms: i64,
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
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    journal: Option<&ScopedJournal>,
) -> PluginHttpResponse {
    let mut rows = Vec::new();
    if let Some(j) = journal {
        let Ok(shared) = shared::unconfirmed(host, j, principal).await else {
            return PluginHttpResponse::error(503, "shared schedules unavailable");
        };
        rows = shared;
        if !principal.is_platform_superadmin() {
            return PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store");
        }
    }
    if !principal.is_platform_superadmin() {
        return PluginHttpResponse::error(403, "schedule recovery requires platform administrator");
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
                    })
                }),
        );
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
