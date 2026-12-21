//! Tenant-isolated schedule ownership, namespaced scope resolution, serialized
//! KV persistence, background scheduler loop, and HTTP/tool schedule handlers
//! for `agistack.orchestration`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use crate::ScheduleService;
use agistack_agent_runtime_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_core::ports::SchedulePort;
use agistack_orchestration_contracts::TOPIC_SCHEDULE_FIRED;
use agistack_plugin_sdk::native::{
    EventEnvelope, PluginHttpRequest, PluginHttpResponse, PrincipalContext, RuntimeError,
    RuntimeResult, ScopedHostApi,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::PLUGIN_ID;
use agistack_agent_runtime_contracts::{
    authorize_session_via_bus, normalize_tenant_id, validate_session_id,
};

pub(super) const SCHEDULE_OWNERS_KEY: &str = "schedule_owners";
pub(super) const TENANT_SCOPE_PREFIX: &str = "tenant:";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ScheduleOwnerMeta {
    pub(super) owner_tenant_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_user_id: Option<String>,
    pub(super) scope_id: String,
    #[serde(default)]
    pub(super) purged: bool,
    #[serde(default)]
    pub(super) tenant_wide: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_id: Option<String>,
    #[serde(default)]
    session_created_at_ms: Option<u64>,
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
    schedules: &ScheduleService,
    host: &ScopedHostApi,
    map: &BTreeMap<String, ScheduleOwnerMeta>,
    tenant: &str,
) -> RuntimeResult<()> {
    if schedules.ledger.is_some() {
        return if schedules.persist(map, host, tenant, None).await? {
            Ok(())
        } else {
            Err(authority::conflict())
        };
    }
    let val = serde_json::to_value(map).map_err(|error| RuntimeError::Other(error.to_string()))?;
    host.storage_set("default", SCHEDULE_OWNERS_KEY, val).await
}

pub(super) async fn hydrate_schedule_owners(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
) -> RuntimeResult<()> {
    if let Some(ledger) = &schedules.ledger {
        host.require_capability(ledger::system_scope(host), "storage:kv:self")?;
        if let Some((_, raw)) = ledger.load().await? {
            ledger::State::decode(&raw)?;
            return Ok(());
        }
        if ledger.shared() {
            return Ok(());
        }
    }
    if let Some(val) = host.storage_get("default", SCHEDULE_OWNERS_KEY).await? {
        let loaded: BTreeMap<String, ScheduleOwnerMeta> = serde_json::from_value(val)
            .map_err(|_| RuntimeError::Other("invalid schedule owners".into()))?;
        let purged_ids: Vec<String> = loaded
            .iter()
            .filter(|(_, m)| m.purged)
            .map(|(id, _)| id.clone())
            .collect();
        schedules.evict_ids(&purged_ids);
        *owners.lock().await = loaded;
    }
    Ok(())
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
    if schedules.ledger.is_some() {
        schedules
            .tombstone(owners, host, deleted_tenant, |_, meta| {
                should_purge_session_schedule(meta, sid, deleted_tenant)
            })
            .await;
        return;
    }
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
        let _ = save_schedule_owners(schedules, host, &guard, deleted_tenant).await;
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
    if schedules.ledger.is_some() {
        schedules
            .tombstone(owners, host, owner_tenant, |id, meta| {
                id == schedule_id && should_purge_session_schedule(meta, scope_id, owner_tenant)
            })
            .await;
        return;
    }
    let mut guard = owners.lock().await;
    if let Some(meta) = guard.get_mut(schedule_id) {
        meta.purged = true;
    } else {
        guard.insert(
            schedule_id.to_string(),
            ScheduleOwnerMeta {
                owner_tenant_id: owner_tenant.to_string(),
                owner_user_id: None,
                scope_id: scope_id.to_string(),
                purged: true,
                tenant_wide: Some(false),
                legacy_id: None,
                session_created_at_ms: None,
            },
        );
    }
    let _ = schedules.purge_schedule(scope_id, schedule_id);
    let _ = save_schedule_owners(schedules, host, &guard, owner_tenant).await;
}

async fn create_and_record_schedule(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    scope: &str,
    owner: (&str, Option<String>),
    tenant_wide: bool,
    payload: Value,
) -> Result<agistack_core::ports::ScheduledTriggerInfo, String> {
    insert_owned(
        schedules,
        owners,
        host,
        ScheduleOwnerMeta {
            owner_tenant_id: owner.0.into(),
            owner_user_id: owner.1,
            scope_id: scope.into(),
            purged: false,
            tenant_wide: Some(tenant_wide),
            legacy_id: None,
            session_created_at_ms: None,
        },
        payload,
    )
    .await
}

async fn insert_owned(
    schedules: &ScheduleService,
    owners: &ScheduleOwnersMap,
    host: &ScopedHostApi,
    mut meta: ScheduleOwnerMeta,
    payload: Value,
) -> Result<agistack_core::ports::ScheduledTriggerInfo, String> {
    let mut guard = owners.lock().await;
    if let Some(source) = &meta.legacy_id {
        if let Some((id, old)) = guard.iter().find(|(_, entry)| {
            entry.owner_tenant_id == meta.owner_tenant_id
                && entry.legacy_id.as_ref() == Some(source)
        }) {
            if !old.purged && old.scope_id == meta.scope_id {
                return schedules
                    .list_schedules(&meta.scope_id)
                    .await
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .find(|rec| &rec.id == id)
                    .ok_or_else(|| "legacy target unavailable".into());
            }
            return Err("legacy schedule already assigned".into());
        }
    }
    let scope = meta.scope_id.clone();
    if schedules.ledger.is_some() && !meta.is_tenant_wide() {
        meta.session_created_at_ms = Some(
            worker::session_stamp(host, &worker::principal(&meta.owner_tenant_id), &scope)
                .await
                .map_err(|e| e.to_string())?,
        );
    }
    let payload = crate::policy::evaluate(
        host,
        &worker::principal(&meta.owner_tenant_id),
        "schedule.create",
        crate::policy::schedule_input(payload),
    )
    .await
    .map_err(|e| e.to_string())?;
    if !payload["spec"].is_object() {
        return Err("invalid schedule policy response".into());
    }
    let info = schedules
        .create_schedule(&scope, payload)
        .await
        .map_err(|e| e.to_string())?;
    let target = meta.owner_tenant_id.clone();
    guard.insert(info.id.clone(), meta);
    if let Err(error) = save_schedule_owners(schedules, host, &guard, &target).await {
        guard.remove(&info.id);
        let _ = schedules.purge_schedule(&scope, &info.id);
        return Err(error.to_string());
    }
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
    tool: (&str, Option<String>),
    sid: &str,
    args: Value,
) -> RuntimeResult<String> {
    let (mut snapshot, local_owners) = schedules.view(owners, host, &env.tenant_id).await?;
    let (schedules, owners) = (&mut snapshot, &local_owners);
    let caller_tenant = normalize_tenant_id(&env.tenant_id);
    let (name, actor) = tool;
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
                return Err(delivery::denied_write(format!(
                    "cross-tenant or unowned cancel denied for schedule '{schedule_id}'"
                )));
            }
            let cancelled = schedules.cancel(&guard, host, sid, schedule_id).await?;
            Ok(json!({ "cancelled": cancelled }).to_string())
        }
        "schedule_create" => {
            if is_tenant_schedule_scope(sid) {
                return Err(delivery::denied_write(format!(
                    "reserved tenant schedule scope '{sid}' is not allowed for session tool schedule_create"
                )));
            }
            let caller = principal_from_envelope(env);
            let map_auth = |r: PluginHttpResponse| {
                if r.status == 403 {
                    delivery::denied_write(format!(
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
            let created = create_and_record_schedule(
                schedules,
                owners,
                host,
                sid,
                (&owner, actor),
                false,
                args,
            )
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

pub(crate) mod authority;
mod delivery;
pub(super) mod shared;
use agistack_plugin_sdk::native::journal::ScopedJournal;
pub(crate) mod ledger;
pub(super) mod legacy;
mod list;
pub(super) use list::handle_list_schedules;

pub(super) async fn handle_create_schedule(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
    journal: Option<ScopedJournal>,
) -> PluginHttpResponse {
    if let Some(action) = req.query_param("action") {
        if action != "supervision" {
            return PluginHttpResponse::error(400, "invalid schedule action");
        }
        return delivery::intervene(&schedules, &owners, &host, &req, journal.as_ref()).await;
    }
    #[derive(Deserialize)]
    struct ScheduleCreatePayload {
        #[serde(default)]
        scope_id: Option<String>,
        #[serde(flatten)]
        spec: Value,
    }
    let parsed: ScheduleCreatePayload = match req.json_body() {
        Ok(v) => v,
        Err(e) => return PluginHttpResponse::error(400, e),
    };
    let (scope, owner_tenant, is_session_scoped) =
        match resolve_create_scope(&host, &req.principal, parsed.scope_id.as_deref()).await {
            Ok(tuple) => tuple,
            Err(resp) => return resp,
        };
    if let Some(j) = journal {
        if req.principal.tenant_id != owner_tenant {
            return PluginHttpResponse::error(403, "invalid schedule owner");
        }
        return match shared::create(
            &host,
            &j,
            &req.principal,
            &scope,
            !is_session_scoped,
            parsed.spec,
        )
        .await
        {
            Ok(info) => PluginHttpResponse::ok_json(&info),
            Err(_) => PluginHttpResponse::error(503, "schedule unavailable"),
        };
    }
    let (schedules, owners) = match schedules
        .http_view(&owners, &host, &req.principal.tenant_id)
        .await
    {
        Ok(v) => v,
        Err(e) => return e,
    };
    if host
        .require_capability(&owner_tenant, "storage:kv:self")
        .is_err()
    {
        return PluginHttpResponse::error(403, "schedule access denied");
    }
    let created = match create_and_record_schedule(
        &schedules,
        &owners,
        &host,
        &scope,
        (
            &owner_tenant,
            (owner_tenant == req.principal.tenant_id).then(|| req.principal.user_id.clone()),
        ),
        !is_session_scoped,
        parsed.spec,
    )
    .await
    {
        Ok(c) => c,
        Err(e) if e == authority::conflict().to_string() => {
            return PluginHttpResponse::error(409, e)
        }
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
    journal: Option<ScopedJournal>,
) -> PluginHttpResponse {
    let id = req.param("id").unwrap_or("").trim();
    if id.is_empty() {
        return PluginHttpResponse::error(400, "schedule id is required");
    }
    if let Some(j) = journal.as_ref() {
        let target = if id.starts_with("shared-") {
            id.to_owned()
        } else {
            format!("shared-{id}")
        };
        match shared::cancel(j, &req.principal, &target).await {
            Ok(true) => return PluginHttpResponse::ok_json(&json!({"id":id,"cancelled":true})),
            Ok(false) if !id.starts_with("shared-") => (),
            Ok(false) => return PluginHttpResponse::ok_json(&json!({"id":id,"cancelled":false})),
            Err(_) => return PluginHttpResponse::error(503, "schedule unavailable"),
        }
    }
    let caller_tenant = normalize_tenant_id(&req.principal.tenant_id);
    let (mut schedules, owners) = match schedules
        .http_view(&owners, &host, &req.principal.tenant_id)
        .await
    {
        Ok(v) => v,
        Err(e) => return e,
    };
    let meta = owners.lock().await.get(id).cloned();
    let scope = if let Some(m) = meta {
        if host
            .require_capability(&m.owner_tenant_id, "storage:kv:self")
            .is_err()
        {
            return PluginHttpResponse::error(403, "schedule access denied");
        }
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
        if !m.is_tenant_wide()
            && !authorize_session_via_bus(&host, &req.principal, &m.scope_id)
                .await
                .is_ok_and(|owner| owner == normalize_tenant_id(&m.owner_tenant_id))
        {
            return PluginHttpResponse::error(404, "schedule not found");
        }
        m.scope_id
    } else if req.principal.is_platform_superadmin() {
        let scope = match req.query_param("scope") {
            Some(raw) if !raw.trim().is_empty() => match validate_schedule_scope(raw) {
                Ok(v) => v,
                Err(e) => return PluginHttpResponse::error(400, e),
            },
            _ => tenant_schedule_scope(&caller_tenant),
        };
        if !is_tenant_schedule_scope(&scope)
            && authorize_session_via_bus(&host, &req.principal, &scope)
                .await
                .is_err()
        {
            return PluginHttpResponse::error(404, "schedule not found");
        }
        scope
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
    let guard = owners.lock().await;
    match schedules.cancel(&guard, &host, &scope, id).await {
        Ok(cancelled) => PluginHttpResponse::ok_json(&json!({ "id": id, "cancelled": cancelled })),
        Err(e) if e.to_string() == authority::conflict().to_string() => {
            PluginHttpResponse::error(409, e.to_string())
        }
        Err(e) => PluginHttpResponse::error(503, e.to_string()),
    }
}

mod worker;
pub(super) use worker::spawn_scheduler_loop;

#[cfg(test)]
mod tests;
