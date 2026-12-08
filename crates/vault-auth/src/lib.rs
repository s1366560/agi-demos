//! Application-managed encrypted credential storage and cryptographic authentication primitives.

pub mod application_vault;
pub mod private_file_permissions;
pub mod secrets;

pub use application_vault::{ApplicationCredentialVault, ApplicationVaultError};
pub use secrets::{
    decrypt_secret, encrypt_secret, generate_api_key, generate_device_user_code,
    generate_urlsafe_token, hash_password, sha256_hex, verify_password,
};
