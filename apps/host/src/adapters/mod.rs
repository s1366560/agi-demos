//! Concrete host ports. Profile selection and plugin registration stay in the bootloader.

pub mod sandbox_adapter;
pub mod scoped_subprocess;
mod sqlite;
mod vault;

pub use sqlite::{load_legacy_settings_map, SqliteScopedStorageAdapter};
pub use vault::VaultScopedSecretAdapter;
