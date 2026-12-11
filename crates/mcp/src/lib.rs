//! `agistack-mcp`: unified concurrent Rust MCP client supporting stdio,
//! Streamable HTTP, and WebSocket transports with live `tools/list_changed` resync.

pub mod http_ws;
pub mod manager;
pub mod protocol;
pub mod secret_store;
pub mod stdio;

pub use http_ws::{StreamableHttpMcpClient, WebSocketMcpClient};
pub use manager::McpManager;
pub use protocol::{
    parse_namespaced_tool, McpError, McpServerConfig, McpToolInfo, McpTransportConfig,
    MCP_PROTOCOL_VERSION,
};
pub use secret_store::{InMemoryMcpSecretStore, McpSecretStore};
pub use stdio::StdioMcpClient;
