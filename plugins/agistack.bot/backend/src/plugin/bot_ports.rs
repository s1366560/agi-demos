//! The Bot can only request services from the authenticated provider.
mod changes;
mod pipeline;
mod read_receipt;
mod selection;
use agistack_bot_contracts::ports::{error, mcp_enabled, text, FILE_GRANT, ROOT};
pub use agistack_bot_contracts::ports::{GENERATE, MCP, MODELS, REFERENCE, WORKSPACE};
use agistack_plugin_sdk::native::{PrincipalContext, RuntimeResult, ScopedHostApi};
pub use changes::{dispatch_acp, preview_acp};
pub use pipeline::{catalog, catalog_for, checked_catalog, directories, execute, system_folder};
use serde_json::{json, Value};
const TOOLS_PLUGIN_ID: &str = "agistack.tools-workspace";
const MCP_PLUGIN_ID: &str = "agistack.mcp";
pub async fn source_inventory(
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    folder: &str,
) -> RuntimeResult<Value> {
    host.events_request_to(
        principal,
        TOOLS_PLUGIN_ID,
        ROOT,
        json!({"workspace":folder, "source_inventory":true}),
    )
    .await
}
