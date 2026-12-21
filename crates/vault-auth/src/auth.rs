//! Clean multi-tenant authentication, HMAC-SHA256 session tokens, RBAC,
//! `as_sk_` API key hashing/verification, and OAuth 2.0 PKCE S256 helpers.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::secrets::{
    generate_api_key, generate_device_token, generate_urlsafe_token, sha256_hex, API_KEY_PREFIX,
    DEVICE_TOKEN_PREFIX,
};

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum AuthError {
    #[error("invalid or malformed token")]
    InvalidToken,
    #[error("token signature verification failed")]
    InvalidSignature,
    #[error("token has expired")]
    Expired,
    #[error("permission denied: {0}")]
    Forbidden(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TenantRole {
    Viewer,
    Member,
    Admin,
    Owner,
    Superadmin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    SessionRead,
    SessionWrite,
    MemoryRead,
    MemoryWrite,
    SettingsManage,
    TenantAdmin,
}

impl TenantRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Superadmin => "superadmin",
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "superadmin" => Some(Self::Superadmin),
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "member" => Some(Self::Member),
            "viewer" => Some(Self::Viewer),
            _ => None,
        }
    }

    /// Deterministic structural RBAC allowlist check (not a subjective judgment).
    pub fn permits(self, perm: Permission) -> bool {
        match self {
            Self::Superadmin | Self::Owner | Self::Admin => true,
            Self::Member => matches!(
                perm,
                Permission::SessionRead
                    | Permission::SessionWrite
                    | Permission::MemoryRead
                    | Permission::MemoryWrite
            ),
            Self::Viewer => matches!(perm, Permission::SessionRead | Permission::MemoryRead),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthClaims {
    pub user_id: String,
    pub tenant_id: String,
    pub email: String,
    pub role: TenantRole,
    pub session_id: String,
    pub issued_at_secs: u64,
    pub expires_at_secs: u64,
}

impl AuthClaims {
    pub fn require_permission(&self, perm: Permission) -> Result<(), AuthError> {
        if self.role.permits(perm) {
            Ok(())
        } else {
            Err(AuthError::Forbidden(format!(
                "role {:?} lacks {:?}",
                self.role, perm
            )))
        }
    }
}

/// Sign `AuthClaims` into a compact `base64url(payload).base64url(hmac_sha256)` token.
pub fn sign_session_token(claims: &AuthClaims, secret: &[u8]) -> Result<String, AuthError> {
    let payload_bytes = serde_json::to_vec(claims).map_err(|_| AuthError::InvalidToken)?;
    let encoded_payload = URL_SAFE_NO_PAD.encode(&payload_bytes);
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| AuthError::InvalidSignature)?;
    mac.update(encoded_payload.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    Ok(format!("{encoded_payload}.{sig}"))
}

/// Verify token signature and expiration against `now_secs`.
pub fn verify_session_token(
    token: &str,
    secret: &[u8],
    now_secs: u64,
) -> Result<AuthClaims, AuthError> {
    let (encoded_payload, encoded_sig) = token.split_once('.').ok_or(AuthError::InvalidToken)?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(encoded_sig)
        .map_err(|_| AuthError::InvalidToken)?;
    let mut mac = HmacSha256::new_from_slice(secret).map_err(|_| AuthError::InvalidSignature)?;
    mac.update(encoded_payload.as_bytes());
    mac.verify_slice(&sig_bytes)
        .map_err(|_| AuthError::InvalidSignature)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(encoded_payload)
        .map_err(|_| AuthError::InvalidToken)?;
    let claims: AuthClaims =
        serde_json::from_slice(&payload_bytes).map_err(|_| AuthError::InvalidToken)?;
    if now_secs >= claims.expires_at_secs {
        return Err(AuthError::Expired);
    }
    Ok(claims)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintedApiKey {
    pub plaintext_once: String,
    pub key_prefix: String,
    pub key_hash: String,
}

/// Mint a new `as_sk_` API key returning its one-time plaintext, prefix, and SHA-256 hash.
pub fn mint_api_key() -> MintedApiKey {
    let plaintext_once = generate_api_key();
    let key_prefix = plaintext_once
        .chars()
        .take(API_KEY_PREFIX.len() + 8)
        .collect();
    let key_hash = sha256_hex(plaintext_once.as_bytes());
    MintedApiKey {
        plaintext_once,
        key_prefix,
        key_hash,
    }
}

pub fn verify_api_key_hash(raw_key: &str, expected_sha256_hex: &str) -> bool {
    if !raw_key.starts_with(API_KEY_PREFIX) {
        return false;
    }
    let actual = sha256_hex(raw_key.as_bytes());
    constant_time_eq(actual.as_bytes(), expected_sha256_hex.as_bytes())
}

/// Mint a new revocable `as_dev_` device token returning its one-time plaintext, prefix, and SHA-256 hash.
pub fn mint_device_token() -> MintedApiKey {
    let plaintext_once = generate_device_token();
    let key_prefix = plaintext_once
        .chars()
        .take(DEVICE_TOKEN_PREFIX.len() + 8)
        .collect();
    let key_hash = sha256_hex(plaintext_once.as_bytes());
    MintedApiKey {
        plaintext_once,
        key_prefix,
        key_hash,
    }
}

pub fn verify_device_token_hash(raw_token: &str, expected_sha256_hex: &str) -> bool {
    if !raw_token.starts_with(DEVICE_TOKEN_PREFIX) {
        return false;
    }
    let actual = sha256_hex(raw_token.as_bytes());
    constant_time_eq(actual.as_bytes(), expected_sha256_hex.as_bytes())
}

/// Generate an OAuth 2.0 PKCE `(verifier, S256 challenge)` pair (RFC 7636).
pub fn generate_pkce_pair() -> (String, String) {
    let verifier = generate_urlsafe_token(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub fn verify_pkce_s256(verifier: &str, expected_challenge: &str) -> bool {
    let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    constant_time_eq(computed.as_bytes(), expected_challenge.as_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs_verifies_expires_tokens_and_checks_rbac_pkce_and_api_keys() {
        let secret = b"test-signing-secret-32-bytes-long";
        let claims = AuthClaims {
            user_id: "u1".into(),
            tenant_id: "t1".into(),
            email: "admin@agistack.ai".into(),
            role: TenantRole::Member,
            session_id: "us-1".into(),
            issued_at_secs: 1000,
            expires_at_secs: 2000,
        };
        let token = sign_session_token(&claims, secret).unwrap();
        let verified = verify_session_token(&token, secret, 1500).unwrap();
        assert_eq!(verified, claims);
        assert_eq!(
            verify_session_token(&token, secret, 2001),
            Err(AuthError::Expired)
        );
        assert_eq!(
            verify_session_token(&token, b"wrong-secret", 1500),
            Err(AuthError::InvalidSignature)
        );
        assert!(verified
            .require_permission(Permission::SessionWrite)
            .is_ok());
        assert!(verified
            .require_permission(Permission::TenantAdmin)
            .is_err());

        let key = mint_api_key();
        assert!(verify_api_key_hash(&key.plaintext_once, &key.key_hash));
        assert!(!verify_api_key_hash("as_sk_wrong", &key.key_hash));

        let (verifier, challenge) = generate_pkce_pair();
        assert!(verify_pkce_s256(&verifier, &challenge));
        assert!(!verify_pkce_s256("wrong", &challenge));
    }

    #[test]
    fn superadmin_role_ordering_parsing_permissions_and_jwt_roundtrip() {
        assert_eq!(
            TenantRole::parse("superadmin"),
            Some(TenantRole::Superadmin)
        );
        assert_eq!(
            TenantRole::parse(" SUPERADMIN "),
            Some(TenantRole::Superadmin)
        );
        assert_eq!(TenantRole::Superadmin.as_str(), "superadmin");
        assert!(TenantRole::Superadmin > TenantRole::Owner);
        assert!(TenantRole::Owner > TenantRole::Admin);
        assert!(TenantRole::Admin > TenantRole::Member);
        assert!(TenantRole::Member > TenantRole::Viewer);
        assert!(TenantRole::Superadmin.permits(Permission::TenantAdmin));
        assert!(TenantRole::Superadmin.permits(Permission::SettingsManage));

        let secret = b"test-signing-secret-32-bytes-long";
        let claims = AuthClaims {
            user_id: "usr-sa".into(),
            tenant_id: "default".into(),
            email: "root@agistack.ai".into(),
            role: TenantRole::Superadmin,
            session_id: "us-sa".into(),
            issued_at_secs: 1000,
            expires_at_secs: 2000,
        };
        let token = sign_session_token(&claims, secret).unwrap();
        let verified = verify_session_token(&token, secret, 1500).unwrap();
        assert_eq!(verified.role, TenantRole::Superadmin);
        assert!(verified.require_permission(Permission::TenantAdmin).is_ok());
    }
}
