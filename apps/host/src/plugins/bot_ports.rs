//! Scoped, protocol-only access to the model router and execution providers.
//! The caller owns approvals. Here the providers bind the approved call to the
//! authenticated owner, current tool definition and immutable workspace.

mod changes;
mod folders;
pub(super) use changes::{dispatch_acp, preview_acp};
mod inference;
mod inventory;
mod model_options;
mod pipeline;
mod providers;
mod read_receipt;
mod selection;

use agistack_runtime::{
    DeclaredPermission, EventEnvelope, EventHandleSpec, PluginManifestV2, PrincipalContext,
    RuntimeError, RuntimeResult, ScopedHostApi,
};
use serde_json::Value;

pub(super) use inference::register_model;
pub(super) use inventory::source_inventory;
pub(super) use pipeline::{
    catalog, catalog_for, checked_catalog, directories, execute, mcp_enabled, system_folder,
};
pub(super) use providers::{register_mcp, register_reference, register_workspace};

pub(super) const MODELS: &str = "llm.bot.models";
pub(super) const GENERATE: &str = "llm.bot.generate";
pub(super) const REFERENCE: &str = "tools.invoke.bot_reference";
const REFERENCE_GRANT: &str = "agistack.tools-workspace:reference";
const PUBLIC_HTTPS: &str = "network:public_https";
pub(super) const ROOT: &str = "tools.bot.root";
pub(super) const WORKSPACE: &str = "tools.invoke.bot_workspace";
pub(super) const MCP: &str = "tools.invoke.bot_mcp";

const LLM_GRANT: &str = "agistack.llm-router:generate";
const FILE_GRANT: &str = "agistack.tools-workspace:execute";
const MCP_GRANT: &str = "agistack.mcp:execute";

// A saved grant list from before the Bot integration may intentionally omit
// these handlers. Keep existing provider functionality, never widen grants.
pub(super) fn enabled(host: &ScopedHostApi, topics: &[&str]) -> bool {
    topics.iter().all(|topic| {
        host.require_capability("default", &format!("event:handle:{topic}"))
            .is_ok()
    })
}

pub(super) fn declare(manifest: &mut PluginManifestV2, topics: &[&str]) {
    for &topic in topics {
        manifest
            .permissions
            .required
            .push(format!("event:handle:{topic}"));
        manifest.events.handles.push(EventHandleSpec {
            topic: topic.into(),
            description: "Handle authorized Bot requests".into(),
            input_schema: None,
            output_schema: None,
        });
    }
    let (id, description, roles) = match topics.first().copied() {
        Some(GENERATE) => (
            LLM_GRANT,
            "Use configured models for Bot decisions",
            vec!["owner", "admin", "member"],
        ),
        Some(REFERENCE) => {
            manifest.permissions.required.push(PUBLIC_HTTPS.into());
            (
                REFERENCE_GRANT,
                "Import a public text document by HTTPS into a private Bot library",
                vec!["owner", "admin", "member"],
            )
        }
        Some(MCP) => (
            MCP_GRANT,
            "Use granted MCP tools from a Bot",
            vec!["owner", "admin"],
        ),
        _ => (
            FILE_GRANT,
            "Use Bot tools within the workspace assigned to this user",
            vec!["owner", "admin", "member"],
        ),
    };
    manifest.permissions.declares.push(DeclaredPermission {
        id: id.into(),
        description: description.into(),
        default_roles: roles.into_iter().map(str::to_string).collect(),
    });
}

fn error(reason: &str) -> RuntimeError {
    RuntimeError::Other(reason.into())
}

fn principal(env: &EventEnvelope) -> RuntimeResult<PrincipalContext> {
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

fn authorize(host: &ScopedHostApi, env: &EventEnvelope, permission: &str) -> RuntimeResult<()> {
    let actor = principal(env)?;
    host.require_capability(&actor.tenant_id, &format!("event:handle:{}", env.topic))?;
    if permission == MCP_GRANT && !mcp_enabled(host, &actor) {
        return Err(error("No tools configured for this tenant"));
    }
    host.check_principal_permission(&actor, permission)
}

fn text<'a>(value: &'a Value, key: &str) -> RuntimeResult<&'a str> {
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

#[cfg(test)]
mod integration;
