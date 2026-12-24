use super::*;
use agistack_runtime::EffectStack;

/// Helper for any plugin exposing a `ToolHost` onto `HostEventBus` via `ScopedHostApi`.
pub fn register_tool_host_on_event_bus(
    host: &agistack_runtime::ScopedHostApi,
    tool_host: Arc<dyn ToolHost>,
    read_only_tools: &[&str],
    mutating_tools: &[&str],
    elevated_tools: &[&str],
) -> agistack_runtime::RuntimeResult<()> {
    register_scoped_tool_host(
        host,
        tool_host.clone(),
        read_only_tools,
        mutating_tools,
        elevated_tools,
        move |_| Ok(tool_host.clone()),
    )
}

/// Bind dispatch to a caller-specific tool host while retaining shared definitions.
pub fn register_scoped_tool_host(
    host: &agistack_runtime::ScopedHostApi,
    tool_host: Arc<dyn ToolHost>,
    read_only_tools: &[&str],
    mutating_tools: &[&str],
    elevated_tools: &[&str],
    select: impl Fn(&EventEnvelope) -> agistack_runtime::RuntimeResult<Arc<dyn ToolHost>>
        + Send
        + Sync
        + 'static,
) -> agistack_runtime::RuntimeResult<()> {
    let select = Arc::new(select);
    let plugin_id = host.plugin_id().to_string();
    let defs = tool_host.tool_definitions().unwrap_or_default();
    if defs.is_empty() {
        return Ok(());
    }

    let catalog_items: Vec<Value> = defs
        .iter()
        .map(|d| {
            let in_ro = read_only_tools.contains(&d.name.as_str());
            let in_mut = mutating_tools.contains(&d.name.as_str());
            let in_elev = elevated_tools.contains(&d.name.as_str());
            let (ro, muta, elev, consent) = if !in_ro && !in_mut && !in_elev {
                let risk = tool_host.tool_risk(&d.name);
                (
                    risk.read_only,
                    risk.mutating,
                    risk.elevated,
                    risk.host_consent_surface,
                )
            } else if in_ro && (in_mut || in_elev) {
                (false, true, true, false)
            } else {
                (
                    in_ro,
                    in_mut || in_elev,
                    in_elev,
                    tool_host.tool_risk(&d.name).host_consent_surface,
                )
            };
            json!({
                "plugin_id": plugin_id,
                "name": d.name,
                "description": d.description,
                "input_schema": d.input_schema,
                "read_only": ro,
                "mutating": muta,
                "elevated": elev,
                "host_consent_surface": consent,
            })
        })
        .collect();

    host.events_intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(move |mut env, next| {
            let extra = catalog_items.clone();
            Box::pin(async move {
                let mut tools = env
                    .payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                tools.extend(extra);
                env.payload["tools"] = Value::Array(tools);
                next(env).await
            })
        }),
    )?;

    for def in defs {
        let name = def.name.clone();
        let select = Arc::clone(&select);
        host.events_handle(
            tool_invoke_topic(&name),
            Arc::new(move |env| {
                let select = Arc::clone(&select);
                let tname = name.clone();
                Box::pin(async move {
                    let (env, th_inner) = if env
                        .payload
                        .get("workspace_snapshot")
                        .and_then(Value::as_str)
                        .is_some_and(|s| s.starts_with("bound:"))
                    {
                        workspace::blocking(move || {
                            let th = select(&env)?;
                            Ok((env, th))
                        })
                        .await?
                    } else {
                        let th = select(&env)?;
                        (env, th)
                    };
                    let args = env
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| env.payload.clone());
                    let raw = serde_json::to_string(&args)
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let call_id = env
                        .payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let result = th_inner
                        .call_with_context(call_id, &tname, &raw)
                        .await
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let mut resp = json!({ "output": result.output_json });
                    if !result.media.is_empty() {
                        resp["media"] = serde_json::to_value(&result.media)
                            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    }
                    Ok(resp)
                })
            }),
        )?;
    }
    Ok(())
}

/// Mount any `ToolHost` directly onto a [`HostEventBus`] using each tool's declared
/// [`ToolHost::tool_risk`] metadata, registering disposal into `effects`.
pub fn mount_tool_host_on_bus(
    bus: &HostEventBus,
    plugin_id: impl Into<String>,
    tool_host: Arc<dyn ToolHost>,
    effects: &EffectStack,
) {
    let plugin_id = plugin_id.into();
    let defs = tool_host.tool_definitions().unwrap_or_default();
    if defs.is_empty() {
        return;
    }
    let catalog_items: Vec<Value> = defs
        .iter()
        .map(|d| {
            let risk = tool_host.tool_risk(&d.name);
            json!({
                "plugin_id": plugin_id,
                "name": d.name,
                "description": d.description,
                "input_schema": d.input_schema,
                "read_only": risk.read_only,
                "mutating": risk.mutating,
                "elevated": risk.elevated,
                "host_consent_surface": risk.host_consent_surface,
            })
        })
        .collect();

    bus.intercept(
        TOPIC_TOOLS_CATALOG,
        20,
        Arc::new(move |mut env, next| {
            let extra = catalog_items.clone();
            Box::pin(async move {
                let mut tools = env
                    .payload
                    .get("tools")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                tools.extend(extra);
                env.payload["tools"] = Value::Array(tools);
                next(env).await
            })
        }),
        effects,
    );

    for def in defs {
        let name = def.name.clone();
        let th = Arc::clone(&tool_host);
        let _ = bus.handle(
            &plugin_id,
            tool_invoke_topic(&name),
            Arc::new(move |env| {
                let th_inner = Arc::clone(&th);
                let tname = name.clone();
                Box::pin(async move {
                    let args = env
                        .payload
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| env.payload.clone());
                    let raw = serde_json::to_string(&args)
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let call_id = env
                        .payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let result = th_inner
                        .call_with_context(call_id, &tname, &raw)
                        .await
                        .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    let mut resp = json!({ "output": result.output_json });
                    if !result.media.is_empty() {
                        resp["media"] = serde_json::to_value(&result.media)
                            .map_err(|e| agistack_runtime::RuntimeError::Other(e.to_string()))?;
                    }
                    Ok(resp)
                })
            }),
            effects,
        );
    }
}
