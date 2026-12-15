//! Runtime adapters for disk-installed plugin packages.
mod package;
pub mod wasm_host;
pub(crate) use package::PackageZeroPrivilegePlugin;
