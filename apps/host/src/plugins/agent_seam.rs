//! Thin Host capability seam (`host.agent.op`) exposing `agistack_harness::HarnessRuntime`
//! full session lifecycle, streaming turn execution, HITL approvals, and live
//! 3-frame WebSocket wire broadcasting (`wire.session_event`, `wire.stream_frame`,
//! `wire.projection`) to the portable `agistack.agent-runtime` `wasm_module` plugin.

use std::sync::Arc;

use agistack_contracts::{ServerWireFrame, SessionEventDto, SessionSnapshotDto, StreamFrameDto};
use agistack_harness::{
    event_contracts::{TOPIC_WIRE_PROJECTION, TOPIC_WIRE_SESSION_EVENT, TOPIC_WIRE_STREAM_FRAME},
    ApprovalDecision, HarnessEvent, HarnessRuntime, PermissionPreset,
};
use agistack_plugins::PluginManager;
use agistack_runtime::{EventEnvelope, PrincipalContext, RuntimeError};
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_AGENT_OP: &str = "host.agent.op";
const AGENT_PLUGIN_ID: &str = "agistack.agent-runtime";

fn normalize_tenant(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        "default".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn register_host_agent_seam(manager: &Arc<PluginManager>, harness: Arc<HarnessRuntime>) {
    let kernel = manager.kernel().clone();
    let effects = kernel.context().effects();

    // Bridge HarnessRuntime broadcast frames onto HostEventBus canonical 3-frame wire topics.
    {
        let mut rx = harness.subscribe();
        let rt_bg = Arc::clone(&harness);
        let events_bg = kernel.events().clone();
        let handle = tokio::spawn(async move {
            while let Ok(ev) = rx.recv().await {
                let (sid, topic, frame) = match ev {
                    HarnessEvent::SessionEvent {
                        session_id, event, ..
                    } => (
                        session_id.clone(),
                        TOPIC_WIRE_SESSION_EVENT,
                        ServerWireFrame::SessionEvent {
                            session_id,
                            event: SessionEventDto::from(&event),
                        },
                    ),
                    HarnessEvent::StreamFrame {
                        session_id, frame, ..
                    } => (
                        session_id.clone(),
                        TOPIC_WIRE_STREAM_FRAME,
                        ServerWireFrame::StreamFrame {
                            session_id,
                            frame: StreamFrameDto::from(&frame),
                        },
                    ),
                    HarnessEvent::Projection {
                        session_id,
                        snapshot,
                        ..
                    } => (
                        session_id.clone(),
                        TOPIC_WIRE_PROJECTION,
                        ServerWireFrame::Projection {
                            session_id,
                            snapshot: SessionSnapshotDto::from(&snapshot),
                        },
                    ),
                };
                let tenant_id = match rt_bg.read_session_header(&sid).await {
                    Ok(Some(h)) => {
                        if !h.visibility.is_public() {
                            continue;
                        }
                        normalize_tenant(&h.tenant_id)
                    }
                    _ => "default".to_string(),
                };
                if let Ok(payload) = serde_json::to_value(&frame) {
                    let mut principal = PrincipalContext::system();
                    principal.tenant_id = tenant_id;
                    let envelope = EventEnvelope::new(topic, AGENT_PLUGIN_ID, &principal, payload);
                    let _ = events_bg.publish(envelope).await;
                }
            }
        });
        effects.push_sync(move || {
            handle.abort();
        });
    }

    let _ = kernel.events().handle(
        "host",
        TOPIC_HOST_AGENT_OP,
        Arc::new(move |env| {
            let harness = Arc::clone(&harness);
            let tenant_id = normalize_tenant(&env.tenant_id);
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "route" => {
                        let method = env
                            .payload
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("GET");
                        let path = env
                            .payload
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let body = env
                            .payload
                            .get("body")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        let query = env
                            .payload
                            .get("query")
                            .and_then(Value::as_object)
                            .cloned()
                            .unwrap_or_default();
                        handle_agent_route(&harness, &tenant_id, method, path, &query, &body).await
                    }
                    "event" => {
                        let topic = env
                            .payload
                            .get("topic")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let payload = env
                            .payload
                            .get("payload")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        handle_agent_event(&harness, &tenant_id, topic, &payload).await
                    }
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.agent.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}

async fn handle_agent_route(
    harness: &Arc<HarnessRuntime>,
    tenant_id: &str,
    method: &str,
    path: &str,
    query: &serde_json::Map<String, Value>,
    body: &Value,
) -> Result<Value, RuntimeError> {
    match (method, path) {
        ("GET", "/presets") => {
            let items: Vec<Value> = harness
                .presets()
                .list()
                .into_iter()
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "display_name": p.display_name,
                    })
                })
                .collect();
            Ok(json!({ "presets": items }))
        }
        ("GET", "/permissions") => {
            let preset = format!("{:?}", harness.permission_preset()).to_lowercase();
            Ok(json!({ "preset": preset }))
        }
        ("PUT", "/permissions") => {
            let raw = body
                .get("preset")
                .and_then(Value::as_str)
                .unwrap_or("full_access");
            let preset = match raw {
                "read_only" => PermissionPreset::ReadOnly,
                "workspace_write" => PermissionPreset::WorkspaceWrite,
                "full_access" => PermissionPreset::FullAccess,
                other => {
                    return Err(RuntimeError::Other(format!(
                        "invalid permission preset: {other}"
                    )));
                }
            };
            harness.set_permission_preset(preset);
            Ok(json!({ "preset": raw }))
        }
        ("GET", "/sessions") => {
            let headers = harness
                .list_session_headers()
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            let items: Vec<Value> = headers
                .into_iter()
                .filter(|h| h.visibility.is_public() && normalize_tenant(&h.tenant_id) == tenant_id)
                .map(|h| {
                    json!({
                        "id": h.session_id,
                        "session_id": h.session_id,
                        "title": h.title,
                        "workspace_root": h.workspace_root,
                        "pinned": h.pinned,
                        "archived": h.archived,
                        "created_at_ms": h.created_at_ms,
                        "updated_at_ms": h.updated_at_ms,
                    })
                })
                .collect();
            Ok(json!({ "sessions": items }))
        }
        ("POST", "/sessions") => {
            let sid = body
                .get("session_id")
                .or_else(|| body.get("id"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("sess-{}", uuid::Uuid::new_v4()));
            let title = body
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| Some("New Session".to_string()));
            let preset_id = body
                .get("preset_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            let workspace_root = body
                .get("workspace_root")
                .and_then(Value::as_str)
                .map(str::to_string);
            harness
                .create_session_header_for_tenant(
                    &sid,
                    tenant_id,
                    title.clone(),
                    preset_id.clone(),
                    workspace_root.clone(),
                )
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            Ok(json!({
                "id": sid,
                "session_id": sid,
                "title": title,
                "preset_id": preset_id,
                "workspace_root": workspace_root,
            }))
        }
        ("GET", "/sessions/search") => {
            let q = query.get("q").and_then(Value::as_str).unwrap_or("");
            let limit = query
                .get("limit")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(20);
            let hits = harness
                .search_sessions_for_tenant(q, tenant_id, limit)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            serde_json::to_value(hits).map_err(|e| RuntimeError::Other(e.to_string()))
        }
        ("GET", p) if p.starts_with("/sessions/") && !p[10..].contains('/') => {
            let id = &p[10..];
            let snap = harness
                .snapshot(id)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            let dto = SessionSnapshotDto::from(&snap);
            serde_json::to_value(&dto).map_err(|e| RuntimeError::Other(e.to_string()))
        }
        ("DELETE", p) if p.starts_with("/sessions/") && !p[10..].contains('/') => {
            let id = &p[10..];
            let deleted = harness
                .delete_session_for_tenant(id, tenant_id)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            Ok(json!({ "session_id": id, "deleted": deleted }))
        }
        ("PUT", p) if p.starts_with("/sessions/") && p.ends_with("/title") => {
            let id = p
                .trim_start_matches("/sessions/")
                .trim_end_matches("/title");
            let title = body.get("title").and_then(Value::as_str).unwrap_or("");
            let renamed = harness
                .rename_session_for_tenant(id, title, tenant_id)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            Ok(json!({ "session_id": id, "renamed": renamed, "title": title }))
        }
        ("POST", p) if p.starts_with("/sessions/") && p.ends_with("/messages") => {
            let id = p
                .trim_start_matches("/sessions/")
                .trim_end_matches("/messages")
                .to_string();
            let text = body
                .get("content")
                .or_else(|| body.get("text"))
                .or_else(|| body.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let rt = Arc::clone(harness);
            let tenant = tenant_id.to_string();
            let sid_bg = id.clone();
            tokio::spawn(async move {
                let _ = rt
                    .send_message_with_attachments_for_tenant(&sid_bg, &text, &tenant, None, &[])
                    .await;
            });
            Ok(json!({ "accepted": true, "session_id": id }))
        }
        ("POST", p) if p.starts_with("/sessions/") && p.ends_with("/cancel") => {
            let id = p
                .trim_start_matches("/sessions/")
                .trim_end_matches("/cancel");
            let cancelled = harness.cancel_session_for_tenant(id, tenant_id).await;
            Ok(json!({ "session_id": id, "cancelled": cancelled }))
        }
        ("POST", p) if p.starts_with("/sessions/") && p.ends_with("/fork") => {
            let parent_id = p.trim_start_matches("/sessions/").trim_end_matches("/fork");
            let child_id = body
                .get("child_session_id")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("sess-{}", uuid::Uuid::new_v4()));
            let _ = harness
                .fork_session_for_tenant(parent_id, &child_id, tenant_id)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            Ok(json!({ "parent_id": parent_id, "session_id": child_id }))
        }
        ("GET", p) if p.starts_with("/sessions/") && p.ends_with("/approvals") => {
            let id = p
                .trim_start_matches("/sessions/")
                .trim_end_matches("/approvals");
            let pending = harness.list_pending_approvals(id);
            serde_json::to_value(pending).map_err(|e| RuntimeError::Other(e.to_string()))
        }
        ("POST", p) if p.starts_with("/sessions/") && p.contains("/approvals/") => {
            let rest = p.trim_start_matches("/sessions/");
            let (id, call_id) = rest
                .split_once("/approvals/")
                .ok_or_else(|| RuntimeError::Other("invalid approval path".into()))?;
            let decision_str = body
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("deny");
            let decision = match decision_str {
                "approve" | "allow" | "allow_once" => ApprovalDecision::ApproveOnce,
                "allow_session" | "allow_always" => ApprovalDecision::ApproveSession,
                _ => ApprovalDecision::Deny {
                    reason: body
                        .get("reason")
                        .and_then(Value::as_str)
                        .unwrap_or("denied by user")
                        .to_string(),
                },
            };
            let _ = harness
                .resolve_approval_for_tenant(id, tenant_id, call_id, decision)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            Ok(json!({ "resolved": true, "call_id": call_id }))
        }
        _ => Err(RuntimeError::Other(format!("not found: {method} {path}"))),
    }
}

async fn handle_agent_event(
    harness: &Arc<HarnessRuntime>,
    tenant_id: &str,
    topic: &str,
    payload: &Value,
) -> Result<Value, RuntimeError> {
    match topic {
        "agent.command.authorize" => {
            let sid = payload
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("missing session_id".into()))?;
            let create = payload
                .get("create_if_missing")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let header = if let Some(h) = harness
                .read_session_header(sid)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?
            {
                if normalize_tenant(&h.tenant_id) != tenant_id {
                    return Err(RuntimeError::Other("denied: cross-tenant session".into()));
                }
                Some(h)
            } else if create {
                harness
                    .create_session_header_for_tenant(
                        sid,
                        tenant_id,
                        Some("Session".to_string()),
                        None,
                        None,
                    )
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?;
                harness
                    .read_session_header(sid)
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?
            } else {
                return Err(RuntimeError::Other(format!("session not found: {sid}")));
            };
            let ws_root = header.as_ref().and_then(|h| h.workspace_root.clone());
            Ok(json!({
                "session_id": sid,
                "tenant_id": tenant_id,
                "workspace_root": ws_root,
            }))
        }
        "agent.command.snapshot" => {
            let sid = payload
                .get("session_id")
                .and_then(Value::as_str)
                .ok_or_else(|| RuntimeError::Other("missing session_id".into()))?;
            let snap = harness
                .snapshot(sid)
                .await
                .map_err(|e| RuntimeError::Other(e.to_string()))?;
            serde_json::to_value(SessionSnapshotDto::from(&snap))
                .map_err(|e| RuntimeError::Other(e.to_string()))
        }
        "agent.command.cancel" => {
            let sid = payload
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let cancelled = harness.cancel_session_for_tenant(sid, tenant_id).await;
            Ok(json!({ "cancelled": cancelled }))
        }
        _ => Ok(json!({ "handled": true, "topic": topic })),
    }
}
