//! `agistack-adapters-secrets`: the server-tier credential primitives for the
//! **P2 identity vertical** (plan.md Section 15.2).
//!
//! The Python login path (`routers/auth.py::login_for_access_token` ->
//! `AuthService`, `src/application/services/auth_service_v2.py`) does two secret
//! operations this crate mirrors byte-for-byte so a request served by Rust is
//! indistinguishable from one served by Python:
//!
//! 1. [`verify_password`] — `bcrypt.checkpw(plain, hashed)`. The Rust `bcrypt`
//!    crate reads the same `$2b$`/`$2a$` modular-crypt hashes `passlib`/`bcrypt`
//!    write, so a password hash produced by Python verifies here unchanged. Like
//!    Python, a malformed stored hash yields `false` (never a panic).
//! 2. [`generate_api_key`] — `as_sk_` + `hex(32 random bytes)` from the OS CSPRNG,
//!    identical in shape to Python's `f"as_sk_{secrets.token_bytes(32).hex()}"`.
//!    The raw key is returned once; the caller stores only its SHA-256 (done in
//!    `adapters-postgres`), exactly as Python does.
//! 3. [`generate_urlsafe_token`] — URL-safe no-padding base64 over CSPRNG bytes,
//!    matching Python's `secrets.token_urlsafe(n)` shape for invitation tokens.
//! 4. [`generate_device_user_code`] — the 8-character RFC-8628-style user code
//!    alphabet Python uses for CLI device login (`ABCDEFGHJKLMNPQRSTUVWXYZ23456789`).
//! 5. [`try_encrypt_python_aes256_gcm`] / [`try_decrypt_python_aes256_gcm`] —
//!    Python `EncryptionService` compatibility for shared DB rows whose payload is
//!    `base64(nonce[12] || ciphertext || gcm_tag)`.
//!
//! ## Agent First
//! Nothing here is a *judgment*: bcrypt verification is a deterministic
//! cryptographic check and key generation is CSPRNG bytes + hex encoding. These
//! are protocol/arithmetic facts, explicitly outside the agent-decision boundary.

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::{engine::general_purpose, Engine as _};

/// Verify a plaintext password against a stored bcrypt hash, byte-compatible with
/// the Python `AuthService.verify_password` (`bcrypt.checkpw`).
///
/// Returns `false` for a non-matching password **and** for a malformed/empty
/// stored hash — mirroring the Python `try/except -> False` behavior so a corrupt
/// row can never 500 the login path.
pub fn verify_password(plain_password: &str, hashed_password: &str) -> bool {
    bcrypt::verify(plain_password, hashed_password).unwrap_or(false)
}

/// Hash a password with bcrypt at the same default cost (12) Python uses
/// (`bcrypt.gensalt()` default). Not needed by the login *verify* path, but used
/// by integration tests to seed a Python-shaped `users` row, and available for a
/// future Rust-owned user-creation endpoint.
pub fn hash_password(plain_password: &str) -> Result<String, SecretError> {
    bcrypt::hash(plain_password, 12).map_err(|e| SecretError(e.to_string()))
}

/// The `as_sk_` prefix every AGI Stack API key carries (Python
/// `AuthService.generate_api_key`).
pub const API_KEY_PREFIX: &str = "as_sk_";
/// The `as_dev_` prefix every revocable AGI Stack Cloud-Edge device token carries.
pub const DEVICE_TOKEN_PREFIX: &str = "as_dev_";
/// Python `_USER_CODE_ALPHABET`: excludes I/O/0/1 to avoid transcription ambiguity.
pub const DEVICE_USER_CODE_ALPHABET: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
/// Python `_USER_CODE_LEN`.
pub const DEVICE_USER_CODE_LEN: usize = 8;

const LOWER_HEX: &[u8; 16] = b"0123456789abcdef";

fn push_lower_hex_byte(out: &mut String, byte: u8) {
    out.push(LOWER_HEX[(byte >> 4) as usize] as char);
    out.push(LOWER_HEX[(byte & 0x0f) as usize] as char);
}

fn fill_random(bytes: &mut [u8], purpose: &str) -> Result<(), SecretError> {
    getrandom::getrandom(bytes)
        .map_err(|err| SecretError(format!("failed to read OS CSPRNG for {purpose}: {err}")))
}

fn generate_prefixed_hex_token(prefix: &str, purpose: &str) -> Result<String, SecretError> {
    let mut bytes = [0u8; 32];
    fill_random(&mut bytes, purpose)?;
    let mut key = String::with_capacity(prefix.len() + 64);
    key.push_str(prefix);
    for byte in bytes {
        push_lower_hex_byte(&mut key, byte);
    }
    Ok(key)
}

/// Mint a fresh API key: `as_sk_` + 64 lowercase hex chars from 32 CSPRNG bytes.
/// Shape-identical to Python `f"as_sk_{secrets.token_bytes(32).hex()}"`. The
/// returned value is the *plaintext* key shown to the caller exactly once.
pub fn try_generate_api_key() -> Result<String, SecretError> {
    generate_prefixed_hex_token(API_KEY_PREFIX, "API key")
}

/// Mint a fresh API key: `as_sk_` + 64 lowercase hex chars from 32 CSPRNG bytes.
/// Shape-identical to Python `f"as_sk_{secrets.token_bytes(32).hex()}"`. The
/// returned value is the *plaintext* key shown to the caller exactly once.
pub fn generate_api_key() -> String {
    try_generate_api_key().expect("OS CSPRNG must be available to mint API keys")
}

/// Mint a fresh revocable device token: `as_dev_` + 64 lowercase hex chars from 32 CSPRNG bytes.
pub fn try_generate_device_token() -> Result<String, SecretError> {
    generate_prefixed_hex_token(DEVICE_TOKEN_PREFIX, "device token")
}

/// Mint a fresh revocable device token: `as_dev_` + 64 lowercase hex chars from 32 CSPRNG bytes.
pub fn generate_device_token() -> String {
    try_generate_device_token().expect("OS CSPRNG must be available to mint device tokens")
}

/// Generate a URL-safe, no-padding token from `num_bytes` random bytes. This is
/// shape-compatible with Python `secrets.token_urlsafe(num_bytes)` and is used
/// by the P2 invitation flow for bearer links that must fit safely in URLs.
pub fn try_generate_urlsafe_token(num_bytes: usize) -> Result<String, SecretError> {
    let mut bytes = vec![0u8; num_bytes];
    fill_random(&mut bytes, "url-safe token")?;
    Ok(base64_urlsafe_no_pad(&bytes))
}

/// Generate a URL-safe, no-padding token from `num_bytes` random bytes. This is
/// shape-compatible with Python `secrets.token_urlsafe(num_bytes)` and is used
/// by the P2 invitation flow for bearer links that must fit safely in URLs.
pub fn generate_urlsafe_token(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG must be available to mint tokens");
    base64_urlsafe_no_pad(&bytes)
}

/// Mint an 8-character device-login user code using Python's ambiguity-free
/// alphabet. The alphabet has exactly 32 symbols, so `byte & 31` maps CSPRNG
/// bytes without modulo bias.
pub fn try_generate_device_user_code() -> Result<String, SecretError> {
    let alphabet = DEVICE_USER_CODE_ALPHABET.as_bytes();
    debug_assert_eq!(alphabet.len(), 32);
    let mut bytes = [0u8; DEVICE_USER_CODE_LEN];
    fill_random(&mut bytes, "device user code")?;
    let mut out = String::with_capacity(DEVICE_USER_CODE_LEN);
    for byte in bytes {
        out.push(alphabet[(byte & 31) as usize] as char);
    }
    Ok(out)
}

/// Mint an 8-character device-login user code using Python's ambiguity-free
/// alphabet. The alphabet has exactly 32 symbols, so `byte & 31` maps CSPRNG
/// bytes without modulo bias.
pub fn generate_device_user_code() -> String {
    let alphabet = DEVICE_USER_CODE_ALPHABET.as_bytes();
    debug_assert_eq!(alphabet.len(), 32);
    let mut bytes = [0u8; DEVICE_USER_CODE_LEN];
    getrandom::getrandom(&mut bytes).expect("OS CSPRNG must be available to mint device codes");
    let mut out = String::with_capacity(DEVICE_USER_CODE_LEN);
    for byte in bytes {
        out.push(alphabet[(byte & 31) as usize] as char);
    }
    out
}

/// Decrypt a Python `EncryptionService` AES-256-GCM payload.
///
/// Python stores `base64(nonce || ciphertext_and_tag)` where `nonce` is the
/// first 12 bytes. The key is a 64-character lowercase/uppercase hex string
/// containing exactly 32 bytes.
pub fn try_decrypt_python_aes256_gcm(
    encrypted_text: &str,
    key_hex: &str,
) -> Result<String, SecretError> {
    if encrypted_text.is_empty() {
        return Err(SecretError("cannot decrypt empty string".to_string()));
    }
    let key = parse_hex_32(key_hex)?;
    let encrypted = general_purpose::STANDARD
        .decode(encrypted_text.as_bytes())
        .map_err(|err| SecretError(format!("invalid encrypted base64: {err}")))?;
    if encrypted.len() <= 12 {
        return Err(SecretError(
            "encrypted payload must include 12-byte nonce and ciphertext".to_string(),
        ));
    }
    let (nonce, ciphertext) = encrypted.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|err| SecretError(format!("invalid aes-gcm key: {err}")))?;
    let plaintext = cipher
        .decrypt(Nonce::from_slice(nonce), ciphertext)
        .map_err(|err| SecretError(format!("aes-gcm decrypt failed: {err}")))?;
    String::from_utf8(plaintext)
        .map_err(|err| SecretError(format!("decrypted plaintext is not utf-8: {err}")))
}

/// Encrypt plaintext into Python `EncryptionService.encrypt` AES-256-GCM shape.
///
/// Python stores `base64(nonce || ciphertext_and_tag)` where `nonce` is a fresh
/// 12-byte random nonce. The key is a 64-character hex string containing exactly
/// 32 bytes.
pub fn try_encrypt_python_aes256_gcm(
    plaintext: &str,
    key_hex: &str,
) -> Result<String, SecretError> {
    if plaintext.is_empty() {
        return Err(SecretError("cannot encrypt empty string".to_string()));
    }
    let key = parse_hex_32(key_hex)?;
    let mut nonce = [0u8; 12];
    fill_random(&mut nonce, "aes-gcm nonce")?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|err| SecretError(format!("invalid aes-gcm key: {err}")))?;
    let ciphertext = cipher
        .encrypt(Nonce::from_slice(&nonce), plaintext.as_bytes())
        .map_err(|err| SecretError(format!("aes-gcm encrypt failed: {err}")))?;
    let mut encrypted = Vec::with_capacity(nonce.len() + ciphertext.len());
    encrypted.extend_from_slice(&nonce);
    encrypted.extend_from_slice(&ciphertext);
    Ok(general_purpose::STANDARD.encode(encrypted))
}

/// Encrypt plaintext using AES-256-GCM with a fresh 12-byte CSPRNG nonce.
pub fn encrypt_secret(plaintext: &str, key_hex: &str) -> Result<String, SecretError> {
    try_encrypt_python_aes256_gcm(plaintext, key_hex)
}

/// Decrypt an AES-256-GCM payload produced by [`encrypt_secret`].
pub fn decrypt_secret(encrypted_text: &str, key_hex: &str) -> Result<String, SecretError> {
    try_decrypt_python_aes256_gcm(encrypted_text, key_hex)
}

/// Compute lowercase hex SHA-256 digest (used for `as_sk_` API key hashes).
pub fn sha256_hex(input: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for byte in digest {
        push_lower_hex_byte(&mut out, byte);
    }
    out
}

fn parse_hex_32(input: &str) -> Result<[u8; 32], SecretError> {
    let trimmed = input.trim();
    if trimmed.len() != 64 {
        return Err(SecretError(format!(
            "encryption key must be 64 hex characters, got {}",
            trimmed.len()
        )));
    }
    let mut out = [0u8; 32];
    for (index, byte) in out.iter_mut().enumerate() {
        let hi = from_hex_nibble(trimmed.as_bytes()[index * 2])?;
        let lo = from_hex_nibble(trimmed.as_bytes()[index * 2 + 1])?;
        *byte = (hi << 4) | lo;
    }
    Ok(out)
}

fn from_hex_nibble(value: u8) -> Result<u8, SecretError> {
    match value {
        b'0'..=b'9' => Ok(value - b'0'),
        b'a'..=b'f' => Ok(value - b'a' + 10),
        b'A'..=b'F' => Ok(value - b'A' + 10),
        _ => Err(SecretError(format!(
            "encryption key contains non-hex byte 0x{value:02x}"
        ))),
    }
}

fn base64_urlsafe_no_pad(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity((bytes.len() * 4).div_ceil(3));
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        let n = ((b0 as u32) << 16) | ((b1 as u32) << 8) | b2 as u32;
        out.push(ALPHABET[((n >> 18) & 0x3f) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 0x3f) as usize] as char);
        }
    }
    out
}

/// Generate a random RFC 4122 **v4** UUID as a lowercase, hyphenated string —
/// mirroring Python's `str(uuid4())` used for ids like `api_keys.id`. Kept
/// dependency-free (16 CSPRNG bytes with the version/variant bits set) so the
/// crate stays a thin credential-primitives layer.
pub fn try_generate_uuid_v4() -> Result<String, SecretError> {
    let mut b = [0u8; 16];
    fill_random(&mut b, "UUID v4")?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let mut s = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        push_lower_hex_byte(&mut s, *byte);
    }
    Ok(s)
}

/// Generate a random RFC 4122 **v4** UUID as a lowercase, hyphenated string —
/// mirroring Python's `str(uuid4())` used for ids like `api_keys.id`. Kept
/// dependency-free (16 CSPRNG bytes with the version/variant bits set) so the
/// crate stays a thin credential-primitives layer.
pub fn generate_uuid_v4() -> String {
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).expect("OS CSPRNG must be available to mint ids");
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant (10xx)
    let mut s = String::with_capacity(36);
    for (i, byte) in b.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        push_lower_hex_byte(&mut s, *byte);
    }
    s
}

/// A minimal opaque error for the rare secret primitive failure paths.
#[derive(Debug)]
pub struct SecretError(pub String);

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "secret error: {}", self.0)
    }
}

impl std::error::Error for SecretError {}

#[cfg(test)]
mod unit {
    use super::*;

    // Real `$2b$12$` hashes produced by Python `bcrypt.hashpw(pw, gensalt())`
    // for the platform's seeded credentials. Because a bcrypt hash embeds its
    // salt, these are permanent vectors: the Rust `bcrypt` crate verifying them
    // proves it reads Python's output byte-for-byte.
    const USERPASSWORD_HASH: &str = "$2b$12$7zqrguT7EVNDjaBFQ03ITe6Q5Y1YiOL6Vu45Q6rjaLF3VfNYU/VD6";
    const ADMINPASSWORD_HASH: &str = "$2b$12$CaGi/tOMpl3fjcABfzRrZuE36GNKdszg.85vTcs7F9SGNgOj8/VwC";

    #[test]
    fn verifies_python_generated_bcrypt_hashes() {
        // Correct passwords verify against Python-produced `$2b$` hashes.
        assert!(verify_password("userpassword", USERPASSWORD_HASH));
        assert!(verify_password("adminpassword", ADMINPASSWORD_HASH));
        // Wrong passwords are rejected.
        assert!(!verify_password("wrong", USERPASSWORD_HASH));
        assert!(!verify_password("adminpassword", USERPASSWORD_HASH));
    }

    #[test]
    fn malformed_hash_is_false_not_panic() {
        // Python's verify_password catches and returns False; so do we.
        assert!(!verify_password("anything", ""));
        assert!(!verify_password("anything", "not-a-bcrypt-hash"));
    }

    #[test]
    fn round_trips_our_own_hash() {
        let h = hash_password("s3cret!").unwrap();
        assert!(h.starts_with("$2b$12$"));
        assert!(verify_password("s3cret!", &h));
        assert!(!verify_password("s3cret", &h));
    }

    #[test]
    fn generated_key_has_as_sk_shape() {
        let k = try_generate_api_key().unwrap();
        assert!(k.starts_with("as_sk_"));
        // as_sk_ (6) + 64 hex chars.
        assert_eq!(k.len(), 6 + 64);
        let hex = &k[6..];
        assert!(hex
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        // Two mints differ (CSPRNG, not constant).
        assert_ne!(
            try_generate_api_key().unwrap(),
            try_generate_api_key().unwrap()
        );
    }

    #[test]
    fn lower_hex_byte_matches_python_hex_shape() {
        let mut out = String::new();
        for byte in [0x00, 0x0f, 0x10, 0xab, 0xff] {
            push_lower_hex_byte(&mut out, byte);
        }
        assert_eq!(out, "000f10abff");
    }

    #[test]
    fn urlsafe_token_matches_python_shape() {
        assert_eq!(base64_urlsafe_no_pad(&[0]), "AA");
        assert_eq!(base64_urlsafe_no_pad(&[0, 0]), "AAA");
        assert_eq!(base64_urlsafe_no_pad(&[0, 0, 0]), "AAAA");
        assert_eq!(base64_urlsafe_no_pad(b"hello"), "aGVsbG8");

        let token = try_generate_urlsafe_token(32).unwrap();
        // Python `secrets.token_urlsafe(32)` produces ceil(32*4/3)=43 chars
        // without `=` padding.
        assert_eq!(token.len(), 43);
        assert!(token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
        assert_ne!(token, try_generate_urlsafe_token(32).unwrap());
    }

    #[test]
    fn device_user_code_matches_python_shape() {
        let code = try_generate_device_user_code().unwrap();
        assert_eq!(code.len(), DEVICE_USER_CODE_LEN);
        assert!(code.chars().all(|c| DEVICE_USER_CODE_ALPHABET.contains(c)));
        assert!(!code.chars().any(|c| matches!(c, 'I' | 'O' | '0' | '1')));
        assert_ne!(code, try_generate_device_user_code().unwrap());
    }

    #[test]
    fn generated_uuid_is_v4_shaped() {
        let id = try_generate_uuid_v4().unwrap();
        // 8-4-4-4-12 hyphenated, 36 chars total.
        assert_eq!(id.len(), 36);
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(
            parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
            vec![8, 4, 4, 4, 12]
        );
        // Version nibble is 4; variant nibble is one of 8/9/a/b.
        assert_eq!(&parts[2][..1], "4");
        assert!(matches!(&parts[3][..1], "8" | "9" | "a" | "b"));
        assert!(id
            .chars()
            .all(|c| c == '-' || (c.is_ascii_hexdigit() && !c.is_ascii_uppercase())));
        assert_ne!(
            try_generate_uuid_v4().unwrap(),
            try_generate_uuid_v4().unwrap()
        );
    }

    #[test]
    fn decrypts_python_aes256_gcm_payload_shape() {
        // Generated with Python-compatible AES-256-GCM:
        // key = bytes(range(32)); nonce = bytes(range(12)); output =
        // base64(nonce + ciphertext + tag).
        let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let encrypted = concat!(
            "AAECAwQFBgcICQoLPCCjaazH+DnvLvv/i8ZXCeH44kyRFi8QXV3SsyVeIp4jYM+P",
            "3LZ96hCGRc/74ktKiy1CoXi4xqlL8k47IpjXj4BVmRG2qARbPj+IE5IaTk/sVMQFT2DgtWaO9PXs"
        );
        let plaintext = try_decrypt_python_aes256_gcm(encrypted, key).unwrap();
        assert_eq!(
            plaintext,
            r#"{"uri":"bolt://db.example:7687","password":"secret","nested":{"api_key":"k"}}"#
        );
    }

    #[test]
    fn encrypts_python_aes256_gcm_payload_shape() {
        let key = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";
        let plaintext = r#"{"uri":"bolt://db.example:7687","password":"secret"}"#;
        let encrypted = try_encrypt_python_aes256_gcm(plaintext, key).unwrap();
        assert_ne!(encrypted, plaintext);
        assert_ne!(
            encrypted,
            try_encrypt_python_aes256_gcm(plaintext, key).unwrap()
        );
        assert_eq!(
            try_decrypt_python_aes256_gcm(&encrypted, key).unwrap(),
            plaintext
        );
    }

    #[test]
    fn rejects_invalid_python_aes_key_or_payload() {
        assert!(try_decrypt_python_aes256_gcm("", "00").is_err());
        assert!(try_decrypt_python_aes256_gcm("not-base64", "00").is_err());
        assert!(try_decrypt_python_aes256_gcm("AAE=", "00").is_err());
        assert!(try_decrypt_python_aes256_gcm(
            "AAECAwQFBgcICQoLPCCjaazH+DnvLvv/i8ZXCeH44kyRFi8QXV3SsyVeIp4jYM+P",
            "zz"
        )
        .is_err());
        assert!(try_encrypt_python_aes256_gcm("", "00").is_err());
        assert!(try_encrypt_python_aes256_gcm("secret", "zz").is_err());
    }
}
