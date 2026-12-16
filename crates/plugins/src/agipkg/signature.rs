//! Trust comes only from the host. The public key embedded by a publisher
//! establishes cryptographic validity, never authorization.
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use base64::{engine::general_purpose::STANDARD, Engine};
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{canonical, codec, err, sha256, verify, Files, CHECKSUMS, MANIFEST, SIGNATURE};
use crate::archive::MAX_ARCHIVE_TOTAL_BYTES;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Signature {
    key_id: String,
    public_key_ed25519: String,
    created_at_utc: String,
    signature: String,
}

pub(crate) fn key_id_from_public(public_key: &[u8]) -> String {
    sha256(public_key)[..32].to_owned()
}

fn id(public_key: &[u8]) -> String {
    key_id_from_public(public_key)
}

fn signing_bytes(files: &Files) -> Vec<u8> {
    [&files[MANIFEST][..], b"\n", &files[CHECKSUMS][..]].concat()
}

/// Extract the descriptive `created_at_utc` timestamp from `SIGNATURE.ed25519` if present.
pub(crate) fn read_signature_timestamp(files: &Files) -> Option<String> {
    let bytes = files.get(SIGNATURE)?;
    let record: Signature = serde_json::from_slice(bytes).ok()?;
    if record.created_at_utc.ends_with('Z')
        && chrono::DateTime::parse_from_rfc3339(&record.created_at_utc).is_ok()
    {
        Some(record.created_at_utc)
    } else {
        None
    }
}

/// Generate a PKCS#8 Ed25519 signing key. Neither an existing private key
/// nor a sibling public key will be overwritten.
pub fn keygen(out: &Path) -> Result<String, String> {
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(err)?;
    }
    let public = out.with_extension("pub");
    if public == out {
        return Err("private key path must not end in .pub".into());
    }
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
        .map_err(|_| "key generation failed")?;
    let pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).map_err(|_| "invalid signing key")?;
    let bytes = pair.public_key().as_ref();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut key = options.open(out).map_err(err)?;
    let result = (|| {
        key.write_all(pkcs8.as_ref())?;
        key.sync_all()?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&public)?;
        file.write_all(STANDARD.encode(bytes).as_bytes())
            .and_then(|_| file.sync_all())
            .inspect_err(|_| {
                let _ = fs::remove_file(&public);
            })
    })();
    if result.is_err() {
        let _ = fs::remove_file(out);
    }
    result.map_err(err)?;
    Ok(id(bytes))
}

/// Refuse to bless an invalid package, even when re-signing it.
pub fn sign(pkg: &Path, key: &Path) -> Result<String, String> {
    let bytes = codec::read_file(pkg, MAX_ARCHIVE_TOTAL_BYTES)?;
    let mut files = verify(&bytes, None)?.files;
    let (key_id, sig_bytes) = sign_detached(&signing_bytes(&files), key)?;
    files.insert(SIGNATURE.into(), sig_bytes);
    codec::write_atomic(pkg, &codec::encode(&files)?)?;
    Ok(key_id)
}

/// Sign an arbitrary payload (such as a static `index.json`) using the same
/// canonical Ed25519 signature envelope as `.agipkg`.
pub(crate) fn sign_detached(payload: &[u8], key: &Path) -> Result<(String, Vec<u8>), String> {
    let pair = Ed25519KeyPair::from_pkcs8(&codec::read_file(key, 4096)?)
        .map_err(|_| "invalid publisher key")?;
    let public = pair.public_key().as_ref();
    let signed = Signature {
        key_id: id(public),
        public_key_ed25519: STANDARD.encode(public),
        created_at_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        signature: STANDARD.encode(pair.sign(payload).as_ref()),
    };
    let encoded = canonical(&signed)?;
    Ok((signed.key_id, encoded))
}

/// Verify a detached canonical Ed25519 signature envelope against `payload`.
/// If `expected_pubkey` is provided, trust requires exact key match against it.
/// Otherwise `trusted_keys` (file path) or `AGISTACK_OFFICIAL_PUBLISHER_KEY` is consulted.
pub(crate) fn verify_detached(
    payload: &[u8],
    sig_bytes: &[u8],
    trusted_keys: Option<&Path>,
    expected_pubkey: Option<&str>,
) -> Result<(String, bool), String> {
    if sig_bytes.len() > 4096 {
        return Err("oversized signature".into());
    }
    let record: Signature =
        serde_json::from_slice(sig_bytes).map_err(|_| "invalid signature record")?;
    let key = parse_public_key(&record.public_key_ed25519)?;
    if record.key_id != id(&key)
        || !record.created_at_utc.ends_with('Z')
        || chrono::DateTime::parse_from_rfc3339(&record.created_at_utc).is_err()
        || canonical(&record)? != *sig_bytes
    {
        return Err("invalid signature metadata".into());
    }
    let signature = STANDARD
        .decode(record.signature)
        .map_err(|_| "invalid signature encoding")?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(payload, &signature)
        .map_err(|_| "invalid signature")?;
    let is_trusted = if let Some(expected) = expected_pubkey {
        parse_public_key(expected)? == key
    } else {
        trusted(&key, trusted_keys)?
    };
    Ok((record.key_id, is_trusted))
}

pub(crate) fn parse_public_key(s: &str) -> Result<[u8; 32], String> {
    STANDARD
        .decode(s.trim())
        .map_err(|_| "invalid publisher key encoding")?
        .try_into()
        .map_err(|_| "invalid publisher key length".into())
}

/// Official AGI Stack GitHub publisher Ed25519 public key (base64).
/// May be overridden at compile time via `AGISTACK_OFFICIAL_PUBLISHER_KEY`.
pub const DEFAULT_OFFICIAL_PUBLISHER_KEY: &str = "7iEaAj88ZEoy18luPOgHtC/h2oEBbJ5/L4xynjxlCvo=";

fn trusted(key: &[u8; 32], path: Option<&Path>) -> Result<bool, String> {
    let official =
        option_env!("AGISTACK_OFFICIAL_PUBLISHER_KEY").unwrap_or(DEFAULT_OFFICIAL_PUBLISHER_KEY);
    if !official.trim().is_empty() && &parse_public_key(official)? == key {
        return Ok(true);
    }
    let Some(path) = path else {
        return Ok(false);
    };
    let doc: Value = serde_json::from_slice(&codec::read_file(path, 1024 * 1024)?).map_err(err)?;
    let entries = super::publishers::parse_trusted_value(&doc)?;
    let mut found = false;
    for entry in entries {
        if &parse_public_key(&entry.public_key_ed25519)? == key {
            found = true;
        }
    }
    Ok(found)
}

pub(super) fn check(files: &Files, path: Option<&Path>) -> Result<(Option<String>, bool), String> {
    let Some(bytes) = files.get(SIGNATURE) else {
        return Ok((None, false));
    };
    if bytes.len() > 4096 {
        return Err("oversized signature".into());
    }
    let record: Signature =
        serde_json::from_slice(bytes).map_err(|_| "invalid package signature record")?;
    let key = parse_public_key(&record.public_key_ed25519)?;
    if record.key_id != id(&key)
        || !record.created_at_utc.ends_with('Z')
        || chrono::DateTime::parse_from_rfc3339(&record.created_at_utc).is_err()
        || canonical(&record)? != *bytes
    {
        return Err("invalid package signature metadata".into());
    }
    // The timestamp is descriptive. Only the signed manifest and checksums
    // and the external key allowlist participate in authorization.
    let signature = STANDARD
        .decode(record.signature)
        .map_err(|_| "invalid signature encoding")?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(&signing_bytes(files), &signature)
        .map_err(|_| "invalid package signature")?;
    Ok((Some(record.key_id), trusted(&key, path)?))
}
