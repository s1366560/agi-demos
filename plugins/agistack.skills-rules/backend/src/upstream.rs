//! Pinned upstream skill pack fetcher (HTTPS `.tar.gz` archives).
//!
//! Security & integrity invariants:
//! - Outbound requests pass through `agistack-net-guard` (`ValidatedHttpClient`).
//! - Archive size, extracted byte count, and file count are strictly bounded.
//! - Rejects absolute paths, `..` traversal, symlinks, hardlinks, and device nodes.
//! - Computes deterministic sorted-path SHA-256 tree digest in memory and enforces
//!   fail-closed equality against `expected_tree_sha256` before touching disk.
//! - Optionally verifies presence of a LICENSE file inside the pack.
//! - Commits atomically via sibling temp directory + `rename` and prunes stale unpinned packs.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

use agistack_net_guard::{read_response_bytes_strict, NetGuardPolicy, ValidatedHttpClient};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const DEFAULT_MAX_ARCHIVE_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_MAX_EXTRACTED_BYTES: usize = 8 * 1024 * 1024;
pub const DEFAULT_MAX_FILES: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamSkillPin {
    pub id: String,
    pub archive_url: String,
    pub expected_tree_sha256: String,
    #[serde(default)]
    pub strip_components: usize,
    #[serde(default)]
    pub subdir: Option<String>,
    #[serde(default = "default_true")]
    pub require_license: bool,
    #[serde(default = "default_max_archive_bytes")]
    pub max_archive_bytes: usize,
    #[serde(default = "default_max_extracted_bytes")]
    pub max_extracted_bytes: usize,
    #[serde(default = "default_max_files")]
    pub max_files: usize,
}

fn default_true() -> bool {
    true
}
fn default_max_archive_bytes() -> usize {
    DEFAULT_MAX_ARCHIVE_BYTES
}
fn default_max_extracted_bytes() -> usize {
    DEFAULT_MAX_EXTRACTED_BYTES
}
fn default_max_files() -> usize {
    DEFAULT_MAX_FILES
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedArchiveTree {
    pub files: BTreeMap<String, Vec<u8>>,
    pub tree_sha256: String,
    pub has_license: bool,
}

/// Decode, sanitize, budget-check, and SHA-256-verify a `.tar.gz` byte slice entirely in memory.
pub fn verify_tar_gz_bytes(
    gz_bytes: &[u8],
    pin: &UpstreamSkillPin,
) -> Result<VerifiedArchiveTree, String> {
    if gz_bytes.len() > pin.max_archive_bytes {
        return Err(format!(
            "UPSTREAM_ARCHIVE_TOO_LARGE: archive {} B exceeds budget {} B",
            gz_bytes.len(),
            pin.max_archive_bytes
        ));
    }
    let decoder = GzDecoder::new(gz_bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|e| format!("UPSTREAM_ARCHIVE_CORRUPT: {e}"))?;

    let subdir_prefix = pin
        .subdir
        .as_deref()
        .map(|s| s.trim().trim_matches('/').to_string())
        .filter(|s| !s.is_empty());

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_bytes = 0usize;
    let mut has_license = false;

    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("UPSTREAM_ARCHIVE_ENTRY_ERROR: {e}"))?;
        let entry_type = entry.header().entry_type();
        if entry_type.is_symlink() || entry_type.is_hard_link() {
            return Err("UPSTREAM_SYMLINK_REJECTED: archive contains symlink or hardlink".into());
        }
        if entry_type.is_dir() {
            continue;
        }
        if !entry_type.is_file() {
            return Err(format!(
                "UPSTREAM_UNSUPPORTED_ENTRY: archive contains non-regular entry ({entry_type:?})"
            ));
        }

        let raw_path = entry
            .path()
            .map_err(|e| format!("UPSTREAM_BAD_PATH: {e}"))?
            .into_owned();
        let rel_segments = sanitize_tar_path(&raw_path)?;
        if rel_segments.len() <= pin.strip_components {
            continue;
        }
        let stripped = &rel_segments[pin.strip_components..];
        if stripped.is_empty() {
            continue;
        }
        let joined_full = stripped.join("/");
        if is_license_filename(stripped.last().map(String::as_str).unwrap_or("")) {
            has_license = true;
        }

        let target_rel = if let Some(prefix) = &subdir_prefix {
            let prefix_with_slash = format!("{prefix}/");
            let Some(rest) = joined_full.strip_prefix(&prefix_with_slash) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            rest.to_string()
        } else {
            joined_full
        };

        if files.len() >= pin.max_files {
            return Err(format!(
                "UPSTREAM_FILE_LIMIT_EXCEEDED: archive exceeds {} files",
                pin.max_files
            ));
        }

        let remaining = pin.max_extracted_bytes.saturating_sub(total_bytes);
        let mut buf = Vec::new();
        entry
            .by_ref()
            .take((remaining + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("UPSTREAM_READ_ERROR: {e}"))?;
        if buf.len() > remaining {
            return Err(format!(
                "UPSTREAM_EXTRACTED_BUDGET_EXCEEDED: extracted bytes exceed {} B",
                pin.max_extracted_bytes
            ));
        }
        total_bytes += buf.len();
        if files.insert(target_rel.clone(), buf).is_some() {
            return Err(format!(
                "UPSTREAM_DUPLICATE_ENTRY: duplicate archive path '{target_rel}'"
            ));
        }
    }

    if files.is_empty() {
        return Err("UPSTREAM_EMPTY_PACK: archive produced no files".into());
    }
    if pin.require_license && !has_license {
        return Err("UPSTREAM_MISSING_LICENSE: required LICENSE file not found in archive".into());
    }

    let tree_sha256 = compute_tree_sha256(&files);
    if !pin.expected_tree_sha256.is_empty()
        && !tree_sha256.eq_ignore_ascii_case(pin.expected_tree_sha256.trim())
    {
        return Err(format!(
            "UPSTREAM_SHA256_MISMATCH: expected {}, computed {tree_sha256}",
            pin.expected_tree_sha256
        ));
    }

    Ok(VerifiedArchiveTree {
        files,
        tree_sha256,
        has_license,
    })
}

/// Deterministic sorted-path SHA-256 tree hash across all extracted regular files.
pub fn compute_tree_sha256(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut hasher = Sha256::new();
    for (path, bytes) in files {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(b"\0");
        hasher.update(bytes);
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

/// Atomically materialize a verified tree under `<cache_root>/<pin_id>` using a sibling
/// staging directory and `rename` (replacing any prior incomplete staging dir).
pub fn publish_verified_tree(
    cache_root: &Path,
    pin_id: &str,
    tree: &VerifiedArchiveTree,
) -> Result<PathBuf, String> {
    validate_pin_id(pin_id)?;
    std::fs::create_dir_all(cache_root).map_err(|e| format!("create cache root: {e}"))?;
    let canon_cache = cache_root
        .canonicalize()
        .map_err(|e| format!("canonicalize cache root: {e}"))?;
    let final_dir = canon_cache.join(pin_id);
    if final_dir.exists() {
        return Ok(final_dir);
    }

    let stage_dir = canon_cache.join(format!(".stage-{pin_id}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&stage_dir).map_err(|e| format!("create staging dir: {e}"))?;
    let write_res = (|| -> Result<(), String> {
        for (rel, data) in &tree.files {
            let dest = stage_dir.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", rel))?;
            }
            std::fs::write(&dest, data).map_err(|e| format!("write {}: {e}", rel))?;
        }
        std::fs::write(stage_dir.join(".agistack-tree-sha256"), &tree.tree_sha256)
            .map_err(|e| format!("write digest marker: {e}"))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_dir_all(&stage_dir);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&stage_dir, &final_dir) {
        let _ = std::fs::remove_dir_all(&stage_dir);
        if final_dir.exists() {
            return Ok(final_dir);
        }
        return Err(format!("atomic commit failed: {err}"));
    }
    Ok(final_dir)
}

/// Fetch, verify, and atomically publish a pinned upstream `.tar.gz` skill pack.
pub async fn fetch_and_install_pin(
    cache_root: &Path,
    pin: &UpstreamSkillPin,
    policy: NetGuardPolicy,
) -> Result<PathBuf, String> {
    validate_pin_id(&pin.id)?;
    let existing = cache_root.join(&pin.id);
    if existing.is_dir() {
        if let Ok(saved) = std::fs::read_to_string(existing.join(".agistack-tree-sha256")) {
            if saved
                .trim()
                .eq_ignore_ascii_case(pin.expected_tree_sha256.trim())
            {
                return Ok(existing);
            }
        }
    }

    let client = ValidatedHttpClient::new(policy.with_max_response_bytes(pin.max_archive_bytes));
    let (http, url) = client
        .prepare_url(&pin.archive_url)
        .await
        .map_err(|e| format!("UPSTREAM_NET_DENIED: {e}"))?;
    let resp = http
        .get(url)
        .send()
        .await
        .map_err(|e| format!("UPSTREAM_FETCH_ERROR: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("UPSTREAM_HTTP_STATUS: {}", resp.status()));
    }
    let bytes = read_response_bytes_strict(resp, pin.max_archive_bytes)
        .await
        .map_err(|e| format!("UPSTREAM_BODY_ERROR: {e}"))?;
    let tree = verify_tar_gz_bytes(&bytes, pin)?;
    publish_verified_tree(cache_root, &pin.id, &tree)
}

/// Remove cached pin directories that are no longer in `active_pin_ids`.
pub fn prune_unpinned(cache_root: &Path, active_pin_ids: &BTreeSet<String>) -> usize {
    let Ok(rd) = std::fs::read_dir(cache_root) else {
        return 0;
    };
    let mut removed = 0usize;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_symlink() || !path.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if !active_pin_ids.contains(name) && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn validate_pin_id(pin_id: &str) -> Result<(), String> {
    if pin_id.is_empty()
        || pin_id.starts_with('.')
        || !pin_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(format!("invalid upstream pin id '{pin_id}'"));
    }
    Ok(())
}

fn sanitize_tar_path(path: &Path) -> Result<Vec<String>, String> {
    let mut segments = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(s) => {
                let text = s.to_str().ok_or_else(|| {
                    "UPSTREAM_NON_UTF8_PATH: archive path is not UTF-8".to_string()
                })?;
                if text.contains('\0') {
                    return Err("UPSTREAM_BAD_PATH: null byte in archive path".into());
                }
                segments.push(text.to_string());
            }
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                return Err(format!(
                    "UPSTREAM_PATH_TRAVERSAL: illegal archive path '{}'",
                    path.display()
                ));
            }
        }
    }
    Ok(segments)
}

fn is_license_filename(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper == "LICENSE"
        || upper == "LICENSE.MD"
        || upper == "LICENSE.TXT"
        || upper == "COPYING"
        || upper.starts_with("LICENSE-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use tar::{Builder, Header};

    fn make_tar_gz(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = Builder::new(&mut gz);
            for (path, data) in entries {
                let mut hdr = Header::new_gnu();
                hdr.set_size(data.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_cksum();
                builder.append_data(&mut hdr, *path, *data).unwrap();
            }
            builder.finish().unwrap();
        }
        gz.finish().unwrap()
    }

    #[test]
    fn verifies_tree_sha256_publishes_atomically_and_prunes_stale_pins() {
        let raw = make_tar_gz(&[
            ("repo-abc/LICENSE", b"MIT License\n"),
            (
                "repo-abc/skills/rust-perf/SKILL.md",
                b"---\nname: rust-perf\ndescription: Profile Rust\n---\nMeasure first.\n",
            ),
        ]);
        let mut expected_files = BTreeMap::new();
        expected_files.insert(
            "rust-perf/SKILL.md".to_string(),
            b"---\nname: rust-perf\ndescription: Profile Rust\n---\nMeasure first.\n".to_vec(),
        );
        let expected_sha = compute_tree_sha256(&expected_files);

        let pin = UpstreamSkillPin {
            id: "pack-v1".into(),
            archive_url: "https://example.com/repo.tar.gz".into(),
            expected_tree_sha256: expected_sha.clone(),
            strip_components: 1,
            subdir: Some("skills".into()),
            require_license: true,
            max_archive_bytes: DEFAULT_MAX_ARCHIVE_BYTES,
            max_extracted_bytes: DEFAULT_MAX_EXTRACTED_BYTES,
            max_files: DEFAULT_MAX_FILES,
        };
        let verified = verify_tar_gz_bytes(&raw, &pin).unwrap();
        assert_eq!(verified.tree_sha256, expected_sha);
        assert!(verified.has_license);

        // Tampered digest fails closed.
        let mut bad_pin = pin.clone();
        bad_pin.expected_tree_sha256 = "0".repeat(64);
        assert!(verify_tar_gz_bytes(&raw, &bad_pin)
            .unwrap_err()
            .contains("UPSTREAM_SHA256_MISMATCH"));

        // Publish + prune.
        let cache = std::env::temp_dir().join(format!("agistack-up-{}", uuid::Uuid::new_v4()));
        let installed = publish_verified_tree(&cache, "pack-v1", &verified).unwrap();
        assert!(installed.join("rust-perf/SKILL.md").is_file());
        std::fs::create_dir_all(cache.join("pack-old")).unwrap();
        let active: BTreeSet<String> = ["pack-v1".to_string()].into_iter().collect();
        assert_eq!(prune_unpinned(&cache, &active), 1);
        assert!(installed.is_dir());
        assert!(!cache.join("pack-old").exists());
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn rejects_symlink_missing_license_and_byte_budget_overflow() {
        // Missing license rejected.
        let no_lic = make_tar_gz(&[("repo/rust-perf/SKILL.md", b"body")]);
        let pin = UpstreamSkillPin {
            id: "pack-nolic".into(),
            archive_url: "https://example.com/a.tar.gz".into(),
            expected_tree_sha256: String::new(),
            strip_components: 1,
            subdir: None,
            require_license: true,
            max_archive_bytes: DEFAULT_MAX_ARCHIVE_BYTES,
            max_extracted_bytes: 16,
            max_files: DEFAULT_MAX_FILES,
        };
        assert!(verify_tar_gz_bytes(&no_lic, &pin)
            .unwrap_err()
            .contains("UPSTREAM_MISSING_LICENSE"));

        // Byte budget overflow rejected.
        let big = make_tar_gz(&[("repo/LICENSE", b"MIT"), ("repo/big.md", &[b'x'; 64])]);
        assert!(verify_tar_gz_bytes(&big, &pin)
            .unwrap_err()
            .contains("UPSTREAM_EXTRACTED_BUDGET_EXCEEDED"));

        // Symlink entry rejected.
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = Builder::new(&mut gz);
            let mut hdr = Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Symlink);
            hdr.set_size(0);
            hdr.set_cksum();
            builder
                .append_link(&mut hdr, "repo/link", "/etc/passwd")
                .unwrap();
            builder.finish().unwrap();
        }
        let sym = gz.finish().unwrap();
        assert!(verify_tar_gz_bytes(&sym, &pin)
            .unwrap_err()
            .contains("UPSTREAM_SYMLINK_REJECTED"));
    }
}
