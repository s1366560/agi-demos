//! Narrowing turn-override and bounded inline-attachment parsing helpers for
//! `agent.command.send_message`.

use agistack_harness::{
    persist_inline_attachments, HarnessRuntime, InlineAttachmentInput, TurnExecutionOverrides,
};
use agistack_plugin_sdk::native::{RuntimeError, RuntimeResult};
use serde_json::Value;

pub(super) struct ParsedSendOverrides {
    pub overrides: TurnExecutionOverrides,
    pub inline_attachments: Vec<InlineAttachmentInput>,
}

pub(super) fn parse_send_overrides(payload: &Value) -> RuntimeResult<ParsedSendOverrides> {
    let allowed_tools_override = match payload.get("allowed_tools_override") {
        None | Some(Value::Null) => None,
        Some(Value::Array(arr)) => {
            let mut tools = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item.as_str().ok_or_else(|| {
                    RuntimeError::Other(
                        "invalid allowed_tools_override: elements must be strings".into(),
                    )
                })?;
                tools.push(s.to_string());
            }
            Some(tools)
        }
        Some(_) => {
            return Err(RuntimeError::Other(
                "invalid allowed_tools_override: expected array of strings".into(),
            ));
        }
    };

    let system_prompt_override = match payload.get("system_prompt_override") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(RuntimeError::Other(
                "invalid system_prompt_override: expected string".into(),
            ));
        }
    };

    let max_steps_override = match payload.get("max_steps_override") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let raw = v.as_u64().ok_or_else(|| {
                RuntimeError::Other("invalid max_steps_override: expected positive integer".into())
            })?;
            let steps = u32::try_from(raw).map_err(|_| {
                RuntimeError::Other("invalid max_steps_override: value out of u32 range".into())
            })?;
            Some(steps)
        }
    };

    let inline_attachments = match payload.get("inline_attachments") {
        None | Some(Value::Null) => Vec::new(),
        Some(val) => serde_json::from_value::<Vec<InlineAttachmentInput>>(val.clone())
            .map_err(|e| RuntimeError::Other(format!("invalid inline_attachments: {e}")))?,
    };

    Ok(ParsedSendOverrides {
        overrides: TurnExecutionOverrides {
            allowed_tools_override,
            system_prompt_override,
            max_steps_override,
        },
        inline_attachments,
    })
}

pub(super) async fn ingest_inline_attachments(
    rt: &HarnessRuntime,
    session_id: &str,
    owner_tenant: &str,
    private_caller: Option<&agistack_plugin_sdk::native::EventEnvelope>,
    inline: &[InlineAttachmentInput],
    attachment_ids: &mut Vec<String>,
) -> RuntimeResult<()> {
    if inline.is_empty() {
        return Ok(());
    }
    let store = rt
        .attachments()
        .ok_or_else(|| RuntimeError::Other("attachment store unavailable".into()))?;
    let _turn_guard = rt.session_turn_lock(session_id).await;
    let hdr = rt
        .read_session_header(session_id)
        .await
        .map_err(|e| RuntimeError::Other(e.to_string()))?
        .ok_or_else(|| RuntimeError::Other(format!("session '{session_id}' not found")))?;
    super::super::auth::check_visibility(&hdr, private_caller)
        .map_err(|e| e.into_runtime_error())?;
    if super::super::auth::normalize_tenant_id(&hdr.tenant_id) != owner_tenant {
        return Err(RuntimeError::Other(format!(
            "cross-tenant access denied for session '{session_id}'"
        )));
    }
    let saved = persist_inline_attachments(store.as_ref(), session_id, inline)
        .map_err(|e| RuntimeError::Other(e.to_string()))?;
    attachment_ids.extend(saved);
    Ok(())
}
