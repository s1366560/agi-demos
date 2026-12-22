//! HTTP route dispatch and structured error responses extracted from plugin.rs.
use super::*;

pub(super) fn failure_response(msg: &str) -> PluginHttpResponse {
    use FailureDomain::*;
    // Parsing errors may quote user input. Never serialize the raw exception.
    let (status, domain, code) = match msg {
        "worker publication unavailable" => (503, Coordination, "BOT_WORKER_UNAVAILABLE"),
        "storage unavailable" => (503, Storage, "OPERATION_UNCONFIRMED"),
        "membership changed"
        | "Bot permission revoked"
        | "storage grant revoked"
        | "Bot access denied" => (403, Permission, "PERMISSION_DENIED"),
        "Bot input too large" => (413, Client, "INPUT_TOO_LARGE"),
        "unknown Bot route" => (404, Client, "ROUTE_NOT_FOUND"),
        "stale task revision" | "stale approval" | "concurrent update, retry" => {
            (409, Client, "STALE_OPERATION")
        }
        "workspace or grant changed" | "approval grant changed" => {
            (409, Workspace, "WORKSPACE_CHANGED")
        }
        "Insufficient context window. Increase the context window or narrow the scope before continuing." => {
            (409, Model, "CONTEXT_WINDOW_INSUFFICIENT")
        }
        "reconcile child outcomes first" => (409, Coordination, "OUTCOME_UNKNOWN"),
        "memory full" => (400, Client, "MEMORY_FULL"),
        "Memory rejected: looks like a secret or credential" => {
            (400, Client, "MEMORY_SECRET_REJECTED")
        }
        "memory journal entry already undone" => (409, Client, "MEMORY_ALREADY_UNDONE"),
        "invalid private memory excerpt" => (400, Client, "INVALID_MEMORY_EXCERPT"),
        "STREAM_INTERRUPTED"
        | "INVALID_STREAM"
        | "INCOMPLETE_TOOL_CALL"
        | "FIRST_TOKEN_TIMEOUT"
        | "STREAM_IDLE_TIMEOUT"
        | "AUTH_ERROR"
        | "INSUFFICIENT_QUOTA"
        | "PROVIDER_GATEWAY_UNAVAILABLE"
        | "PROVIDER_GATEWAY_TIMEOUT"
        | "PROVIDER_OVERLOADED"
        | "MODEL_CLIENT_UNAVAILABLE"
        | "PROVIDER_SERVER_FAILED"
        | "PROVIDER_INVALID_STATUS"
        | "PROVIDER_REDIRECT"
        | "MODEL_PORT_FAILED"
        | "TLS_FAILED"
        | "DNS_LOOKUP_FAILED"
        | "CONNECT_FAILED"
        | "TRANSPORT_FAILED"
        | "PROVIDER_REQUEST_REJECTED"
        | "PROVIDER_STREAM_REJECTED"
        | "PROVIDER_UNAVAILABLE"
        | "PROVIDER_FAILURE"
        | "RATE_LIMITED"
        | "OUTPUT_LIMIT"
        | "MODEL_REFUSAL" => (502, Model, msg),
        _ if msg.starts_with("SSRF_DENIED: ") => (403, Model, "SSRF_DENIED"),
        _ if msg.starts_with("WORKSPACE_CONFLICT") => (409, Workspace, "WORKSPACE_CONFLICT"),
        _ if msg.starts_with("stale") || msg.contains("conflict") => {
            (409, Client, "OPERATION_CONFLICT")
        }
        _ => (400, Client, "INVALID_OPERATION"),
    };
    let failure = FailureInfo::new(domain, code);
    PluginHttpResponse::json(status, &json!({"error": code, "failure": failure}))
}

fn resolve_memory_query_scope<'a>(
    raw_scope: &str,
    query: &'a std::collections::BTreeMap<String, String>,
) -> Result<(BotMemoryScope, &'a str), String> {
    let scope = match raw_scope.trim() {
        "bot" => BotMemoryScope::Bot,
        "group" => BotMemoryScope::Group,
        "team" => BotMemoryScope::Team,
        _ => return Err("invalid memory scope".into()),
    };
    let scope_id = match scope {
        BotMemoryScope::Bot => query
            .get("scope_id")
            .or_else(|| query.get("bot_id"))
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("missing scope_id")?,
        BotMemoryScope::Group => query
            .get("scope_id")
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or("missing scope_id")?,
        BotMemoryScope::Team => query
            .get("scope_id")
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("team"),
    };
    Ok((scope, scope_id))
}

pub(super) async fn handle(
    rt: &Runtime,
    ports: &Arc<Providers>,
    r: PluginHttpRequest,
) -> Result<PluginHttpResponse, String> {
    let c = caller(&r.principal);
    if ports.principal(&c).is_err() {
        return Ok(failure_response("Bot access denied"));
    }
    if r.body.len() > 262144 {
        return Ok(failure_response("Bot input too large"));
    }
    let key = &c.owner;
    let channel = r
        .query
        .get("conversation_id")
        .map(String::as_str)
        .unwrap_or_default();
    let task = r
        .query
        .get("task_id")
        .map(String::as_str)
        .unwrap_or_default();
    let before = r
        .query
        .get("before")
        .map(|s| s.parse::<i64>())
        .transpose()
        .map_err(|_| "invalid cursor")?
        .unwrap_or(0);
    if before < 0 {
        return Err("invalid cursor".into());
    }
    let data = match r.relative_path.as_str() {
        _ if r.relative_path.starts_with("/operations/") && r.path_params.contains_key("id") => {
            json!(rt.operation(key, &r.path_params["id"]).await?)
        }
        "/legacy" => return legacy::handle(rt, ports, &r).await,
        "/runs" => json!(
            rt.routine_history(
                key,
                r.query.get("routine_id").ok_or("missing routine")?,
                before
            )
            .await?
        ),
        "/routines" => json!(rt.routines(key).await?),
        "/routines/save" => json!(rt.save_routine(&c, r.json_body()?).await?),
        "/routines/control" => json!(rt.control_routine(&c, r.json_body()?).await?),
        "/suggest" => json!(
            rt.suggest(&c, r.json_body()?, ports.capabilities(&c).await)
                .await?
        ),
        "/history" if r.query.get("kind").is_some_and(|v| v == "tasks") => {
            if channel.is_empty() && r.query.get("scope").is_some_and(|v| v == "all") {
                json!(rt.all_task_history(key, before).await?)
            } else {
                json!(rt.task_history(key, channel, before).await?)
            }
        }
        "/history" if !channel.is_empty() => json!(rt.history(key, channel, task, before).await?),
        "/exchange" if !task.is_empty() => json!(rt.history(key, channel, task, before).await?),
        "/deliveries" => json!(rt.deliveries(key, channel, before).await?),
        "/materials" => json!(rt.materials(key, channel, before).await?),
        "/material" => {
            let id = r.query.get("id").ok_or("missing material id")?;
            let version = r
                .query
                .get("version")
                .map(|s| s.parse::<u32>())
                .transpose()
                .map_err(|_| "invalid version")?
                .unwrap_or(0);
            json!(rt.material(key, channel, id, version).await?)
        }
        "/materials/save" => json!(rt.save_material(&c, r.json_body()?).await?),
        "/memories" => {
            if let Some(raw_scope) = r.query.get("scope").map(String::as_str) {
                let (scope, scope_id) = resolve_memory_query_scope(raw_scope, &r.query)?;
                json!(rt.memories_for_scope(key, scope, scope_id).await?)
            } else {
                json!(
                    rt.memories(key, r.query.get("bot_id").ok_or("missing bot")?)
                        .await?
                )
            }
        }
        "/memories/control" => json!(rt.control_memory(&c, r.json_body()?).await?),
        "/memories/journal" => {
            let (scope, scope_id) = match r.query.get("scope").map(String::as_str) {
                Some(raw_scope) => resolve_memory_query_scope(raw_scope, &r.query)?,
                None => (
                    BotMemoryScope::Bot,
                    r.query
                        .get("bot_id")
                        .map(String::as_str)
                        .ok_or("missing memory scope")?,
                ),
            };
            json!(rt.memory_journal(key, scope, scope_id, before).await?)
        }
        "/memories/undo" => json!(rt.undo_memory(&c, r.json_body()?).await?),
        "/stream" => {
            let after = r
                .query
                .get("after")
                .or_else(|| r.headers.get("last-event-id"))
                .map(|n| n.parse::<i64>())
                .transpose()
                .map_err(|_| "invalid cursor")?
                .unwrap_or(0);
            let stream_rt = rt.clone();
            let stream_ports = Arc::clone(ports);
            let stream_caller = c.clone();
            let stream_owner = key.clone();
            let stream = futures::stream::unfold(after, move |cursor| {
                let rt = stream_rt.clone();
                let ports = stream_ports.clone();
                let caller = stream_caller.clone();
                let owner = stream_owner.clone();
                async move {
                    if ports.principal(&caller).is_err() {
                        return None;
                    }
                    let page = match rt.stream_event_page(&owner, cursor, 15_000).await {
                        Ok(page) => page,
                        Err(_) => return None,
                    };
                    if ports.principal(&caller).is_err() {
                        return None;
                    }
                    if page.revision == cursor && page.messages.is_empty() && page.tasks.is_empty()
                    {
                        return Some((Ok(b": keepalive\n\n".to_vec()), cursor));
                    }
                    let next_cursor = page.revision.max(cursor);
                    let data = serde_json::to_string(&page).unwrap_or_else(|_| "{}".to_string());
                    let frame = format!("id: {next_cursor}\nevent: snapshot\ndata: {data}\n\n")
                        .into_bytes();
                    Some((Ok(frame), next_cursor))
                }
            });
            return Ok(PluginHttpResponse::sse(Box::pin(stream)));
        }
        "/snapshot" | "/events" => {
            let after = r
                .query
                .get("after")
                .map(|n| n.parse::<i64>())
                .transpose()
                .map_err(|_| "invalid cursor")?
                .unwrap_or(0);
            if r.relative_path == "/events" && r.query.get("page").is_some_and(|v| v == "1") {
                let wait_ms = r
                    .query
                    .get("wait_ms")
                    .map(|ms| ms.parse::<u64>())
                    .transpose()
                    .map_err(|_| "invalid wait")?
                    .unwrap_or_default();
                let page = rt.event_page(key, after, wait_ms).await;
                // Waiting can straddle a role change or plugin revocation.
                ports.principal(&c)?;
                json!(page?)
            } else if r.relative_path == "/events" {
                json!(rt.changes(key, after).await?)
            } else {
                json!(rt.snapshot(key, after).await?)
            }
        }
        "/status" => json!(rt.status(key).await?),
        "/directories" if r.query.get("system").is_some_and(|flag| flag == "1") => {
            let path = r.query.get("path").map(String::as_str).unwrap_or(".");
            let resolve_only = r.query.get("resolve").is_some_and(|flag| flag == "1");
            json!(
                bot_ports::system_folder(&ports.host, &r.principal, path, resolve_only)
                    .await
                    .map_err(|_| "Directory unavailable or not authorized")?
            )
        }
        "/directories" => {
            let path = r.query.get("path").map(String::as_str).unwrap_or(".");
            json!(bot_ports::directories(&ports.host, &r.principal, path)
                .await
                .map_err(|_| "directory unavailable")?)
        }
        "/capabilities" => json!(ports.capabilities(&c).await),
        "/bots" => {
            let confirm_auto = r.query.get("confirm_auto").is_some_and(|v| v == "true");
            json!(rt.save_definition(&c, r.json_body()?, confirm_auto).await?)
        }
        "/rooms" => {
            let confirm_auto = r.query.get("confirm_auto").is_some_and(|v| v == "true");
            json!(rt.save_room(&c, r.json_body()?, confirm_auto).await?)
        }
        "/rooms/stop" => json!({"ok": true, "stopped": rt.stop_room(&c, r.json_body()?).await?}),
        "/rooms/todos" => json!(rt.mutate_room_todos(&c, r.json_body()?).await?),
        "/rooms/tasks" => json!(rt.mutate_room_board_task(&c, r.json_body()?).await?),
        "/rooms/goal" => json!(rt.mutate_room_goal(&c, r.json_body()?).await?),
        "/bootstrap" => json!(rt.bootstrap_chief(&c).await?),
        "/sections" => json!(rt.mutate_section(key, r.json_body()?).await?),
        "/privacy/release" => {
            let body: Value = r.json_body()?;
            let bot_id = body["bot_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing bot_id")?;
            json!(rt.release_private_archive(key, bot_id).await?)
        }
        "/acp/files" => json!(
            rt.acp_files(&c, r.query.get("bot_id").ok_or("missing bot")?)
                .await?
        ),
        "/acp/preview" => json!(rt.preview_acp(&c, r.json_body()?).await?),
        "/acp/messages" => {
            let message: BotMessage = r.json_body()?;
            if message.acp_selection.is_none() {
                return Err("missing ACP selection".into());
            }
            return Ok(PluginHttpResponse::json(202, &rt.send(&c, message).await?));
        }
        "/messages" => {
            return Ok(PluginHttpResponse::json(
                202,
                &rt.send(&c, r.json_body()?).await?,
            ))
        }
        "/control" => {
            let receipt = rt.submit_control(&c, r.json_body()?).await?;
            json!({"ok": true, "receipt": receipt})
        }
        _ => return Ok(failure_response("unknown Bot route")),
    };
    Ok(PluginHttpResponse::ok_json(&data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn memory_query_scope_parser_handles_bot_group_team_and_errors() {
        let mut q = BTreeMap::new();
        q.insert("scope_id".into(), "b1".into());
        assert_eq!(
            resolve_memory_query_scope("bot", &q).unwrap(),
            (BotMemoryScope::Bot, "b1")
        );

        let mut q_legacy = BTreeMap::new();
        q_legacy.insert("bot_id".into(), "b2".into());
        assert_eq!(
            resolve_memory_query_scope("bot", &q_legacy).unwrap(),
            (BotMemoryScope::Bot, "b2")
        );

        let mut q_group = BTreeMap::new();
        q_group.insert("scope_id".into(), "r1".into());
        assert_eq!(
            resolve_memory_query_scope("group", &q_group).unwrap(),
            (BotMemoryScope::Group, "r1")
        );
        assert!(resolve_memory_query_scope("group", &BTreeMap::new()).is_err());

        assert_eq!(
            resolve_memory_query_scope("team", &BTreeMap::new()).unwrap(),
            (BotMemoryScope::Team, "team")
        );
        assert!(resolve_memory_query_scope("invalid", &q).is_err());
    }

    #[test]
    fn failure_response_maps_secret_rejection_and_double_undo() {
        let secret_resp = failure_response("Memory rejected: looks like a secret or credential");
        assert_eq!(secret_resp.status, 400);
        let secret_body: Value = serde_json::from_slice(secret_resp.body_bytes()).unwrap();
        assert_eq!(secret_body["error"], "MEMORY_SECRET_REJECTED");

        let undo_resp = failure_response("memory journal entry already undone");
        assert_eq!(undo_resp.status, 409);
        let undo_body: Value = serde_json::from_slice(undo_resp.body_bytes()).unwrap();
        assert_eq!(undo_body["error"], "MEMORY_ALREADY_UNDONE");
    }
}
