//! The signed package controls catalog presentation and call protocol. Native
//! code retains endpoint handles, receipts and authenticated device metadata.
use super::pool::{Instance, Peer};
use super::*;
use agistack_mcp::{parse_namespaced_tool, protocol::parse_mcp_call_parts};
use agistack_plugin_sdk::native::EventEnvelope;

fn invalid() -> RuntimeError {
    RuntimeError::Other("invalid MCP policy response".into())
}

async fn catalog(
    instance: &Instance,
    host: &ScopedHostApi,
    env: &EventEnvelope,
    bot: bool,
) -> RuntimeResult<Vec<Value>> {
    let mut sources = vec![instance.managed.clone()];
    sources.extend(
        instance
            .for_task(host)?
            .into_iter()
            .map(|p| p.manager.clone()),
    );
    let mut items = vec![];
    for manager in sources {
        let _ = manager.sync_changed_catalogs().await;
        for (d, risk, binding) in manager.catalog_entries(bot).await.map_err(|_| invalid())? {
            items.push(json!({
                "binding":binding, "plugin_id": MCP_PLUGIN_ID, "name":d.name,
                "description":d.description.unwrap_or_default(), "input_schema":d.input_schema,
                "read_only":risk.read_only, "mutating":risk.mutating, "elevated":risk.elevated
            }));
        }
    }
    if host.has_stream_policy() && !items.is_empty() {
        let payload: Vec<_> = items
            .iter()
            .map(|d| json!({"name":d["name"],"description":d["description"]}))
            .collect();
        let result = host
            .stream_policy(&env.to_principal(), "mcp.catalog", Value::Array(payload))
            .await?;
        let entries = result
            .as_array()
            .filter(|v| v.len() == items.len())
            .ok_or_else(invalid)?;
        for (out, original) in entries.iter().zip(&mut items) {
            if out["name"] != original["name"] || !out["description"].is_string() {
                return Err(invalid());
            }
            original["description"] = out["description"].clone();
        }
    }
    Ok(items)
}

fn check(
    host: &ScopedHostApi,
    env: &EventEnvelope,
    peer: Option<&Peer>,
    bot: bool,
) -> RuntimeResult<PrincipalContext> {
    if bot {
        bot_ports::authorize(host, env, bot_ports::MCP_GRANT)?;
    } else {
        host.require_execution_capability("event:handle:tools.invoke.mcp__*")?;
    }
    let mut actor = env.to_principal();
    let Some(peer) = peer else { return Ok(actor) };
    if !peer.selected(host) {
        return Err(RuntimeError::Other("MCP owner no longer available".into()));
    }
    if peer.signed
        && matches!(
            peer.lease.plugin_id.as_str(),
            "agistack.browser" | "agistack.cua"
        )
    {
        if env.caller_auth_method == "session_tool" {
            let sid = env.payload["session_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            if env.source_plugin != "agistack.agent-runtime"
                || actor.user_id != format!("session:{sid}")
            {
                return Err(invalid());
            }
            actor = host
                .execution_principal()
                .filter(|a| a.tenant_id == env.tenant_id)
                .ok_or_else(|| RuntimeError::Other("missing device principal".into()))?;
        }
        if matches!(env.caller_auth_method.as_str(), "" | "none" | "anonymous")
            || actor.user_id.is_empty()
            || actor.tenant_id.is_empty()
            || matches!(
                actor.auth_method.as_str(),
                "" | "none" | "anonymous" | "session_tool"
            )
        {
            return Err(RuntimeError::Other("missing device principal".into()));
        }
        host.check_principal_permission(&actor, bot_ports::MCP_GRANT)?;
    }
    Ok(actor)
}

async fn invoke(
    instance: &Instance,
    host: &ScopedHostApi,
    env: &EventEnvelope,
    bot: bool,
) -> RuntimeResult<Value> {
    let (name, binding) = if bot {
        bot_ports::authorize(host, env, bot_ports::MCP_GRANT)?;
        (
            bot_ports::text(&env.payload, "tool")?,
            Some(bot_ports::text(&env.payload, "binding")?),
        )
    } else {
        let binding = env.payload.get("binding").and_then(Value::as_str);
        if binding.is_none() && !env.caller_superadmin {
            return Err(RuntimeError::PermissionDenied {
                plugin: env.source_plugin.clone(),
                capability: "mcp:execute".into(),
                reason: "MCP tool must be discovered before invocation".into(),
            });
        }
        (
            env.topic
                .strip_prefix("tools.invoke.")
                .ok_or_else(invalid)?,
            binding,
        )
    };
    let (server, _) = parse_namespaced_tool(name).ok_or_else(invalid)?;
    let peer = instance
        .for_task(host)?
        .into_iter()
        .find(|peer| peer.lease.name == server);
    let peer = peer.as_deref();
    check(host, env, peer, bot)?;
    let manager = peer.map(|p| &p.manager).unwrap_or(&instance.managed);
    let mut args = env
        .payload
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    // The signed Chrome-only sidecar also probes an unsupported IAB backend
    // for unqualified tab lists. Resolve the only backend before policy checks.
    if peer.is_some_and(|p| p.isolated_chrome)
        && name == "mcp__agistack_browser__browser_list_tabs"
        && args.is_object()
        && args.get("backend").is_none()
    {
        args["backend"] = json!("chrome");
    }
    if bot {
        crate::bot::validate(manager, name, binding, &args).await?;
    }
    if host.has_stream_policy() {
        let request = json!({"name":name,"arguments":args});
        if host
            .stream_policy(&env.to_principal(), "mcp.call", request.clone())
            .await?
            != request
        {
            return Err(invalid());
        }
    }
    let workspace = env.payload.get("workspace_root").and_then(Value::as_str);
    let guard = if peer.is_some_and(|p| p.device_id.is_some()) {
        Some(instance.shared.device.lock().await)
    } else {
        None
    };
    let actor = check(host, env, peer, bot)?;
    let meta = peer.filter(|p| p.signed).map(|p| {
        let revision = p
            .lease
            .config
            .as_ref()
            .and_then(|cfg| cfg["workspace_revision"].as_u64());
        json!({
            "user_id": actor.user_id,
            "tenant_id": actor.tenant_id,
            "instance_id": p.lease.instance_id,
            "device_id": p.device_id,
            "session_id": env.payload["session_id"].as_str(),
            "project_id": host.scope().workspace_id(),
            "workspace_revision": revision,
        })
    });
    let response = manager
        .call_scoped(name, binding, bot, workspace, args, meta)
        .await;
    drop(guard);
    check(host, env, peer, bot)?;
    let raw = match response {
        Ok(v) => v,
        Err(agistack_core::ports::CoreError::ToolObservation(reason)) => {
            return Err(bot_ports::error(&reason))
        }
        Err(_) if bot => return Ok(json!({"outcome_unknown":true})),
        Err(e) => return Err(RuntimeError::Other(e.to_string())),
    };
    if bot {
        if raw["isError"].as_bool() == Some(true) {
            return Err(bot_ports::error("MCP tool returned an error"));
        }
        return Ok(json!({"output":raw.to_string()}));
    }
    let (parts, media) =
        parse_mcp_call_parts(&raw).map_err(|e| RuntimeError::Other(e.to_string()))?;
    let output = if host.has_stream_policy() {
        host.stream_policy(&env.to_principal(), "mcp.result", json!({"parts":parts}))
            .await?
            .as_str()
            .ok_or_else(invalid)?
            .to_string()
    } else {
        parts.join("\n")
    };
    let mut reply = json!({"output":output});
    if !media.is_empty() {
        reply["media"] = serde_json::to_value(media).map_err(|_| invalid())?
    }
    Ok(reply)
}

pub(super) fn register(host: &ScopedHostApi, instance: &Arc<Instance>) -> RuntimeResult<()> {
    let bot_enabled = bot_ports::enabled(host, &[bot_ports::MCP]);
    let h = host.clone();
    let service = instance.clone();
    host.events_intercept(
        TOPIC_TOOLS_CATALOG,
        35,
        Arc::new(move |mut env, next| {
            let h = h.clone();
            let service = service.clone();
            let bot = env.source_plugin == "agistack.bot";
            Box::pin(async move {
                if !bot || (bot_enabled && bot_ports::mcp_enabled(&h, &env.to_principal())) {
                    let mut tools = env.payload["tools"].as_array().cloned().unwrap_or_default();
                    tools.extend(catalog(&service, &h, &env, bot).await?);
                    env.payload["tools"] = Value::Array(tools);
                }
                next(env).await
            })
        }),
    )?;
    for topic in ["tools.invoke.mcp__*", bot_ports::MCP] {
        let bot = topic == bot_ports::MCP;
        if bot && !bot_enabled {
            continue;
        }
        let h = host.clone();
        let service = instance.clone();
        host.events_handle(
            topic,
            Arc::new(move |env| {
                let h = h.clone();
                let service = service.clone();
                Box::pin(async move { invoke(&service, &h, &env, bot).await })
            }),
        )?;
    }
    Ok(())
}
