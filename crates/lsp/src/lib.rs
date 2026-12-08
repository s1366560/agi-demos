//! `memstack-lsp`: closed 4-operation stdio LSP client with workspace containment.

pub mod client;
pub mod framing;

pub use client::{LspError, LspHost, LspOperation, LspServerConfig};
pub use framing::{read_message, write_message, FramingError};
