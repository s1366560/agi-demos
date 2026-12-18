//! The guest receives shape and opaque folder indices. Resolved paths, session
//! access, process handles, command bytes and publication stay in this adapter.
use agistack_plugin_sdk::native::{
    PluginHttpRequest, PluginHttpResponse, PrincipalContext, ScopedHostApi,
};
use serde_json::{json, Value};

fn unavailable() -> PluginHttpResponse {
    PluginHttpResponse::error(503, "workspace policy unavailable")
}

async fn ask(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    op: &str,
    input: Value,
) -> Result<Value, PluginHttpResponse> {
    if host.has_stream_policy() {
        host.stream_policy(principal, op, input)
            .await
            .map_err(|_| unavailable())
    } else {
        crate::policy::dispatch(op, input).ok_or_else(unavailable)
    }
}

pub(crate) async fn terminal_size(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    cols: Option<u16>,
    rows: Option<u16>,
) -> Result<(u16, u16), PluginHttpResponse> {
    let value = ask(
        host,
        principal,
        "terminal.size",
        json!({"cols":cols,"rows":rows}),
    )
    .await?;
    let cols = value["cols"]
        .as_u64()
        .filter(|v| (20..=400).contains(v))
        .ok_or_else(unavailable)?;
    let rows = value["rows"]
        .as_u64()
        .filter(|v| (5..=160).contains(v))
        .ok_or_else(unavailable)?;
    Ok((cols as u16, rows as u16))
}

pub(crate) async fn query(
    host: &ScopedHostApi,
    req: &PluginHttpRequest,
) -> Result<(usize, bool), PluginHttpResponse> {
    let limit = req.query_param("limit").and_then(|v| v.parse::<u64>().ok());
    let value = ask(
        host,
        &req.principal,
        "workspace.query",
        json!({"limit":limit,"show_hidden":req.query_param("show_hidden")}),
    )
    .await?;
    let count = value["limit"]
        .as_u64()
        .filter(|n| *n <= limit.unwrap_or(10_000).min(10_000))
        .ok_or_else(unavailable)?;
    let hidden = value["show_hidden"].as_bool().ok_or_else(unavailable)?;
    Ok((count as usize, hidden))
}

pub(crate) async fn select(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folders: &[String],
) -> Result<Vec<String>, PluginHttpResponse> {
    if folders.is_empty() {
        return Ok(Vec::new());
    }
    let mut indices = std::collections::HashMap::new();
    let mut unique = Vec::new();
    let handles: Vec<_> = folders
        .iter()
        .map(|path| {
            *indices.entry(path).or_insert_with(|| {
                unique.push(Some(path));
                unique.len() - 1
            })
        })
        .collect();
    let response = ask(
        host,
        principal,
        "workspace.selection",
        json!({"size":unique.len(),"handles":handles}),
    )
    .await?;
    let order: Vec<usize> = serde_json::from_value(response).map_err(|_| unavailable())?;
    // A package may reorder secondary mounts, never substitute a primary,
    // drop an explicit mount, or introduce an unrequested directory.
    if order.len() != unique.len() || order.first() != Some(&0) {
        return Err(unavailable());
    }
    order
        .into_iter()
        .map(|i| {
            unique
                .get_mut(i)
                .and_then(Option::take)
                .cloned()
                .ok_or_else(unavailable)
        })
        .collect()
}
