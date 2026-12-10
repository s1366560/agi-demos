//! Application-managed encrypted credential storage, cryptographic secret helpers,
//! and Host multi-tenant Identity / User / RBAC / OAuth PKCE / `as_sk_` API key primitives.

pub mod application_vault;
pub mod auth;
pub mod private_file_permissions;
pub mod secrets;
pub mod tenant_store;

pub use application_vault::{ApplicationCredentialVault, ApplicationVaultError};
pub use auth::{
    generate_pkce_pair, mint_api_key, sign_session_token, verify_api_key_hash, verify_pkce_s256,
    verify_session_token, AuthClaims, AuthError, MintedApiKey, Permission, TenantRole,
};
pub use secrets::{
    decrypt_secret, encrypt_secret, generate_api_key, generate_device_user_code,
    generate_urlsafe_token, hash_password, sha256_hex, verify_password, SecretError,
};
pub use tenant_store::{
    ApiKeySummary, TenantMembershipRecord, TenantRecord, TenantUserStore, UserRecord,
    VerifiedApiKey,
};
