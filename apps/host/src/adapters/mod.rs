//! Concrete host ports. Profile selection and plugin registration stay in the bootloader.

pub mod sandbox_adapter;
mod sqlite;
mod vault;

pub use sqlite::{load_legacy_settings_map, SqliteScopedStorageAdapter};
#[cfg(test)]
pub use vault::BootProviderKeys;
pub use vault::VaultScopedSecretAdapter;

pub use sandbox_adapter::{HostSandboxConfig, HostScopedSandboxAdapter};
