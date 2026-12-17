//! Persist a minimal notice before the irreversible SQLite claim. Never replay
//! an uncertain send: the public Agent command has no idempotent receipt key.
use super::*;
use crate::ManagedSchedule;

const PREFIX: &str = "schedule_unconfirmed:";

#[derive(Serialize, Deserialize)]
struct Notice {
    schedule_id: String,
    session_id: String,
    due_ms: i64,
}

pub(super) async fn unconfirmed(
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
    PluginHttpResponse::ok_json(&rows).with_header("Cache-Control", "no-store")
}

pub(super) async fn send(
    host: &ScopedHostApi,
    schedules: &ScheduleService,
    principal: &PrincipalContext,
    tenant_wide: bool,
    item: ManagedSchedule,
    now_ms: i64,
) {
    let Some(due_ms) = item.next_fire_at_ms else {
        return;
    };
    let sid = if tenant_wide {
        format!("sched-{}", item.id)
    } else {
        item.scope_id.clone()
    };
    let key = format!("{PREFIX}{}", uuid::Uuid::new_v4());
    let tenant = &principal.tenant_id;
    let notice = Notice {
        schedule_id: item.id.clone(),
        session_id: sid.clone(),
        due_ms,
    };
    if host.storage_set(tenant, &key, json!(notice)).await.is_err() {
        return;
    }
    if schedules.mark_fired(&item.id, now_ms).is_none() {
        let _ = host.storage_delete(tenant, &key).await;
        return;
    }
    // No notification or other await between the claim and dispatch.
    let confirmed = if item.prompt.trim().is_empty() {
        true
    } else {
        let prompt = format!(
            "[Scheduled Trigger: {}]\n[Occurrence {}@{}]\n{}",
            item.title, item.id, due_ms, item.prompt
        );
        host.events_request(
            principal,
            TOPIC_AGENT_CMD_SEND,
            json!({
                "session_id":sid, "message":prompt, "require_existing":!tenant_wide,
            }),
        )
        .await
        .is_ok_and(|reply| confirmed_reply(&reply, &sid))
    };
    if confirmed {
        let _ = host.storage_delete(tenant, &key).await;
    }
    let _ = host
        .events_publish(
            principal,
            TOPIC_SCHEDULE_FIRED,
            json!({
                "schedule_id":item.id, "session_id":item.scope_id,
                "title":item.title, "due_ms":due_ms, "confirmed":confirmed,
            }),
        )
        .await;
}

fn confirmed_reply(reply: &Value, sid: &str) -> bool {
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
