//! The legacy bridge only inspects package.json and display assets in memory.
//! No npm executable, lifecycle script, plugin entry, or MCP process is run.
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
};

use agistack_runtime::PluginRuntimeKind;
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::read::GzDecoder;
use serde_json::Value;
use sha2::{Digest, Sha256, Sha512};

use super::Package;
use crate::archive::{
    BoundedReader, MAX_ARCHIVE_DEPTH, MAX_ARCHIVE_FILES, MAX_ARCHIVE_FILE_BYTES,
    MAX_ARCHIVE_TOTAL_BYTES, MAX_TAR_STREAM_BYTES,
};

pub(crate) fn integrity(expected: &str, bytes: &[u8]) -> Result<(), String> {
    let matches = if let Some(raw) = expected.strip_prefix("sha512-") {
        STANDARD.encode(Sha512::digest(bytes)) == raw
    } else if let Some(raw) = expected.strip_prefix("sha256-") {
        STANDARD.encode(Sha256::digest(bytes)) == raw
    } else {
        super::sha256_hex(bytes)
            .eq_ignore_ascii_case(expected.strip_prefix("sha256:").unwrap_or(expected))
    };
    if !matches {
        return Err("tarball integrity mismatch or unsupported checksum".into());
    }
    Ok(())
}

pub(super) fn inspect(bytes: &[u8], expected_name: Option<&str>) -> Result<Package, String> {
    let reader = BoundedReader::new(GzDecoder::new(bytes), MAX_TAR_STREAM_BYTES);
    let mut archive = tar::Archive::new(reader);
    let mut files = BTreeMap::new();
    let mut names = BTreeSet::new();
    let mut total = 0;
    for item in archive.entries().map_err(|_| "invalid npm archive")? {
        let mut item = item.map_err(|_| "invalid npm entry")?;
        let kind = item.header().entry_type();
        let path = item.path_bytes();
        let raw = std::str::from_utf8(&path).map_err(|_| "non-UTF8 npm path")?;
        if kind.is_dir() && raw.trim_end_matches('/') == "package" {
            continue;
        }
        let name = raw
            .strip_prefix("package/")
            .ok_or("missing npm package/ root")?
            .trim_end_matches('/');
        if name.split('/').any(|s| matches!(s, "" | "." | ".."))
            || name.contains(['\\', ':', '\0'])
            || name.split('/').count() > MAX_ARCHIVE_DEPTH
            || !names.insert(name.to_owned())
            || names.len() > MAX_ARCHIVE_FILES
            || (!kind.is_file() && !kind.is_dir())
            || item.size() > MAX_ARCHIVE_FILE_BYTES
        {
            return Err("unsafe npm archive path, entry or size".into());
        }
        total += item.size();
        if total > MAX_ARCHIVE_TOTAL_BYTES {
            return Err("npm archive size budget exceeded".into());
        }
        if matches!(
            name,
            "agistack-plugin.json" | "CHECKSUMS.sha256" | "SIGNATURE.ed25519"
        ) {
            return Err("cannot treat an agipkg as an unsigned npm tarball".into());
        }
        if kind.is_file()
            && (name == "package.json" || name == "icon.svg" || name.starts_with("locale/"))
        {
            let name = name.to_owned();
            let mut data = Vec::new();
            item.read_to_end(&mut data)
                .map_err(|_| "truncated npm metadata")?;
            files.insert(name, data);
        }
    }
    // Drive gzip CRC and stream-budget validation through the end of the member.
    std::io::copy(&mut archive.into_inner(), &mut std::io::sink())
        .map_err(|_| "invalid npm gzip stream")?;
    let raw = files.get("package.json").ok_or("missing package.json")?;
    let pkg: Value = serde_json::from_slice(raw).map_err(|_| "invalid package.json")?;
    if expected_name.is_some_and(|n| pkg["name"] != n)
        || (!pkg["dsh"].is_object() && !pkg["agistack"].is_object())
    {
        return Err("not a matching DSH or AGI Stack npm plugin".into());
    }
    let manifest = crate::manifest::parse_package_json(raw)?;
    if !matches!(
        manifest.runtime.kind,
        PluginRuntimeKind::Declarative | PluginRuntimeKind::Mcp
    ) {
        return Err("legacy npm bridge only accepts declarative or MCP plugins".into());
    }
    Ok(Package {
        manifest,
        contracts: agistack_runtime::CompatibilityContracts::default(),
        files,
        signer_key_id: None,
    })
}
