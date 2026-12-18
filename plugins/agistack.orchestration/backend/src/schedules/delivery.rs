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

pub(super) async fn unconfirmed(
    schedules: &ScheduleService,
    host: &ScopedHostApi,
    principal: &PrincipalContext,
) -> PluginHttpResponse {
    if !principal.is_platform_superadmin() {
        return PluginHttpResponse::error(403, "schedule recovery requires platform administrator");
    }
    let unavailable = || PluginHttpResponse::error(503, "schedule recovery data unavailable");
    let tenant = &principal.tenant_id;
    let Ok(keys) = host.storage_list(tenant, PREFIX).await else {
        return unavailable();
    };
    let mut rows = vec![];
    for key in keys {
        match host.storage_get(tenant, &key).await {
            Ok(Some(raw)) => match serde_json::from_value::<Notice>(raw) {
                Ok(row) => rows.push(row),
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
                .map(|d| Notice {
                    schedule_id: d.schedule_id.clone(),
                    session_id: d.session_id.clone(),
                    due_ms: d.due_ms,
                }),
        );
    }
    PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store")
}
