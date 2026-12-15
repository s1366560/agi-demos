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

fn id(public_key: &[u8]) -> String {
    sha256(public_key)[..32].to_owned()
}

fn signing_bytes(files: &Files) -> Vec<u8> {
    [&files[MANIFEST][..], b"\n", &files[CHECKSUMS][..]].concat()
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
    let pair = Ed25519KeyPair::from_pkcs8(&codec::read_file(key, 4096)?)
        .map_err(|_| "invalid publisher key")?;
    let public = pair.public_key().as_ref();
    let signed = Signature {
        key_id: id(public),
        public_key_ed25519: STANDARD.encode(public),
        created_at_utc: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        signature: STANDARD.encode(pair.sign(&signing_bytes(&files)).as_ref()),
    };
    files.insert(SIGNATURE.into(), canonical(&signed)?);
    codec::write_atomic(pkg, &codec::encode(&files)?)?;
    Ok(signed.key_id)
}

fn public_key(s: &str) -> Result<[u8; 32], String> {
    STANDARD
        .decode(s.trim())
        .map_err(|_| "invalid publisher key encoding")?
        .try_into()
        .map_err(|_| "invalid publisher key length".into())
}

fn trusted(key: &[u8; 32], path: Option<&Path>) -> Result<bool, String> {
    if let Some(official) = option_env!("AGISTACK_OFFICIAL_PUBLISHER_KEY") {
        if &public_key(official)? == key {
            return Ok(true);
        }
    }
    let Some(path) = path else {
        return Ok(false);
    };
    let trusted: Value =
        serde_json::from_slice(&codec::read_file(path, 1024 * 1024)?).map_err(err)?;
    let check = |key_id: Option<&str>, value: &Value| {
        let bytes = public_key(
            value
                .as_str()
                .ok_or("invalid publisher trust configuration")?,
        )?;
        if key_id.is_some_and(|k| k != id(&bytes)) {
            return Err("publisher key ID mismatch".to_owned());
        }
        Ok(&bytes == key)
    };
    let mut found = false;
    match trusted {
        Value::Object(keys) => {
            for (name, value) in keys {
                found |= check(Some(&name), &value)?;
            }
        }
        Value::Array(keys) => {
            for value in keys {
                found |= check(None, &value)?;
            }
        }
        _ => return Err("invalid publisher trust configuration".into()),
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
    let key = public_key(&record.public_key_ed25519)?;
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
