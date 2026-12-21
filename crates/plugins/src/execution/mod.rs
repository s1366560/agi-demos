//! Runtime adapters for disk-installed plugin packages.
mod mcp_sidecar;
mod package;
pub mod wasm_host;
pub(crate) use mcp_sidecar::PublishedSidecars;
pub(crate) use package::PackageZeroPrivilegePlugin;
