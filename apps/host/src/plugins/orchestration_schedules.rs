//! Tenant-isolated schedule ownership, namespaced scope resolution, serialized
//! KV persistence, background scheduler loop, and HTTP/tool schedule handlers
//! for `agistack.orchestration`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use agistack_core::ports::SchedulePort;
use agistack_harness::event_contracts::{TOPIC_AGENT_CMD_SEND, TOPIC_SCHEDULE_FIRED};
use agistack_harness::ScheduleService;
use agistack_runtime::{
    EventEnvelope, PluginHttpRequest, PluginHttpResponse, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::agent_runtime_auth::{
    authorize_session_via_bus, normalize_tenant_id, validate_session_id,
};
use super::orchestration::PLUGIN_ID;

pub(super) const SCHEDULE_OWNERS_KEY: &str = "schedule_owners";
pub(super) const TENANT_SCOPE_PREFIX: &str = "tenant:";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ScheduleOwnerMeta {
    pub(super) owner_tenant_id: String,
    pub(super) scope_id: String,
    #[serde(default)]
    pub(super) purged: bool,
    #[serde(default)]
    pub(super) tenant_wide: Option<bool>,
}

impl ScheduleOwnerMeta {
    pub(super) fn is_tenant_wide(&self) -> bool {
        self.tenant_wide
            .unwrap_or_else(|| is_tenant_schedule_scope(&self.scope_id))
    }
}

pub(super) type ScheduleOwnersMap = Arc<Mutex<BTreeMap<String, ScheduleOwnerMeta>>>;

pub(super) fn tenant_schedule_scope(tenant_id: &str) -> String {
    format!("{TENANT_SCOPE_PREFIX}{}", normalize_tenant_id(tenant_id))
}

pub(super) fn is_tenant_schedule_scope(scope_id: &str) -> bool {
    scope_id
        .as_bytes()
        .get(..TENANT_SCOPE_PREFIX.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(TENANT_SCOPE_PREFIX.as_bytes()))
}

fn validate_schedule_scope(raw: &str) -> Result<String, &'static str> {
    if raw.is_empty() || raw != raw.trim() || raw.chars().any(char::is_control) {
        return Err(
            "scope must not be empty, contain control characters, or have leading/trailing whitespace",
        );
    }
    if let Some(inner) = raw.strip_prefix(TENANT_SCOPE_PREFIX) {
        if inner.is_empty() || inner != inner.trim() || inner.chars().any(char::is_control) {
            return Err(
                "tenant schedule scope must have a non-empty, trimmed tenant_id without control characters",
            );
        }
        return Ok(format!("{TENANT_SCOPE_PREFIX}{inner}"));
    }
    if is_tenant_schedule_scope(raw) {
        return Err("tenant schedule scope must use lowercase prefix 'tenant:'");
    }
    validate_session_id(raw)
        .map(str::to_string)
        .map_err(|_| "invalid schedule scope")
}

pub(super) fn is_schedule_purged(
    owners: &BTreeMap<String, ScheduleOwnerMeta>,
    schedule_id: &str,
) -> bool {
    owners.get(schedule_id).is_some_and(|m| m.purged)
}

pub(super) fn is_schedule_owned_by(
    owners: &BTreeMap<String, ScheduleOwnerMeta>,
    schedule_id: &str,
    caller_tenant: &str,
) -> bool {
    owners
        .get(schedule_id)
        .is_some_and(|m| !m.purged && normalize_tenant_id(&m.owner_tenant_id) == caller_tenant)
}

pub(super) fn is_schedule_owned_by_in_scope(
    owners: &BTreeMap<String, ScheduleOwnerMeta>,
    schedule_id: &str,
    caller_tenant: &str,
    scope_id: &str,
) -> bool {
    owners.get(schedule_id).is_some_and(|m| {
        !m.purged
            && m.scope_id == scope_id
            && normalize_tenant_id(&m.owner_tenant_id) == caller_tenant
    })
}

fn denied_write(reason: impl Into<String>) -> RuntimeError {
    RuntimeError::PermissionDenied {
        plugin: PLUGIN_ID.to_string(),
        capability: format!("{PLUGIN_ID}:write"),
        reason: reason.into(),
    }
}

fn principal_from_envelope(env: &EventEnvelope) -> PrincipalContext {
    let tenant_id = normalize_tenant_id(&env.tenant_id);
    if env.caller_superadmin {
        PrincipalContext {
            tenant_id,
            user_id: env.user_id.clone(),
            email: String::new(),
            role: "superadmin".to_string(),
            permissions: BTreeSet::from(["*".to_string()]),
            auth_method: "system".to_string(),
        }
    } else {
        PrincipalContext {
            tenant_id,
            user_id: env.user_id.clone(),
            email: String::new(),
            role: "member".to_string(),
            permissions: BTreeSet::from([
                "agistack.agent-runtime:read".to_string(),
                "agistack.agent-runtime:write".to_string(),
            ]),
            auth_method: "event_bus".to_string(),
        }
    }
}

pub(super) async fn save_schedule_owners(
    host: &ScopedHostApi,
    map: &BTreeMap<String, ScheduleOwnerMeta>,
) {
    if let Ok(val) = serde_json::to_value(map) {
        let _ = host.storage_set("default", SCHEDULE_OWNERS_KEY, val).await;
    }
}

pub(super) async fn hydrate_schedule_owners(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
) {
    if let Ok(Some(val)) = host.storage_get("default", SCHEDULE_OWNERS_KEY).await {
        if let Ok(loaded) = serde_json::from_value::<BTreeMap<String, ScheduleOwnerMeta>>(val) {
            let purged_ids: Vec<String> = loaded
                .iter()
                .filter(|(_, m)| m.purged)
                .map(|(id, _)| id.clone())
                .collect();
            schedules.evict_ids(&purged_ids);
            *owners.lock().await = loaded;
        }
    }
}

fn should_purge_session_schedule(
    meta: &ScheduleOwnerMeta,
    sid: &str,
    deleted_tenant: &str,
) -> bool {
    !meta.purged
        && !meta.is_tenant_wide()
        && meta.scope_id == sid
        && normalize_tenant_id(&meta.owner_tenant_id) == deleted_tenant
}

/// Purge ONLY session-scoped schedules belonging to `(sid, deleted_tenant)` while
/// preserving tenant-wide schedules (`tenant:*` / `tenant_wide = true`) even if a
/// deleted session happened to share the tenant's name.
pub(super) async fn purge_session_schedules(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    sid: &str,
    deleted_tenant: &str,
) {
    let mut guard = owners.lock().await;
    let mut to_purge = Vec::new();
    for (id, meta) in guard.iter_mut() {
        if should_purge_session_schedule(meta, sid, deleted_tenant) {
            meta.purged = true;
            to_purge.push(id.clone());
        }
    }
    for id in &to_purge {
        let _ = schedules.purge_schedule(sid, id);
    }
    if !to_purge.is_empty() {
        save_schedule_owners(host, &guard).await;
    }
}

/// Atomically tombstone, evict, cancel in SQLite, and persist `schedule_owners`
/// under the `schedule_owners` mutex when a concurrent delete or cross-tenant
/// reclaim invalidates a just-created session-scoped schedule.
pub(super) async fn rollback_schedule(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    scope_id: &str,
    schedule_id: &str,
    owner_tenant: &str,
) {
    let mut guard = owners.lock().await;
    if let Some(meta) = guard.get_mut(schedule_id) {
        meta.purged = true;
    } else {
        guard.insert(
            schedule_id.to_string(),
            ScheduleOwnerMeta {
                owner_tenant_id: owner_tenant.to_string(),
                scope_id: scope_id.to_string(),
                purged: true,
                tenant_wide: Some(false),
            },
        );
    }
    let _ = schedules.purge_schedule(scope_id, schedule_id);
    save_schedule_owners(host, &guard).await;
}

async fn create_and_record_schedule(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    scope: &str,
    owner_tenant: &str,
    tenant_wide: bool,
    payload: Value,
) -> Result<agistack_core::ports::ScheduledTriggerInfo, String> {
    let mut guard = owners.lock().await;
    let info = schedules
        .create_schedule(scope, payload)
        .await
        .map_err(|e| e.to_string())?;
    guard.insert(
        info.id.clone(),
        ScheduleOwnerMeta {
            owner_tenant_id: owner_tenant.to_string(),
            scope_id: scope.to_string(),
            purged: false,
            tenant_wide: Some(tenant_wide),
        },
    );
    save_schedule_owners(host, &guard).await;
    Ok(info)
}

async fn verify_session_schedule_or_rollback(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    scope: &str,
    schedule_id: &str,
    owner_tenant: &str,
) -> Result<(), PluginHttpResponse> {
    match authorize_session_via_bus(host, principal, scope).await {
        Ok(cur) if cur == owner_tenant => Ok(()),
        Ok(_) => {
            rollback_schedule(schedules, owners, host, scope, schedule_id, owner_tenant).await;
            Err(PluginHttpResponse::error(
                403,
                format!("cross-tenant access denied for session '{scope}'"),
            ))
        }
        Err(resp) => {
            rollback_schedule(schedules, owners, host, scope, schedule_id, owner_tenant).await;
            Err(resp)
        }
    }
}

/// Handle `schedule_create`, `schedule_list`, and `schedule_cancel` EventBus tool
/// invocations with strict `schedule_owners` tenant enforcement and post-write
/// rollback against concurrent session delete / cross-tenant reclaim.
pub(super) async fn handle_schedule_tool(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    env: &EventEnvelope,
    name: &str,
    sid: &str,
    args: Value,
) -> RuntimeResult<String> {
    let caller_tenant = normalize_tenant_id(&env.tenant_id);
    match name {
        "schedule_list" => {
            let list = schedules
                .list_schedules(sid)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            let guard = owners.lock().await;
            let filtered: Vec<_> = list
                .into_iter()
                .filter(|item| {
                    if env.caller_superadmin {
                        !is_schedule_purged(&guard, &item.id)
                    } else {
                        is_schedule_owned_by(&guard, &item.id, &caller_tenant)
                    }
                })
                .collect();
            Ok(serde_json::to_string(&filtered).unwrap_or_else(|_| "[]".into()))
        }
        "schedule_cancel" => {
            let schedule_id = args
                .get("schedule_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| RuntimeError::Other("missing schedule_id".into()))?;
            let guard = owners.lock().await;
            let allowed = if env.caller_superadmin {
                !is_schedule_purged(&guard, schedule_id)
            } else {
                is_schedule_owned_by_in_scope(&guard, schedule_id, &caller_tenant, sid)
            };
            if !allowed {
                return Err(denied_write(format!(
                    "cross-tenant or unowned cancel denied for schedule '{schedule_id}'"
                )));
            }
            let cancelled = schedules
                .cancel_schedule(sid, schedule_id)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            Ok(json!({ "cancelled": cancelled }).to_string())
        }
        "schedule_create" => {
            if is_tenant_schedule_scope(sid) {
                return Err(denied_write(format!(
                    "reserved tenant schedule scope '{sid}' is not allowed for session tool schedule_create"
                )));
            }
            let caller = principal_from_envelope(env);
            let map_auth = |r: PluginHttpResponse| {
                if r.status == 403 {
                    denied_write(format!(
                        "cross-tenant schedule creation denied for session '{sid}'"
                    ))
                } else {
                    RuntimeError::Other(format!(
                        "schedule creation rejected for session '{sid}' (status {})",
                        r.status
                    ))
                }
            };
            let owner = authorize_session_via_bus(host, &caller, sid)
                .await
                .map_err(map_auth)?;
            let created =
                create_and_record_schedule(schedules, owners, host, sid, &owner, false, args)
                    .await
                    .map_err(RuntimeError::Other)?;
            verify_session_schedule_or_rollback(
                schedules,
                owners,
                host,
                &caller,
                sid,
                &created.id,
                &owner,
            )
            .await
            .map_err(map_auth)?;
            Ok(serde_json::to_string(&created).unwrap_or_default())
        }
        other => Err(RuntimeError::Other(format!(
            "unknown schedule tool: {other}"
        ))),
    }
}

/// Resolve `(scope_id, owner_tenant_id, is_session_scoped)` for `POST /schedules`.
async fn resolve_create_scope(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    raw_scope: Option<&str>,
) -> Result<(String, String, bool), PluginHttpResponse> {
    let caller_tenant = normalize_tenant_id(&principal.tenant_id);
    let caller_ns = tenant_schedule_scope(&caller_tenant);
    let Some(raw) = raw_scope else {
        return Ok((caller_ns, caller_tenant, false));
    };
    let valid = validate_schedule_scope(raw).map_err(|e| PluginHttpResponse::error(400, e))?;
    if is_tenant_schedule_scope(&valid) {
        if principal.is_platform_superadmin() {
            let target =
                normalize_tenant_id(valid.strip_prefix(TENANT_SCOPE_PREFIX).unwrap_or(&valid));
            return Ok((tenant_schedule_scope(&target), target, false));
        }
        if valid == caller_ns {
            return Ok((caller_ns, caller_tenant, false));
        }
        return Err(PluginHttpResponse::error(
            403,
            "cross-tenant access denied for schedule scope_id",
        ));
    }
    if valid == caller_tenant {
        return match authorize_session_via_bus(host, principal, &valid).await {
            Ok(owner) if owner == caller_tenant => Ok((valid, owner, true)),
            _ => Ok((caller_ns, caller_tenant, false)),
        };
    }
    if principal.is_platform_superadmin() {
        return match authorize_session_via_bus(host, principal, &valid).await {
            Ok(owner) => Ok((valid, owner, true)),
            Err(resp) if resp.status == 400 => Err(resp),
            Err(_) => Ok((valid, caller_tenant, false)),
        };
    }
    match authorize_session_via_bus(host, principal, &valid).await {
        Ok(owner) => Ok((valid, owner, true)),
        Err(resp) if resp.status == 400 => Err(resp),
        Err(_) => Err(PluginHttpResponse::error(
            403,
            "cross-tenant access denied for schedule scope_id",
        )),
    }
}

async fn authorize_scope_session(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    scope: &str,
    deny_msg: &str,
) -> Result<String, PluginHttpResponse> {
    match authorize_session_via_bus(host, principal, scope).await {
        Ok(owner) => Ok(owner),
        Err(resp) if resp.status == 400 => Err(resp),
        Err(_) => Err(PluginHttpResponse::error(403, deny_msg)),
    }
}

fn superadmin_schedule_visible(
    sc: &str,
    meta: Option<&ScheduleOwnerMeta>,
    caller_tenant: &str,
    caller_ns: &str,
    requested: Option<&str>,
) -> bool {
    if meta.is_some_and(|m| m.purged) {
        return false;
    }
    let wide_for = |target: &str| {
        meta.is_none_or(|m| m.is_tenant_wide() && normalize_tenant_id(&m.owner_tenant_id) == target)
    };
    match requested {
        None => (sc == caller_ns || sc == caller_tenant) && wide_for(caller_tenant),
        Some(s) if is_tenant_schedule_scope(s) => {
            let target = normalize_tenant_id(s.strip_prefix(TENANT_SCOPE_PREFIX).unwrap_or(s));
            sc == s && wide_for(&target)
        }
        Some(s) if s == caller_tenant => sc == s || (sc == caller_ns && wide_for(caller_tenant)),
        Some(s) => sc == s,
    }
}

pub(super) async fn handle_list_schedules(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
) -> PluginHttpResponse {
    let caller_tenant = normalize_tenant_id(&req.principal.tenant_id);
    let caller_ns = tenant_schedule_scope(&caller_tenant);
    let raw_scope = req.query_param("scope");

    if req.principal.is_platform_superadmin() {
        let requested = match raw_scope {
            None => None,
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => match validate_schedule_scope(raw) {
                Ok(v) => Some(v),
                Err(e) => return PluginHttpResponse::error(400, e),
            },
        };
        let all = match schedules.list_all_schedules() {
            Ok(v) => v,
            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
        };
        let guard = owners.lock().await;
        let filtered: Vec<_> = all
            .into_iter()
            .filter(|(sc, item)| {
                superadmin_schedule_visible(
                    sc,
                    guard.get(&item.id),
                    &caller_tenant,
                    &caller_ns,
                    requested.as_deref(),
                )
            })
            .map(|(_, item)| item)
            .collect();
        return PluginHttpResponse::ok_json(&filtered);
    }

    let valid_scope = match raw_scope {
        None => None,
        Some(raw) => match validate_schedule_scope(raw) {
            Ok(v) => Some(v),
            Err(e) => return PluginHttpResponse::error(400, e),
        },
    };
    if valid_scope.is_none() || valid_scope.as_deref() == Some(caller_tenant.as_str()) {
        let all = match schedules.list_all_schedules() {
            Ok(v) => v,
            Err(e) => return PluginHttpResponse::error(500, e.to_string()),
        };
        let guard = owners.lock().await;
        let out: Vec<_> = all
            .into_iter()
            .filter(|(_, i)| is_schedule_owned_by(&guard, &i.id, &caller_tenant))
            .map(|(_, i)| i)
            .collect();
        return PluginHttpResponse::ok_json(&out);
    }
    let sc = valid_scope.as_deref().unwrap();
    if is_tenant_schedule_scope(sc) && sc != caller_ns {
        return PluginHttpResponse::error(403, "cross-tenant access denied for schedule scope");
    }
    if sc != caller_ns {
        if let Err(resp) = authorize_scope_session(
            &host,
            &req.principal,
            sc,
            "cross-tenant access denied for schedule scope",
        )
        .await
        {
            return resp;
        }
    }
    let list = match schedules.list_schedules(sc).await {
        Ok(v) => v,
        Err(e) => return PluginHttpResponse::error(500, e.to_string()),
    };
    let guard = owners.lock().await;
    let out: Vec<_> = list
        .into_iter()
        .filter(|i| is_schedule_owned_by(&guard, &i.id, &caller_tenant))
        .collect();
    PluginHttpResponse::ok_json(&out)
}

pub(super) async fn handle_create_schedule(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
) -> PluginHttpResponse {
    let body = match req.json_value() {
        Ok(v) => v,
        Err(e) => return PluginHttpResponse::error(400, e),
    };
    let requested = match body.get("scope_id") {
        Some(Value::String(raw)) => Some(raw.as_str()),
        Some(Value::Null) | None => None,
        Some(_) => return PluginHttpResponse::error(400, "scope_id must be a string"),
    };
    let (scope, owner_tenant, is_session_scoped) =
        match resolve_create_scope(&host, &req.principal, requested).await {
            Ok(tuple) => tuple,
            Err(resp) => return resp,
        };
    let created = match create_and_record_schedule(
        &schedules,
        &owners,
        &host,
        &scope,
        &owner_tenant,
        !is_session_scoped,
        body,
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return PluginHttpResponse::error(400, e),
    };
    if is_session_scoped {
        if let Err(resp) = verify_session_schedule_or_rollback(
            &schedules,
            &owners,
            &host,
            &req.principal,
            &scope,
            &created.id,
            &owner_tenant,
        )
        .await
        {
            return resp;
        }
    }
    PluginHttpResponse::ok_json(&created)
}

pub(super) async fn handle_delete_schedule(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
) -> PluginHttpResponse {
    let id = req.param("id").unwrap_or("").trim();
    if id.is_empty() {
        return PluginHttpResponse::error(400, "schedule id is required");
    }
    let caller_tenant = normalize_tenant_id(&req.principal.tenant_id);
    let meta = owners.lock().await.get(id).cloned();
    let scope = if let Some(m) = meta {
        if !req.principal.is_platform_superadmin()
            && normalize_tenant_id(&m.owner_tenant_id) != caller_tenant
        {
            return PluginHttpResponse::error(
                403,
                format!("cross-tenant delete denied for schedule '{id}'"),
            );
        }
        if m.purged {
            return PluginHttpResponse::ok_json(&json!({ "id": id, "cancelled": false }));
        }
        m.scope_id
    } else if req.principal.is_platform_superadmin() {
        match req.query_param("scope") {
            Some(raw) if !raw.trim().is_empty() => match validate_schedule_scope(raw) {
                Ok(v) => v,
                Err(e) => return PluginHttpResponse::error(400, e),
            },
            _ => tenant_schedule_scope(&caller_tenant),
        }
    } else {
        if let Some(raw) = req.query_param("scope") {
            let valid = match validate_schedule_scope(raw) {
                Ok(v) => v,
                Err(e) => return PluginHttpResponse::error(400, e),
            };
            let caller_ns = tenant_schedule_scope(&caller_tenant);
            if valid != caller_tenant && valid != caller_ns {
                let deny = format!("cross-tenant access denied for schedule '{id}'");
                if is_tenant_schedule_scope(&valid) {
                    return PluginHttpResponse::error(403, deny);
                }
                if let Err(resp) =
                    authorize_scope_session(&host, &req.principal, &valid, &deny).await
                {
                    return resp;
                }
            }
        }
        return PluginHttpResponse::ok_json(&json!({ "id": id, "cancelled": false }));
    };
    match schedules.cancel_schedule(&scope, id).await {
        Ok(cancelled) => PluginHttpResponse::ok_json(&json!({ "id": id, "cancelled": cancelled })),
        Err(e) => PluginHttpResponse::error(400, e.to_string()),
    }
}

pub(super) fn spawn_scheduler_loop(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: &ScopedHostApi,
) {
    let host_bg = host.clone();
    let interval_secs = host
        .settings_get()
        .get("poll_interval_secs")
        .and_then(Value::as_u64)
        .unwrap_or(1)
        .clamp(1, 300);
    let handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
        loop {
            ticker.tick().await;
            let now_ms = chrono::Utc::now().timestamp_millis();
            for item in schedules.due_schedules(now_ms) {
                let (owner_tenant, tenant_wide) = {
                    let guard = owners.lock().await;
                    match guard.get(&item.id) {
                        Some(m) if m.purged => continue,
                        Some(m) => (normalize_tenant_id(&m.owner_tenant_id), m.is_tenant_wide()),
                        None => (
                            "default".into(),
                            item.scope_id.is_empty() || is_tenant_schedule_scope(&item.scope_id),
                        ),
                    }
                };
                if schedules.mark_fired(&item.id, now_ms).is_none() {
                    continue;
                }
                let principal = PrincipalContext {
                    tenant_id: owner_tenant,
                    user_id: "scheduler".into(),
                    email: String::new(),
                    role: "member".into(),
                    permissions: BTreeSet::from([
                        "agistack.agent-runtime:read".into(),
                        "agistack.agent-runtime:write".into(),
                    ]),
                    auth_method: "schedule".into(),
                };
                let _ = host_bg
                    .events_publish(
                        &principal,
                        TOPIC_SCHEDULE_FIRED,
                        json!({
                            "schedule_id": item.id,
                            "session_id": item.scope_id,
                            "title": item.title,
                        }),
                    )
                    .await;
                if !item.prompt.trim().is_empty() {
                    let (sid, require_existing) = if tenant_wide {
                        (format!("sched-{}", item.id), false)
                    } else {
                        (item.scope_id.clone(), true)
                    };
                    let prompt = format!("[Scheduled Trigger: {}]\n{}", item.title, item.prompt);
                    let _ = host_bg
                        .events_request(
                            &principal,
                            TOPIC_AGENT_CMD_SEND,
                            json!({
                                "session_id": sid,
                                "message": prompt,
                                "require_existing": require_existing,
                            }),
                        )
                        .await;
                }
            }
        }
    });
    host.on_dispose_sync(move || handle.abort());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defect16_schedule_scope_purge_and_superadmin_filter_defense_in_depth() {
        for ok in ["tenant:tenant-a", "sess-1", "tenant-a"] {
            assert_eq!(validate_schedule_scope(ok).as_deref(), Ok(ok));
        }
        let bad = ["", " sess", "tenant:", "tenant: a", "TENANT:a", "a\nb"];
        for s in bad {
            assert!(validate_schedule_scope(s).is_err(), "{s}");
        }
        assert!(is_tenant_schedule_scope("TENANT:default"));
        assert!(!is_tenant_schedule_scope("中文会话ID"));

        let mk = |o: &str, sc: &str, wide| ScheduleOwnerMeta {
            owner_tenant_id: o.into(),
            scope_id: sc.into(),
            purged: false,
            tenant_wide: wide,
        };
        let spoof = mk("tenant-b", "tenant:default", Some(false));
        let legit = mk("tenant-a", "tenant:tenant-a", Some(true));
        let vis =
            |sc, m, q| superadmin_schedule_visible(sc, Some(m), "default", "tenant:default", q);
        assert!(should_purge_session_schedule(
            &spoof,
            "tenant:default",
            "tenant-b"
        ));
        assert!(!should_purge_session_schedule(
            &legit,
            "tenant:tenant-a",
            "tenant-a"
        ));
        assert!(!vis("tenant:default", &spoof, None));
        assert!(!vis("tenant:default", &spoof, Some("tenant:default")));
        assert!(vis("tenant:tenant-a", &legit, Some("tenant:tenant-a")));
    }
}
