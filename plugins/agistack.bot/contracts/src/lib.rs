//! Public topic names and permissions for the Bot provider protocol.
pub mod decisions;
pub const MODELS: &str = "llm.bot.models";
pub const GENERATE: &str = "llm.bot.generate";
pub const REFERENCE: &str = "tools.invoke.bot_reference";
pub const REFERENCE_GRANT: &str = "agistack.tools-workspace:reference";
pub const PUBLIC_HTTPS: &str = "network:public_https";
pub const ROOT: &str = "tools.bot.root";
pub const WORKSPACE: &str = "tools.invoke.bot_workspace";
pub const MCP: &str = "tools.invoke.bot_mcp";

pub const LLM_GRANT: &str = "agistack.llm-router:generate";
pub const FILE_GRANT: &str = "agistack.tools-workspace:execute";
pub const MCP_GRANT: &str = "agistack.mcp:execute";

#[cfg(feature = "in-host")]
pub mod ports;
