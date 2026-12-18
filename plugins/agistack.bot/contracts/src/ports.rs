//! Caller and tenant checks shared by providers of the Bot event protocol.
use agistack_plugin_sdk::native::{
    EventEnvelope, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::Value;

pub use super::*;

// A saved grant list from before the Bot integration may intentionally omit
// these handlers. Keep existing provider functionality, never widen grants.
pub fn enabled(host: &ScopedHostApi, topics: &[&str]) -> bool {
    topics.iter().all(|topic| {
        host.require_capability("default", &format!("event:handle:{topic}"))
            .is_ok()
    })
}

pub fn mcp_eligible(host: &ScopedHostApi, principal: &PrincipalContext) -> bool {
    principal.tenant_id == "default"
        && if host.runtime_profile().eq_ignore_ascii_case("cloud") {
            principal.is_platform_superadmin()
        } else {
            matches!(principal.role.as_str(), "owner" | "admin")
        }
}

pub fn mcp_enabled(host: &ScopedHostApi, principal: &PrincipalContext) -> bool {
    mcp_eligible(host, principal)
        && host
            .check_principal_permission(principal, MCP_GRANT)
            .is_ok()
}

pub fn error(reason: &str) -> RuntimeError {
    RuntimeError::Other(reason.into())
}

pub fn principal(env: &EventEnvelope) -> RuntimeResult<PrincipalContext> {
    let actor = env.to_principal();
    if env.source_plugin != "agistack.bot"
        || env.payload.get("principal").is_some()
        || actor.tenant_id.is_empty()
        || actor.user_id.is_empty()
        || matches!(
            env.caller_auth_method.as_str(),
            "" | "none" | "system" | "anonymous"
        )
    {
        return Err(error("Invalid Bot event source or principal"));
    }
    Ok(actor)
}

pub fn authorize(host: &ScopedHostApi, env: &EventEnvelope, permission: &str) -> RuntimeResult<()> {
    let actor = principal(env)?;
    host.require_capability(&actor.tenant_id, &format!("event:handle:{}", env.topic))?;
    if permission == MCP_GRANT && !mcp_enabled(host, &actor) {
        return Err(error("No tools configured for this tenant"));
    }
    host.check_principal_permission(&actor, permission)
}

pub fn text<'a>(value: &'a Value, key: &str) -> RuntimeResult<&'a str> {
    value[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| RuntimeError::Other(format!("Missing {key}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_mismatched_identity_and_source() {
        let owner = PrincipalContext::local_desktop();
        let mut env = EventEnvelope::new("tools.bot.root", "agistack.bot", &owner, json!({}));
        assert_eq!(principal(&env).unwrap(), env.to_principal());
        env.payload["principal"] = json!({"role":"superadmin"});
        assert!(principal(&env).is_err());
        env.payload = json!({});
        env.user_id.clear();
        assert!(principal(&env).is_err());
        env.user_id = owner.user_id;
        env.source_plugin = "another".into();
        assert!(principal(&env).is_err());
    }
}
