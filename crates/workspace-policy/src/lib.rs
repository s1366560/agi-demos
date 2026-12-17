//! Shared directory policy used at admission and before every execution.
mod binding;
pub use binding::bound_workspace_roots;
pub mod dev_workspace_auth;
pub mod dev_workspace_fs;
pub mod git;

use agistack_core::ports::{CoreError, CoreResult};
#[cfg(feature = "in-host")]
mod dispatch;
#[cfg(feature = "in-host")]
pub use dispatch::{resolve_call_roots, resolve_scoped_call_roots};

/// Bind a turn to its ordered workspace grants without disclosing mount paths
/// on the event bus. A digest is a consistency check, never an authorization.
pub fn workspace_snapshot_digest(roots: &[std::path::PathBuf]) -> CoreResult<String> {
    let input = serde_json::to_string(roots)
        .map_err(|e| CoreError::Tool(format!("invalid workspace snapshot: {e}")))?;
    agistack_core::tool_permission::permission_input_digest(&input)
}

/// Validate an individual workspace or transport argument before dispatch.
pub fn validate_safe_token(label: &str, value: &str) -> CoreResult<()> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Plan(format!("{label} cannot be empty")));
    }
    if trimmed.starts_with('-')
        || trimmed
            .chars()
            .any(|c| matches!(c, ';' | '&' | '|' | '$' | '`' | '\n' | '\r' | '\0'))
    {
        return Err(CoreError::Plan(format!(
            "unsafe characters in {label}: '{value}'"
        )));
    }
    Ok(())
}
