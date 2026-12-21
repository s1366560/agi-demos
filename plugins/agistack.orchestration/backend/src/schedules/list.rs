//! Session schedules must still belong to a visible session at read time.
//! Tenant-wide schedules have their own namespace and require no Agent session.
use super::*;

pub(crate) async fn handle_list_schedules(
    schedules: ScheduleService,
    owners: ScheduleOwnersMap,
    host: ScopedHostApi,
    req: PluginHttpRequest,
    journal: Option<ScopedJournal>,
) -> PluginHttpResponse {
    let (schedules, owners) = match schedules
        .http_view(&owners, &host, &req.principal.tenant_id)
        .await
    {
        Ok(v) => v,
        Err(e) => return e,
    };
    let caller = &req.principal;
    // Never use review=1 to widen access to the legacy administrator list.
    let view = if req.query_param("unconfirmed") == Some("1") {
        Some(if req.query_param("view") == Some("attention") {
            delivery::ReadView::Attention
        } else {
            delivery::ReadView::Legacy
        })
    } else if req.query_param("review") == Some("1") {
        Some(delivery::ReadView::Review)
    } else {
        None
    };
    if let Some(view) = view {
        return delivery::unconfirmed(&schedules, &owners, &host, caller, journal.as_ref(), view)
            .await;
    }
    let admin = caller.is_platform_superadmin();
    let tenant = normalize_tenant_id(&caller.tenant_id);
    let namespace = tenant_schedule_scope(&tenant);
    let scope = match req.query_param("scope") {
        None => None,
        Some(raw) if admin && raw.trim().is_empty() => None,
        Some(raw) => match validate_schedule_scope(raw) {
            Ok(v) => Some(v),
            Err(e) => return PluginHttpResponse::error(400, e),
        },
    };
    let mut checked = BTreeMap::new();
    let scoped = scope.as_deref().filter(|s| !admin && *s != tenant);
    if let Some(s) = scoped.filter(|s| *s != namespace) {
        const DENIED: &str = "cross-tenant access denied for schedule scope";
        if is_tenant_schedule_scope(s) {
            return PluginHttpResponse::error(403, DENIED);
        }
        match authorize_scope_session(&host, caller, s, DENIED).await {
            Ok(owner) => {
                checked.insert(s.to_owned(), Some(owner));
            }
            Err(resp) => return resp,
        }
    }
    if let Some(j) = journal.as_ref() {
        if shared::restore_local(&host, j, &schedules, &owners, scoped)
            .await
            .is_err()
        {
            return PluginHttpResponse::error(503, "schedule recovery unavailable");
        }
    }
    let all = match schedules.list_all_schedules() {
        Ok(items) => items,
        Err(e) => return PluginHttpResponse::error(500, e.to_string()),
    };
    // Never hold the owners lock across a request to another plugin.
    let candidates: Vec<_> = {
        let guard = owners.lock().await;
        all.into_iter()
            .filter_map(|(sc, item)| {
                let meta = guard.get(&item.id);
                let allowed = if admin {
                    superadmin_schedule_visible(&sc, meta, &tenant, &namespace, scope.as_deref())
                } else {
                    scoped.is_none_or(|scope| scope == sc)
                        && is_schedule_owned_by_in_scope(&guard, &item.id, &tenant, &sc)
                };
                if !allowed || meta.is_some_and(|m| m.scope_id != sc) {
                    return None;
                }
                Some((sc, item, meta.cloned()))
            })
            .collect()
    };
    let mut result = Vec::new();
    for (sc, item, meta) in candidates {
        if meta.as_ref().is_some_and(|m| {
            host.require_capability(&m.owner_tenant_id, "storage:kv:self")
                .is_err()
        }) {
            continue;
        }
        let wide = meta.as_ref().map_or_else(
            || is_tenant_schedule_scope(&sc) || sc == tenant,
            ScheduleOwnerMeta::is_tenant_wide,
        );
        if !wide {
            if !checked.contains_key(&sc) {
                let owner = authorize_session_via_bus(&host, caller, &sc).await.ok();
                checked.insert(sc.clone(), owner);
            }
            let Some(Some(owner)) = checked.get(&sc) else {
                continue;
            };
            if meta.is_some_and(|m| normalize_tenant_id(&m.owner_tenant_id) != *owner) {
                continue;
            }
        }
        // Local records without an authenticated creation receipt cannot
        // acquire a background identity by being listed.
        let mut item = item;
        if journal.is_some() {
            item.active = false;
        }
        result.push(item);
    }
    if let Some(j) = journal {
        match shared::list(&host, &j, caller, scoped).await {
            Ok(rows) => {
                result.retain(|item| {
                    !rows
                        .iter()
                        .any(|r| r.id.strip_prefix("shared-") == Some(item.id.as_str()))
                });
                result.extend(rows);
            }
            Err(_) => return PluginHttpResponse::error(503, "shared schedules unavailable"),
        }
    }
    PluginHttpResponse::ok_json(&result)
}
