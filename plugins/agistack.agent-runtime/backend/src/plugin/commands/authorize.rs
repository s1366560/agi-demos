//! Return session metadata only after the existing visibility and tenant checks.
use super::*;
use agistack_harness::HarnessRuntime;
use agistack_plugin_sdk::native::EventEnvelope;

pub(super) async fn authorize(rt: Arc<HarnessRuntime>, env: EventEnvelope) -> RuntimeResult<Value> {
    let req = agistack_agent_runtime_contracts::AuthorizeSession::from_payload(&env.payload);
    let sid = req.session_id;
    let owner = if req.create_if_missing {
        ensure_or_authorize_session(
            &rt,
            sid,
            &env.tenant_id,
            env.caller_superadmin,
            events::private_caller(&env),
        )
        .await
        .map_err(|e| e.into_runtime_error())?
    } else {
        authorize_existing_session(
            &rt,
            sid,
            &env.tenant_id,
            env.caller_superadmin,
            events::private_caller(&env),
        )
        .await
        .map_err(|e| e.into_runtime_error())?
    };
    let mut answer = json!({ "session_id":sid,"tenant_id":owner });
    if env.source_plugin == "agistack.orchestration"
        && env.caller_auth_method == "schedule"
        && !req.create_if_missing
    {
        let header = rt
            .read_session_header(sid)
            .await
            .map_err(|_| RuntimeError::Other("session unavailable".into()))?
            .filter(|h| h.visibility.is_public() && h.tenant_id == owner)
            .ok_or_else(|| RuntimeError::Other("session not found".into()))?;
        answer["session_created_at_ms"] = json!(header.created_at_ms);
    }
    if req.include_workspace {
        let (pinned, binding) = rt
            .pinned_workspace(sid, &owner)
            .await
            .map_err(|e| RuntimeError::Other(e.to_string()))?;
        answer["workspace_root"] = json!(pinned);
        if let Some(binding) = binding {
            answer["workspace_binding"] = json!(
                agistack_contracts::SessionWorkspaceBindingDto::from(binding)
            );
        }
    }
    Ok(answer)
}
