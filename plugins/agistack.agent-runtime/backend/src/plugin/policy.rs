//! Narrow adapter between the actual signed policy and the privileged session
//! handles. Identity, route, approval target, preset grant and revision are
//! never copied from a guest response.
use super::*;
use agistack_contracts::{recovery::OperationStatus, ClientWireCommand};
use agistack_harness::PresetCatalog;
use agistack_plugin_sdk::native::RuntimeError;

fn invalid() -> RuntimeError {
    RuntimeError::Other("INVALID_OPERATION".into())
}

async fn ask(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    op: &str,
    input: Value,
) -> RuntimeResult<Value> {
    if host.has_stream_policy() {
        return host.stream_policy(caller, op, input).await;
    }
    // A pre-stream signed package or an embedded test adapter.
    crate::policy::dispatch(op, input).ok_or_else(invalid)
}

pub(super) async fn command(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    kind: &str,
    payload: &mut Value,
) -> RuntimeResult<()> {
    if kind == "send_message" {
        host.require_capability(&caller.tenant_id, "llm:use")?;
    }
    let input = json!({
        "kind": kind,
        "operation": !payload["operation_id"].is_null(),
        "message": payload["message"],
        "decision": payload["decision"],
        "text": payload["text"],
        "expected_turn": payload["expected_turn"],
        "expected_approval_ms": payload["expected_approval_ms"],
    });
    let action = ask(host, caller, "agent.command", input).await?;
    if !action.is_object() || action.get("reject").is_some() || !payload.is_object() {
        return Err(invalid());
    }
    match kind {
        "send_message" | "steer" => {
            let original = payload["message"].as_str().ok_or_else(invalid)?;
            let message = action["message"].as_str().ok_or_else(invalid)?;
            if message.len() > original.len().saturating_add(8192)
                || original.trim().is_empty() != message.trim().is_empty()
            {
                return Err(invalid());
            }
            payload["message"] = json!(message);
        }
        "resolve_approval" => {
            let raw = payload["decision"].as_str().ok_or_else(invalid)?;
            if action["decision"] != raw.trim().to_ascii_lowercase() {
                return Err(invalid());
            }
            payload["decision"] = action["decision"].clone();
            if payload["text"].is_null() {
                payload["text"] = action["text"].clone();
            }
        }
        "cancel" => {}
        _ => return Err(invalid()),
    }
    Ok(())
}

pub(super) async fn prepare(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    raw: &ClientWireCommand,
) -> RuntimeResult<ClientWireCommand> {
    let mut payload = json!(raw);
    let kind = payload["type"].as_str().ok_or_else(invalid)?.to_owned();
    command(host, caller, &kind, &mut payload).await?;
    serde_json::from_value(payload).map_err(|_| invalid())
}

pub(super) async fn permission(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    raw: &str,
) -> RuntimeResult<PermissionPreset> {
    let answer = ask(host, principal, "agent.permission", json!(raw)).await?;
    let parsed =
        PermissionPreset::parse(answer.as_str().ok_or_else(invalid)?).ok_or_else(invalid)?;
    if Some(parsed) != PermissionPreset::parse(raw) {
        return Err(invalid());
    }
    Ok(parsed)
}

pub(super) async fn presets(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    catalog: &PresetCatalog,
    resolve: Option<&str>,
) -> RuntimeResult<Vec<String>> {
    let items = catalog
        .list()
        .iter()
        .map(|p| json!({"id":p.id,"enabled":p.enabled,"discoverable":p.discoverable}))
        .collect::<Vec<_>>();
    let answer = ask(
        host,
        principal,
        "agent.presets",
        json!({"items":items,"resolve":resolve}),
    )
    .await?;
    let ids: Vec<String> = serde_json::from_value(answer).map_err(|_| invalid())?;
    let mut seen = BTreeSet::new();
    for id in &ids {
        let p = catalog.get(id).ok_or_else(invalid)?;
        if p.id != *id
            || !p.enabled
            || !seen.insert(id)
            || !resolve.map_or(p.discoverable, |wanted| wanted == id)
        {
            return Err(invalid());
        }
    }
    Ok(ids)
}

pub(super) async fn recover(
    host: &ScopedHostApi,
    caller: &PrincipalContext,
    evidence: Value,
) -> RuntimeResult<OperationStatus> {
    let answer = ask(host, caller, "agent.recover", evidence.clone()).await?;
    let status: OperationStatus = serde_json::from_value(answer).map_err(|_| invalid())?;
    use OperationStatus::*;
    // A guest can decline to settle an operation. It cannot invent a terminal
    // event or replay a reservation when the original execution disappeared.
    let supported = match status {
        Unknown => true,
        Completed => evidence["end"] == "completed" && evidence["cancel"] != true,
        Failed => matches!(
            evidence["end"].as_str(),
            Some("error" | "refusal" | "max_steps")
        ),
        Cancelled => evidence["end"] == "aborted",
        Rejected => {
            evidence["cancel"] == true
                && evidence["end"].is_string()
                && evidence["end"] != "aborted"
        }
        AwaitingUser => evidence["end"] == "awaiting_human",
        Cancelling => evidence["cancelling"] == true,
        Running => evidence["live"] == true && evidence["matched"] == true,
        Accepted => evidence["live"] == true && evidence["matched"] == false,
        _ => false,
    };
    if !supported {
        return Err(invalid());
    }
    Ok(status)
}
