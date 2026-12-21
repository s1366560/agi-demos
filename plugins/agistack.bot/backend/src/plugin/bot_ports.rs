//! The Bot can only request services from the authenticated provider.
mod changes;
mod pipeline;
mod read_receipt;
mod selection;
use agistack_bot_contracts::ports::{error, mcp_eligible, text, FILE_GRANT, ROOT};
pub use agistack_bot_contracts::ports::{GENERATE, MCP, MODELS, REFERENCE, WORKSPACE};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
pub use changes::{dispatch_acp, preview_acp};
pub(super) use pipeline::resolve_catalog;
pub use pipeline::{catalog, catalog_for, checked_catalog, directories, execute, system_folder};
use serde_json::{json, Value};
pub(super) fn provider(host: &ScopedHostApi, tenant: &str, topic: &str) -> RuntimeResult<String> {
    let capability = match topic {
        GENERATE | MODELS => "capability:llm",
        ROOT | WORKSPACE | REFERENCE => "capability:workspace-tools",
        MCP => "capability:mcp",
        "bot.agent.v1" => "capability:bot.agent.v1",
        "bot.acp.v1" => "capability:bot.acp.v1",
        _ => return Err(error("unknown Bot provider")),
    };
    host.request_provider(tenant, capability, topic)
}

pub(super) async fn request(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    topic: &str,
    input: Value,
) -> RuntimeResult<Value> {
    let owner = provider(host, &p.tenant_id, topic)?;
    host.events_request_to(p, &owner, topic, input).await
}

pub(super) fn permission(
    host: &ScopedHostApi,
    p: &PrincipalContext,
    topic: &str,
    permission: &str,
) -> RuntimeResult<()> {
    let owner = provider(host, &p.tenant_id, topic)?;
    host.check_provider_permission(p, &owner, permission, topic)
}

fn mcp_enabled(host: &ScopedHostApi, p: &PrincipalContext) -> bool {
    mcp_eligible(host, p) && permission(host, p, MCP, agistack_bot_contracts::MCP_GRANT).is_ok()
}

pub async fn source_inventory(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
) -> RuntimeResult<Value> {
    request(
        host,
        principal,
        ROOT,
        json!({"workspace":folder, "source_inventory":true}),
    )
    .await
}

/// A managed Bot grant is narrower than the local desktop account's full
/// workspace list. Never return desktop candidates in that configuration.
pub(super) async fn workspace_snapshot(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    input: Value,
) -> RuntimeResult<Value> {
    let denied = || error("Desktop workspace unavailable");
    if !matches!(host.runtime_profile(), "desktop" | "test")
        || !principal.is_platform_superadmin()
        || principal.tenant_id != "default"
        || input["bot_workspaces"] != true
    {
        return Err(denied());
    }
    host.check_principal_permission(principal, "agistack.dev-workspace:read")?;
    permission(host, principal, WORKSPACE, FILE_GRANT)?;
    // Ask the same file provider that enforces the local or managed root.
    request(host, principal, ROOT, input).await
}
