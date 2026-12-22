//! Backup manifest schema, SHA-256 integrity helpers, vault fingerprint checks,
//! and bounded redacted `TerminationSummary` serialization.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use agistack_vault_auth::SecretCipher;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Hard cap for serialized `TerminationSummary` JSON (well below Kubernetes's 4 KiB limit).
pub const MAX_TERMINATION_SUMMARY_BYTES: usize = 2048;

const STREAM_HASH_BUFFER_BYTES: usize = 64 * 1024;

/// Single S3 artifact object recorded in [`BackupManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupS3Object {
    /// Object key relative to `s3_source_prefix` (or bucket root when no source prefix was set).
    pub relative_key: String,
    /// Full object key stored inside the backup S3 bucket.
    pub backup_key: String,
    /// Lowercase 64-character hex SHA-256 digest of the object payload.
    pub sha256: String,
    /// Exact payload length in bytes.
    pub bytes: u64,
}

/// Canonical manifest uploaded to `<backup-root>/manifest.json` after PG + S3 backup completes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupManifest {
    pub backup_id: String,
    pub cluster_name: String,
    pub cluster_namespace: String,
    pub agistack_image: String,
    pub created_at: String,
    pub postgres_dump_key: String,
    pub postgres_dump_sha256: String,
    pub postgres_dump_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_source_prefix: Option<String>,
    #[serde(default)]
    pub s3_objects: Vec<BackupS3Object>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_fingerprint: Option<String>,
}

impl BackupManifest {
    /// Validate manifest fields, normalized relative object keys, and SHA-256 hex formatting.
    pub fn validate_structure(&self) -> Result<(), String> {
        validate_single_segment(&self.backup_id, "manifest.backupId")?;
        if self.cluster_name.trim().is_empty() {
            return Err("manifest.clusterName must be non-empty".into());
        }
        if self.cluster_namespace.trim().is_empty() {
            return Err("manifest.clusterNamespace must be non-empty".into());
        }
        if self.agistack_image.trim().is_empty() {
            return Err("manifest.agistackImage must be non-empty".into());
        }
        if self.created_at.trim().is_empty() {
            return Err("manifest.createdAt must be non-empty".into());
        }
        validate_relative_object_key(&self.postgres_dump_key, "manifest.postgresDumpKey")?;
        if !is_valid_sha256_hex(&self.postgres_dump_sha256) {
            return Err(
                "manifest.postgresDumpSha256 must be a valid 64-character hex SHA-256 digest"
                    .into(),
            );
        }
        if let Some(ref fp) = self.vault_key_fingerprint {
            if !is_valid_sha256_hex(fp) {
                return Err(
                    "manifest.vaultKeyFingerprint must be a valid 64-character hex SHA-256 digest"
                        .into(),
                );
            }
        }
        let mut seen_rel = HashSet::with_capacity(self.s3_objects.len());
        for (idx, obj) in self.s3_objects.iter().enumerate() {
            validate_relative_object_key(
                &obj.relative_key,
                &format!("manifest.s3Objects[{idx}].relativeKey"),
            )?;
            validate_relative_object_key(
                &obj.backup_key,
                &format!("manifest.s3Objects[{idx}].backupKey"),
            )?;
            if !is_valid_sha256_hex(&obj.sha256) {
                return Err(format!(
                    "manifest.s3Objects[{idx}].sha256 must be a valid 64-character hex SHA-256 digest"
                ));
            }
            if !seen_rel.insert(obj.relative_key.as_str()) {
                return Err(format!(
                    "manifest.s3Objects contains duplicate relativeKey '{}'",
                    obj.relative_key
                ));
            }
        }
        Ok(())
    }
}

/// Compact, redacted JSON summary written to `/dev/termination-log` (or `AGISTACK_TERMINATION_LOG_PATH`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminationSummary {
    pub operation: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_dump_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgres_dump_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_object_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3_purged_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_key_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cluster_image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validate_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl TerminationSummary {
    /// Serialize to compact JSON strictly bounded to [`MAX_TERMINATION_SUMMARY_BYTES`].
    pub fn to_compact_json(&self) -> Result<String, String> {
        let initial = serde_json::to_string(self)
            .map_err(|err| format!("failed to serialize termination summary: {err}"))?;
        if initial.len() <= MAX_TERMINATION_SUMMARY_BYTES {
            return Ok(initial);
        }

        let mut bounded = self.clone();
        if let Some(ref orig_msg) = self.message {
            let mut limit = orig_msg.len().min(MAX_TERMINATION_SUMMARY_BYTES);
            loop {
                bounded.message = Some(truncate_with_ellipsis(orig_msg, limit));
                let encoded = serde_json::to_string(&bounded)
                    .map_err(|err| format!("failed to serialize termination summary: {err}"))?;
                if encoded.len() <= MAX_TERMINATION_SUMMARY_BYTES {
                    return Ok(encoded);
                }
                if limit == 0 {
                    break;
                }
                let overshoot = encoded.len() - MAX_TERMINATION_SUMMARY_BYTES;
                limit = limit.saturating_sub(overshoot.max(16));
            }
            bounded.message = None;
        }

        // Fallback if optional metadata fields alone still exceed the 2 KiB cap.
        for step in 0..3 {
            let encoded = serde_json::to_string(&bounded)
                .map_err(|err| format!("failed to serialize termination summary: {err}"))?;
            if encoded.len() <= MAX_TERMINATION_SUMMARY_BYTES {
                return Ok(encoded);
            }
            let target = match step {
                0 => &mut bounded.cluster_image,
                1 => &mut bounded.manifest_key,
                _ => &mut bounded.backup_id,
            };
            if let Some(val) = target.take() {
                *target = Some(truncate_with_ellipsis(&val, 128));
            }
        }

        let final_json = serde_json::to_string(&bounded)
            .map_err(|err| format!("failed to serialize termination summary: {err}"))?;
        if final_json.len() <= MAX_TERMINATION_SUMMARY_BYTES {
            Ok(final_json)
        } else {
            Err(format!(
                "termination summary exceeds {MAX_TERMINATION_SUMMARY_BYTES} byte budget"
            ))
        }
    }
}

fn truncate_with_ellipsis(input: &str, max_bytes: usize) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes <= 3 {
        return ".".repeat(max_bytes);
    }
    let target = max_bytes - 3;
    let mut end = target.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &input[..end])
}

fn encode_lower_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Return `true` when `digest` is a 64-character ASCII hex SHA-256 string.
pub fn is_valid_sha256_hex(digest: &str) -> bool {
    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Compute lowercase 64-character hex SHA-256 digest of an in-memory byte slice.
pub fn sha256_bytes_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    encode_lower_hex(&digest)
}

/// Stream a file from disk and return `(lowercase_sha256_hex, byte_length)`.
pub fn sha256_file_hex(path: &Path) -> Result<(String, u64), String> {
    let mut file = File::open(path)
        .map_err(|err| format!("failed to open '{}' for hashing: {err}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; STREAM_HASH_BUFFER_BYTES];
    let mut total_bytes: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|err| format!("failed to read '{}' for hashing: {err}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total_bytes = total_bytes
            .checked_add(n as u64)
            .ok_or_else(|| "file size overflow while computing SHA-256".to_string())?;
    }
    Ok((encode_lower_hex(&hasher.finalize()), total_bytes))
}

/// Compute the one-way domain-separated vault master key fingerprint via `SecretCipher`.
pub fn compute_vault_key_fingerprint(raw_master_key: &str) -> Result<String, String> {
    let cipher = SecretCipher::from_master_key_str(raw_master_key).map_err(|_| {
        "invalid AGISTACK_VAULT_MASTER_KEY: expected 64 hex chars or 32-byte non-zero base64"
            .to_string()
    })?;
    Ok(cipher.key_fingerprint())
}

/// Verify that a backup manifest's recorded `vaultKeyFingerprint` matches the target cluster's key.
pub fn verify_vault_key_fingerprint(
    manifest_fingerprint: Option<&str>,
    target_fingerprint: Option<&str>,
    ignore_mismatch: bool,
) -> Result<(), String> {
    let Some(expected_raw) = manifest_fingerprint else {
        return Ok(());
    };
    let expected = expected_raw.trim();
    if !is_valid_sha256_hex(expected) {
        return Err(
            "manifest vaultKeyFingerprint is not a valid 64-character hex SHA-256 digest".into(),
        );
    }
    match target_fingerprint {
        Some(actual) if actual.trim().eq_ignore_ascii_case(expected) => Ok(()),
        Some(actual) => {
            if ignore_mismatch {
                tracing::warn!(
                    manifest_fingerprint = expected,
                    target_fingerprint = actual.trim(),
                    "ignoring vault key fingerprint mismatch because ignoreVaultKeyMismatch=true"
                );
                Ok(())
            } else {
                Err(format!(
                    "vault key fingerprint mismatch: manifest expects '{}', target cluster key has '{}'; set ignoreVaultKeyMismatch=true to override",
                    expected,
                    actual.trim()
                ))
            }
        }
        None => {
            if ignore_mismatch {
                tracing::warn!(
                    manifest_fingerprint = expected,
                    "ignoring missing target vault key because ignoreVaultKeyMismatch=true"
                );
                Ok(())
            } else {
                Err(format!(
                    "vault key fingerprint mismatch: manifest expects '{}', but target cluster has no AGISTACK_VAULT_MASTER_KEY configured",
                    expected
                ))
            }
        }
    }
}

/// Validate a single safe path segment (non-empty, no `/`, no `.` or `..`, no whitespace/control).
pub(crate) fn validate_single_segment(value: &str, field: &str) -> Result<(), String> {
    if value.is_empty()
        || value != value.trim()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err(format!("{field} must be a single normalized path segment"));
    }
    Ok(())
}

/// Validate a normalized relative S3 object key (no leading/trailing `/`, no `.`/`..`/empty segments).
pub fn validate_relative_object_key(key: &str, field: &str) -> Result<(), String> {
    if key.is_empty()
        || key != key.trim()
        || key.starts_with('/')
        || key.ends_with('/')
        || key.chars().any(char::is_control)
        || key
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!(
            "{field} must be a normalized relative S3 object key"
        ));
    }
    Ok(())
}

/// Redact any non-empty sensitive substrings from a diagnostic message.
pub fn redact_secrets(text: &str, secrets: &[&str]) -> String {
    let mut candidates: Vec<&str> = secrets.iter().copied().filter(|s| !s.is_empty()).collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.len()));
    candidates.dedup();
    let mut out = text.to_string();
    for secret in candidates {
        if out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

/// Write a compact, bounded [`TerminationSummary`] JSON document to `path`.
pub fn write_termination_summary(path: &Path, summary: &TerminationSummary) -> Result<(), String> {
    let compact = summary.to_compact_json()?;
    std::fs::write(path, compact.as_bytes()).map_err(|err| {
        format!(
            "failed to write termination summary to '{}': {err}",
            path.display()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_key_hex(byte: u8) -> String {
        format!("{byte:02x}").repeat(32)
    }

    #[test]
    fn manifest_roundtrip_sha256_and_vault_fingerprint_verification() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let dump_file = tmp.path().join("postgres.dump");
        let dump_payload = b"PGDMP-synthetic-custom-archive-payload";
        std::fs::write(&dump_file, dump_payload).expect("write dump");

        let (file_hash, file_len) = sha256_file_hex(&dump_file).expect("file sha256");
        assert_eq!(file_len, dump_payload.len() as u64);
        assert_eq!(file_hash, sha256_bytes_hex(dump_payload));
        assert_eq!(file_hash.len(), 64);

        let key_a = sample_key_hex(0x42);
        let key_b = sample_key_hex(0x99);
        let fp_a = compute_vault_key_fingerprint(&key_a).expect("fingerprint A");
        let fp_b = compute_vault_key_fingerprint(&key_b).expect("fingerprint B");
        assert_eq!(fp_a.len(), 64);
        assert_ne!(fp_a, key_a, "fingerprint must be one-way, never raw key");
        assert_ne!(fp_a, fp_b);
        assert!(compute_vault_key_fingerprint(&"00".repeat(32)).is_err());
        assert!(compute_vault_key_fingerprint("not-a-valid-key").is_err());

        verify_vault_key_fingerprint(Some(&fp_a), Some(&fp_a), false).expect("matching fp");
        assert!(verify_vault_key_fingerprint(Some(&fp_a), Some(&fp_b), false).is_err());
        assert!(verify_vault_key_fingerprint(Some(&fp_a), None, false).is_err());
        verify_vault_key_fingerprint(Some(&fp_a), Some(&fp_b), true)
            .expect("mismatch allowed when ignore_mismatch=true");
        verify_vault_key_fingerprint(None, Some(&fp_a), false)
            .expect("absent manifest fingerprint allowed");

        let manifest = BackupManifest {
            backup_id: "prod-20261222".into(),
            cluster_name: "prod-agi".into(),
            cluster_namespace: "agistack-prod".into(),
            agistack_image: "ghcr.io/s1366560/agistack-host:v0.3.0".into(),
            created_at: "2026-12-22T05:00:00Z".into(),
            postgres_dump_key: "nightly/prod-20261222/postgres.dump".into(),
            postgres_dump_sha256: file_hash.clone(),
            postgres_dump_bytes: file_len,
            s3_source_prefix: Some("prod-data".into()),
            s3_objects: vec![BackupS3Object {
                relative_key: "attachments/doc1.txt".into(),
                backup_key: "nightly/prod-20261222/s3/attachments/doc1.txt".into(),
                sha256: sha256_bytes_hex(b"hello"),
                bytes: 5,
            }],
            vault_key_fingerprint: Some(fp_a),
        };
        manifest.validate_structure().expect("valid manifest");

        let raw = serde_json::to_string(&manifest).expect("serialize manifest");
        assert!(raw.contains("\"vaultKeyFingerprint\""));
        assert!(raw.contains("\"postgresDumpSha256\""));
        let decoded: BackupManifest = serde_json::from_str(&raw).expect("deserialize manifest");
        assert_eq!(decoded, manifest);

        // Path traversal and duplicate relative keys must fail validation.
        let mut traversal = manifest.clone();
        traversal.s3_objects[0].relative_key = "../escape.txt".into();
        assert!(traversal.validate_structure().is_err());

        let mut bad_sha = manifest.clone();
        bad_sha.postgres_dump_sha256 = "not-hex".into();
        assert!(bad_sha.validate_structure().is_err());

        let mut dup = manifest;
        let clone_obj = dup.s3_objects[0].clone();
        dup.s3_objects.push(clone_obj);
        assert!(dup.validate_structure().is_err());
    }

    #[test]
    fn termination_summary_compact_json_stays_within_2kib_budget_and_redacts_secrets() {
        let secret = "super-secret-pg-password-999";
        let redacted = redact_secrets(
            &format!("pg_restore failed using {secret} on db"),
            &[secret],
        );
        assert!(!redacted.contains(secret));
        assert!(redacted.contains("[REDACTED]"));

        let oversized = TerminationSummary {
            operation: "backup".into(),
            ok: false,
            backup_id: Some("prod-20261222".into()),
            manifest_key: Some("nightly/prod-20261222/manifest.json".into()),
            postgres_dump_sha256: Some("a".repeat(64)),
            postgres_dump_bytes: Some(123_456),
            s3_object_count: Some(42),
            s3_purged_count: None,
            vault_key_fingerprint: Some("b".repeat(64)),
            cluster_image: Some("ghcr.io/s1366560/agistack-host:v0.3.0".into()),
            validate_only: None,
            message: Some("x".repeat(4096)),
        };

        let json = oversized
            .to_compact_json()
            .expect("compact json should truncate message cleanly");
        assert!(
            json.len() <= MAX_TERMINATION_SUMMARY_BYTES,
            "summary exceeded 2 KiB: {} bytes",
            json.len()
        );
        let parsed: TerminationSummary = serde_json::from_str(&json).expect("valid compact json");
        assert!(!parsed.ok);
        assert_eq!(parsed.operation, "backup");

        let tmp = tempfile::tempdir().expect("tempdir");
        let term_path = tmp.path().join("termination-log");
        write_termination_summary(&term_path, &oversized).expect("write termination summary");
        let on_disk = std::fs::read_to_string(&term_path).expect("read termination log");
        assert_eq!(on_disk, json);
    }
}
