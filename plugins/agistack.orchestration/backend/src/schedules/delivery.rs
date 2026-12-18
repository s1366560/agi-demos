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
    let tenant = &principal.tenant_id;
    // Keep the original occurrence blocked across scheduler restarts when the
    // previous send vanished after a possible write. Include legacy notices.
    let Ok(keys) = host.storage_list(tenant, PREFIX).await else {
        return;
    };
    for key in keys {
        match host.storage_get(tenant, &key).await {
            Ok(Some(row)) if row["schedule_id"] == item.id => return,
            Ok(Some(_)) | Ok(None) => (),
            Err(_) => return,
        }
    }
    // Separate speculative claims: the losing worker must never delete the
    // winner's pending notice.
    let key = format!("{PREFIX}{}:{due_ms}:{}", item.id, uuid::Uuid::new_v4());
    let notice = Notice {
        schedule_id: item.id.clone(),
        session_id: sid.clone(),
        due_ms,
    };
    if host.storage_set(tenant, &key, json!(notice)).await.is_err() {
        return;
    }
    if schedules
        .claim_occurrence(&item.id, due_ms, now_ms)
        .is_none()
    {
        let _ = host.storage_delete(tenant, &key).await;
        return;
    }
    // No notification or other await between the claim and dispatch.
    let (confirmed, settled) = if item.prompt.trim().is_empty() {
        (true, true)
    } else {
        let prompt = format!(
            "[Scheduled Trigger: {}]\n[Occurrence {}@{}]\n{}",
            item.title, item.id, due_ms, item.prompt
        );
        let response = host
            .events_request(
                principal,
                TOPIC_AGENT_CMD_SEND,
                json!({
                    "session_id":sid, "message":prompt, "require_existing":!tenant_wide,
                }),
            )
            .await;
        match response {
            Ok(reply) if confirmed_reply(&reply, &sid) => (true, true),
            Ok(reply) if conclusive_failure(&reply, &sid) => (false, true),
            _ => (false, false),
        }
    };
    if settled {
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
