//! Reusable AES-256-GCM secret cipher with record-key AAD binding and key zeroization.

use std::fmt;

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
    Engine as _,
};
use zeroize::Zeroize;

use crate::application_vault::ApplicationVaultError;
use crate::secrets::sha256_hex;

pub(crate) const MASTER_KEY_LENGTH: usize = 32;
const NONCE_LENGTH: usize = 12;
const FINGERPRINT_DOMAIN_PREFIX: &[u8] = b"agistack-vault-fingerprint-v1:";

/// Reusable AES-256-GCM AEAD cipher binding each ciphertext to its `record_key` AAD.
///
/// Ciphertext envelope format: `base64_standard_no_pad(nonce[12] || ciphertext || gcm_tag[16])`.
/// Master key bytes are zeroized on drop and never exposed in [`fmt::Debug`].
#[derive(Clone)]
pub struct SecretCipher {
    master_key: [u8; MASTER_KEY_LENGTH],
}

impl Drop for SecretCipher {
    fn drop(&mut self) {
        self.master_key.zeroize();
    }
}

impl fmt::Debug for SecretCipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretCipher")
            .field("key_fingerprint", &self.key_fingerprint())
            .finish()
    }
}

impl SecretCipher {
    /// Construct a cipher from a 32-byte master key. Rejects an all-zero key.
    pub fn from_master_key_bytes(key: [u8; 32]) -> Result<Self, ApplicationVaultError> {
        if key.iter().fold(0_u8, |acc, &b| acc | b) == 0 {
            return Err(ApplicationVaultError::Unavailable);
        }
        let _ = Aes256Gcm::new_from_slice(&key).map_err(|_| ApplicationVaultError::Unavailable)?;
        Ok(Self { master_key: key })
    }

    /// Parse a 32-byte master key encoded as 64 hex chars or base64 / base64url (padded or unpadded).
    pub fn from_master_key_str(raw: &str) -> Result<Self, ApplicationVaultError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ApplicationVaultError::Unavailable);
        }
        let mut key = if trimmed.len() == MASTER_KEY_LENGTH * 2 {
            parse_hex_key(trimmed)?
        } else {
            decode_base64_key(trimmed)?
        };
        let cipher = Self::from_master_key_bytes(key);
        key.zeroize();
        cipher
    }

    /// Encrypt `plaintext` with a fresh 12-byte OS CSPRNG nonce and `record_key` as AEAD AAD.
    pub fn encrypt(
        &self,
        record_key: &str,
        plaintext: &str,
    ) -> Result<String, ApplicationVaultError> {
        let cipher = Aes256Gcm::new_from_slice(&self.master_key)
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let mut nonce_bytes = [0_u8; NONCE_LENGTH];
        getrandom::getrandom(&mut nonce_bytes).map_err(|_| ApplicationVaultError::Unavailable)?;
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext.as_bytes(),
                    aad: record_key.as_bytes(),
                },
            )
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let mut encoded_record = Vec::with_capacity(NONCE_LENGTH + ciphertext.len());
        encoded_record.extend_from_slice(&nonce_bytes);
        encoded_record.extend_from_slice(&ciphertext);
        Ok(STANDARD_NO_PAD.encode(encoded_record))
    }

    /// Decrypt `ciphertext` verifying authenticity against `record_key` AAD.
    pub fn decrypt(
        &self,
        record_key: &str,
        ciphertext: &str,
    ) -> Result<String, ApplicationVaultError> {
        let encoded_record = STANDARD_NO_PAD
            .decode(ciphertext)
            .map_err(|_| ApplicationVaultError::CorruptRecord)?;
        if encoded_record.len() <= NONCE_LENGTH {
            return Err(ApplicationVaultError::CorruptRecord);
        }
        let (nonce_bytes, payload) = encoded_record.split_at(NONCE_LENGTH);
        let cipher = Aes256Gcm::new_from_slice(&self.master_key)
            .map_err(|_| ApplicationVaultError::Unavailable)?;
        let plaintext = cipher
            .decrypt(
                Nonce::from_slice(nonce_bytes),
                Payload {
                    msg: payload,
                    aad: record_key.as_bytes(),
                },
            )
            .map_err(|_| ApplicationVaultError::CorruptRecord)?;
        String::from_utf8(plaintext).map_err(|err| {
            let mut invalid = err.into_bytes();
            invalid.zeroize();
            ApplicationVaultError::CorruptRecord
        })
    }

    /// Deterministic domain-separated SHA-256 fingerprint (`sha256_hex("agistack-vault-fingerprint-v1:" || key)`).
    pub fn key_fingerprint(&self) -> String {
        let mut input = [0_u8; FINGERPRINT_DOMAIN_PREFIX.len() + MASTER_KEY_LENGTH];
        input[..FINGERPRINT_DOMAIN_PREFIX.len()].copy_from_slice(FINGERPRINT_DOMAIN_PREFIX);
        input[FINGERPRINT_DOMAIN_PREFIX.len()..].copy_from_slice(&self.master_key);
        let fingerprint = sha256_hex(&input);
        input.zeroize();
        fingerprint
    }
}

fn parse_hex_key(input: &str) -> Result<[u8; MASTER_KEY_LENGTH], ApplicationVaultError> {
    let bytes = input.as_bytes();
    if bytes.len() != MASTER_KEY_LENGTH * 2 {
        return Err(ApplicationVaultError::Unavailable);
    }
    let mut key = [0_u8; MASTER_KEY_LENGTH];
    for (idx, slot) in key.iter_mut().enumerate() {
        let Some(hi) = hex_nibble(bytes[idx * 2]) else {
            key.zeroize();
            return Err(ApplicationVaultError::Unavailable);
        };
        let Some(lo) = hex_nibble(bytes[idx * 2 + 1]) else {
            key.zeroize();
            return Err(ApplicationVaultError::Unavailable);
        };
        *slot = (hi << 4) | lo;
    }
    Ok(key)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_base64_key(input: &str) -> Result<[u8; MASTER_KEY_LENGTH], ApplicationVaultError> {
    let engines = [&STANDARD, &STANDARD_NO_PAD, &URL_SAFE, &URL_SAFE_NO_PAD];
    for engine in engines {
        if let Ok(mut decoded) = engine.decode(input.as_bytes()) {
            let matched = decoded.len() == MASTER_KEY_LENGTH;
            let mut key = [0_u8; MASTER_KEY_LENGTH];
            if matched {
                key.copy_from_slice(&decoded);
            }
            decoded.zeroize();
            if matched {
                return Ok(key);
            }
        }
    }
    Err(ApplicationVaultError::Unavailable)
}

#[cfg(test)]
mod tests {
    use base64::{
        engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
        Engine as _,
    };

    use super::SecretCipher;
    use crate::application_vault::ApplicationVaultError;
    use crate::secrets::sha256_hex;

    fn sample_key_bytes() -> [u8; 32] {
        // Starts with 0xfb, 0xff, 0xfe so standard base64 contains '+' and '/' while
        // base64url contains '-' and '_'.
        let mut bytes = [0_u8; 32];
        bytes[0] = 0xfb;
        bytes[1] = 0xff;
        bytes[2] = 0xfe;
        for (idx, slot) in bytes.iter_mut().enumerate().skip(3) {
            *slot = ((idx as u8).wrapping_mul(13)).wrapping_add(7);
        }
        bytes
    }

    fn to_lower_hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn cipher_roundtrips_hex_and_base64_master_keys_with_aad_binding() {
        let key_bytes = sample_key_bytes();
        let hex_lower = to_lower_hex(&key_bytes);
        let hex_upper = hex_lower.to_ascii_uppercase();
        let b64_std = STANDARD.encode(key_bytes);
        let b64_std_no_pad = STANDARD_NO_PAD.encode(key_bytes);
        let b64_url = URL_SAFE.encode(key_bytes);
        let b64_url_no_pad = URL_SAFE_NO_PAD.encode(key_bytes);

        assert!(b64_std.contains('+') && b64_std.contains('/'));
        assert!(b64_url.contains('-') && b64_url.contains('_'));

        let from_bytes = SecretCipher::from_master_key_bytes(key_bytes).expect("raw bytes key");
        let from_hex_lower = SecretCipher::from_master_key_str(&hex_lower).expect("lower hex key");
        let from_hex_upper =
            SecretCipher::from_master_key_str(&format!("  {hex_upper}\n")).expect("upper hex key");
        let from_b64_std = SecretCipher::from_master_key_str(&b64_std).expect("std b64 key");
        let from_b64_std_no_pad =
            SecretCipher::from_master_key_str(&b64_std_no_pad).expect("std b64 no-pad key");
        let from_b64_url = SecretCipher::from_master_key_str(&b64_url).expect("url b64 key");
        let from_b64_url_no_pad =
            SecretCipher::from_master_key_str(&b64_url_no_pad).expect("url b64 no-pad key");

        let mut fp_input = Vec::from(b"agistack-vault-fingerprint-v1:".as_slice());
        fp_input.extend_from_slice(&key_bytes);
        let expected_fp = sha256_hex(&fp_input);

        let all_ciphers = [
            &from_bytes,
            &from_hex_lower,
            &from_hex_upper,
            &from_b64_std,
            &from_b64_std_no_pad,
            &from_b64_url,
            &from_b64_url_no_pad,
        ];
        for cipher in all_ciphers {
            let fp = cipher.key_fingerprint();
            assert_eq!(fp.len(), 64);
            assert!(fp
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
            assert_ne!(fp, hex_lower);
            assert_eq!(fp, expected_fp);
        }

        let record_key = "tenant:acme:plugin:agistack.llm-router:openai_key";
        let plaintext = "sk-live-secret-value-12345";
        let ct_hex = from_hex_lower
            .encrypt(record_key, plaintext)
            .expect("encrypt with hex key");
        let ct_b64 = from_b64_url_no_pad
            .encrypt(record_key, plaintext)
            .expect("encrypt with b64url key");
        assert_ne!(ct_hex, ct_b64, "fresh CSPRNG nonce must differ");
        assert_ne!(ct_hex, plaintext);

        // Cross-format decryption succeeds when master key material matches.
        assert_eq!(
            from_b64_std
                .decrypt(record_key, &ct_hex)
                .expect("decrypt hex ct with std b64 key"),
            plaintext
        );
        assert_eq!(
            from_bytes
                .decrypt(record_key, &ct_b64)
                .expect("decrypt b64url ct with bytes key"),
            plaintext
        );

        // Cross-record_key AAD mismatch fails with CorruptRecord.
        assert_eq!(
            from_hex_lower.decrypt(
                "tenant:other:plugin:agistack.llm-router:openai_key",
                &ct_hex
            ),
            Err(ApplicationVaultError::CorruptRecord)
        );

        // Wrong master key, invalid base64, and truncated payloads fail with CorruptRecord.
        let mut other_bytes = key_bytes;
        other_bytes[0] ^= 0xff;
        let other_cipher = SecretCipher::from_master_key_bytes(other_bytes).expect("other key");
        assert_eq!(
            other_cipher.decrypt(record_key, &ct_hex),
            Err(ApplicationVaultError::CorruptRecord)
        );
        assert_eq!(
            from_bytes.decrypt(record_key, "not-valid-base64!!!"),
            Err(ApplicationVaultError::CorruptRecord)
        );
        assert_eq!(
            from_bytes.decrypt(record_key, &STANDARD_NO_PAD.encode([1_u8; 12])),
            Err(ApplicationVaultError::CorruptRecord)
        );

        // Debug representation must never leak raw key material.
        let debug_str = format!("{from_bytes:?}");
        assert!(debug_str.contains(&expected_fp));
        assert!(!debug_str.contains(&hex_lower));
    }

    #[test]
    fn cipher_rejects_empty_short_or_all_zero_master_keys() {
        assert_eq!(
            SecretCipher::from_master_key_str("").unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_str("   \n\t ").unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_str("deadbeef").unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_str(&"00".repeat(32)).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_bytes([0_u8; 32]).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        let zero_b64 = STANDARD.encode([0_u8; 32]);
        assert_eq!(
            SecretCipher::from_master_key_str(&zero_b64).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        let zero_b64_url = URL_SAFE_NO_PAD.encode([0_u8; 32]);
        assert_eq!(
            SecretCipher::from_master_key_str(&zero_b64_url).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_str(&"zz".repeat(32)).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_str(&STANDARD.encode([1_u8; 31])).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
        assert_eq!(
            SecretCipher::from_master_key_str(&STANDARD.encode([1_u8; 33])).unwrap_err(),
            ApplicationVaultError::Unavailable
        );
    }
}
