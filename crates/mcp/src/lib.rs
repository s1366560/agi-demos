//! `agistack-mcp`: unified concurrent Rust MCP client supporting stdio,
//! Streamable HTTP, and WebSocket transports with live `tools/list_changed` resync.

pub mod http_ws;
pub mod manager;
mod pending;
pub mod protocol;
pub mod secret_store;
pub mod stdio;

pub use http_ws::{StreamableHttpMcpClient, WebSocketMcpClient};
pub use manager::McpManager;
pub use protocol::{
    derive_mcp_risk, parse_mcp_call_result, parse_namespaced_tool, McpError, McpServerConfig,
    McpToolAnnotations, McpToolInfo, McpTransportConfig, MAX_MCP_INLINE_MEDIA_BASE64_BYTES,
    MCP_PROTOCOL_VERSION,
};
pub use secret_store::{InMemoryMcpSecretStore, McpSecretStore};
pub use stdio::StdioMcpClient;

/// Prefer the explicitly configured sidecar, then the packaged sibling or PATH.
pub fn resolve_sidecar_bin(configured: &str, default_bin_name: &str) -> String {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(default_bin_name);
            if candidate.is_file() {
                return candidate.to_string_lossy().to_string();
            }
            #[cfg(windows)]
            {
                let exe_candidate = dir.join(format!("{default_bin_name}.exe"));
                if exe_candidate.is_file() {
                    return exe_candidate.to_string_lossy().to_string();
                }
            }
        }
    }
    default_bin_name.to_string()
}
