//! Portable, deterministic plugin artifacts. Verification and indexing are
//! data-only operations. No guest execution or compiler runs here.
mod binding;
pub(crate) use binding::{process_module, InstallBinding};
mod codec;
mod policy;
pub mod publishers;
mod signature;
pub use policy::PackageTrust;
pub(crate) use policy::{copy_source, extract, has_metadata, is_package, unchanged};
pub use publishers::{TrustedPublisherEntry, TrustedPublisherStore};

use std::{collections::BTreeMap, path::Path};

use agistack_runtime::{PluginManifestV2, PluginRuntimeKind, PLUGIN_SCHEMA_VERSION_V2_1};
use ring::digest;
use serde::Serialize;
use serde_json::Value;

pub(crate) use signature::{
    key_id_from_public, parse_public_key as parse_public_key_b64, read_signature_timestamp,
    sign_detached, verify_detached,
};
pub use signature::{keygen, sign, DEFAULT_OFFICIAL_PUBLISHER_KEY};

const MANIFEST: &str = "agistack-plugin.json";
const SIGNATURE: &str = "SIGNATURE.ed25519";
const CHECKSUMS: &str = "CHECKSUMS.sha256";
pub(crate) use codec::{read_file, write_atomic};
type Files = BTreeMap<String, Vec<u8>>;

pub struct VerifiedPackage {
    pub manifest: PluginManifestV2,
    pub contracts: agistack_runtime::CompatibilityContracts,
    pub files: BTreeMap<String, Vec<u8>>,
    pub signer_key_id: Option<String>,
    pub trusted: bool,
}

fn err(error: impl std::fmt::Display) -> String {
    format!("agipkg: {error}")
}
fn canonical(value: &impl Serialize) -> Result<Vec<u8>, String> {
    serde_jcs::to_vec(value).map_err(err)
}
// Native package tools already use ring for signatures. Use its optimized
// SHA-256 implementation for large payloads in development builds too.
pub(crate) fn sha256(bytes: &[u8]) -> String {
    digest_hex(digest::digest(&digest::SHA256, bytes))
}

pub(crate) fn digest_hex(digest: digest::Digest) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(digest.as_ref().len() * 2);
    for byte in digest.as_ref() {
        write!(out, "{byte:02x}").expect("writing to a String cannot fail");
    }
    out
}

fn checksums(files: &Files) -> Vec<u8> {
    let mut table = Vec::new();
    for (name, bytes) in files {
        if !matches!(name.as_str(), CHECKSUMS | SIGNATURE) {
            table.extend(format!("{}  {name}\n", sha256(bytes)).as_bytes());
        }
    }
    table
}
fn payload_hashes(files: &Files) -> Value {
    Value::Object(
        files
            .iter()
            .filter(|(name, _)| !matches!(name.as_str(), MANIFEST | SIGNATURE | CHECKSUMS))
            .map(|(name, bytes)| (name.clone(), Value::String(sha256(bytes))))
            .collect(),
    )
}

fn normalize_map(bytes: &[u8], base: &str) -> Result<Vec<u8>, String> {
    fn visit(map: &mut Value, base: &str) -> Result<(), String> {
        if map.get("version").and_then(Value::as_u64) != Some(3) {
            return Err("invalid source map version".into());
        }
        if let Some(sections) = map.get_mut("sections") {
            for section in sections
                .as_array_mut()
                .ok_or("invalid source map sections")?
            {
                visit(&mut section["map"], base)?;
            }
        } else {
            map["sourceRoot"] = Value::String(base.into());
            for source in map["sources"]
                .as_array_mut()
                .ok_or("invalid source map sources")?
            {
                let path = source
                    .as_str()
                    .ok_or("invalid source map path")?
                    .replace('\\', "/");
                let normalized = path
                    .rsplit_once("/src/")
                    .map(|(_, suffix)| format!("src/{suffix}"))
                    .unwrap_or_else(|| path.rsplit('/').next().unwrap_or_default().to_string());
                if normalized.contains("..") || normalized.is_empty() {
                    return Err("invalid source map source".into());
                }
                *source = Value::String(normalized);
            }
        }
        if let Some(file) = map.get_mut("file") {
            let name = file
                .as_str()
                .ok_or("invalid source map file")?
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or_default();
            *file = Value::String(name.into());
        }
        Ok(())
    }
    let mut value: Value = serde_json::from_slice(bytes).map_err(err)?;
    visit(&mut value, base)?;
    canonical(&value)
}

fn validate_manifest(manifest: &PluginManifestV2, files: &Files) -> Result<(), String> {
    manifest.validate()?;
    crate::program::validate(manifest, files)?;
    semver::Version::parse(&manifest.version).map_err(err)?;
    if !manifest.supports_portable_runtime()
        || manifest.runtime.kind == PluginRuntimeKind::NativeModule
    {
        return Err("portable packages require Schema 2.1+ and a non-native runtime".into());
    }
    if manifest
        .runtime
        .bytecode_entry
        .as_ref()
        .is_some_and(|name| !files.contains_key(name))
    {
        return Err("missing declared bytecode entry".into());
    }
    if files
        .get("icon.svg")
        .is_some_and(|icon| icon.len() > 256 * 1024)
    {
        return Err("package icon exceeds 256 KiB".into());
    }
    if matches!(
        manifest.runtime.kind,
        PluginRuntimeKind::WasmJs | PluginRuntimeKind::WasmModule
    ) && !manifest
        .runtime
        .entry
        .as_ref()
        .is_some_and(|entry| files.contains_key(entry))
    {
        return Err("missing backend package entry".into());
    }
    Ok(())
}

/// Pack a prepared, self-contained directory. Build-only fields belong to the
/// signed JSON envelope and never become part of guest manifest equality.
pub fn pack(stage: &Path, output: &Path) -> Result<(), String> {
    let mut files = codec::read_dir(stage)?;
    if files.contains_key(CHECKSUMS) || files.contains_key(SIGNATURE) {
        return Err("staged package contains stale signature or checksums".into());
    }
    let raw_doc: Value =
        serde_json::from_slice(files.get(MANIFEST).ok_or("missing agistack-plugin.json")?)
            .map_err(err)?;
    let contracts = agistack_runtime::CompatibilityContracts::from_manifest_value(&raw_doc)?;
    let mut manifest: PluginManifestV2 = serde_json::from_value(raw_doc).map_err(err)?;
    manifest.validate()?;
    if manifest.schema_version == agistack_runtime::PLUGIN_SCHEMA_VERSION_V2 {
        manifest.schema_version = PLUGIN_SCHEMA_VERSION_V2_1.into();
    }
    validate_manifest(&manifest, &files)?;
    crate::manifest::check_package_transport(&manifest)?;
    crate::verify_package_entries(stage, &manifest)?;
    let source_root = format!("agistack-plugin://{}@{}/", manifest.id, manifest.version);
    for (name, bytes) in &mut files {
        if name.ends_with(".map") {
            *bytes = normalize_map(bytes, &source_root)?;
        }
    }
    let mut envelope = serde_json::to_value(manifest).map_err(err)?;
    contracts.merge_into_manifest_value(&mut envelope);
    envelope["sdk_api_version"] = Value::String(crate::AGISTACK_PLUGIN_API_VERSION.into());
    envelope["artifact_hashes"] = payload_hashes(&files);
    files.insert(MANIFEST.into(), canonical(&envelope)?);
    files.insert(CHECKSUMS.into(), checksums(&files));
    codec::write_atomic(output, &codec::encode(&files)?)
}

/// Check structure, all payload hashes and, when present, the signature.
/// An unsigned package can be previewed. Installation separately enforces
/// publisher trust and the runtime profile's risk policy.
pub fn verify(bytes: &[u8], trusted_keys: Option<&Path>) -> Result<VerifiedPackage, String> {
    verify_files(codec::decode(bytes)?, trusted_keys)
}

fn verify_files(files: Files, trusted_keys: Option<&Path>) -> Result<VerifiedPackage, String> {
    let verified = verify_envelope(files, trusted_keys)?;
    crate::manifest::check_package_transport(&verified.manifest)?;
    Ok(verified)
}

/// Static indexes also serve older hosts. Only trusted publishers can supply
/// releases using a historical transport. Preview, install, signing and
/// activation still require the current host's transport through verify_files.
pub(crate) fn verify_index_release(
    bytes: &[u8],
    trusted_keys: Option<&Path>,
) -> Result<VerifiedPackage, String> {
    let verified = verify_envelope(codec::decode(bytes)?, trusted_keys)?;
    if verified.signer_key_id.is_none() {
        return Err("unsigned agipkg".into());
    }
    if !verified.trusted {
        if trusted_keys.is_some() {
            return Err("untrusted package publisher".into());
        }
        crate::manifest::check_package_transport(&verified.manifest)?;
    }
    Ok(verified)
}

fn verify_envelope(files: Files, trusted_keys: Option<&Path>) -> Result<VerifiedPackage, String> {
    if files.get(CHECKSUMS).ok_or("missing package checksums")? != &checksums(&files) {
        return Err("package checksums mismatch".into());
    }
    let raw = files.get(MANIFEST).ok_or("missing agistack-plugin.json")?;
    let document: Value = serde_json::from_slice(raw).map_err(err)?;
    if &canonical(&document)? != raw || document["artifact_hashes"] != payload_hashes(&files) {
        return Err("non-canonical manifest or invalid package payload hashes".into());
    }
    let sdk_ver = semver::Version::parse(
        document["sdk_api_version"]
            .as_str()
            .ok_or("missing sdk_api_version")?,
    )
    .map_err(err)?;
    let host_ver = semver::Version::parse(crate::AGISTACK_PLUGIN_API_VERSION).map_err(err)?;
    let compatible_sdk = if host_ver.major > 0 {
        sdk_ver.major == host_ver.major && sdk_ver.minor <= host_ver.minor
    } else {
        sdk_ver.major == 0 && sdk_ver.minor == host_ver.minor
    };
    if !compatible_sdk {
        return Err(format!(
            "incompatible sdk_api_version '{sdk_ver}' for host API '{host_ver}'"
        ));
    }
    let contracts = agistack_runtime::CompatibilityContracts::from_manifest_value(&document)?;
    let manifest: PluginManifestV2 = serde_json::from_value(document).map_err(err)?;
    validate_manifest(&manifest, &files)?;
    let (signer_key_id, trusted) = signature::check(&files, trusted_keys)?;
    Ok(VerifiedPackage {
        manifest,
        contracts,
        files,
        signer_key_id,
        trusted,
    })
}

fn verified_directory(dir: &Path, profile_dir: &Path) -> Result<VerifiedPackage, String> {
    let path = profile_dir.join("trusted_publishers.json");
    let configured = path.try_exists().map_err(err)?;
    verify_files(codec::read_dir(dir)?, configured.then_some(path.as_path()))
}

/// Extract only the explicitly declared bytecode from the exact bytes that
/// passed signature, hash, and external trust checks. Never re-read its path.
pub fn trusted_bytecode(dir: &Path, profile_dir: &Path) -> Option<Vec<u8>> {
    let mut verified = verified_directory(dir, profile_dir).ok()?;
    if !verified.trusted {
        return None;
    }
    verified
        .files
        .remove(verified.manifest.runtime.bytecode_entry.as_ref()?)
}

/// Read one local archive with the same regular-file check and size bound as install.
pub fn read_archive(path: &Path) -> Result<Vec<u8>, String> {
    codec::read_file(path, crate::archive::MAX_ARCHIVE_TOTAL_BYTES)
}

/// Copy a developer-provided prebuilt tree to a fresh, private staging area.
/// This only accepts source metadata. The host derives bytecode and hashes.
pub fn stage_prebuilt(source: &Path, stage: &Path) -> Result<PluginManifestV2, String> {
    let files = codec::read_dir(source)?;
    let value: Value =
        serde_json::from_slice(files.get(MANIFEST).ok_or("missing agistack-plugin.json")?)
            .map_err(err)?;
    if has_metadata(&value)
        || files.contains_key(CHECKSUMS)
        || files.contains_key(SIGNATURE)
        || files.keys().any(|path| path.ends_with(".qjsc"))
        || !value["runtime"]["bytecode_entry"].is_null()
    {
        return Err("prebuilt package contains reserved metadata or bytecode".into());
    }
    let manifest: PluginManifestV2 = serde_json::from_value(value).map_err(err)?;
    manifest.validate()?;
    codec::materialize(&files, stage)?;
    crate::verify_package_entries(stage, &manifest)?;
    Ok(manifest)
}

#[cfg(test)]
mod market_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    #[test]
    fn a_rewritten_payload_and_recomputed_checksums_cannot_reuse_the_old_signature() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        fs::create_dir_all(stage.join("ui")).unwrap();
        let manifest = PluginManifestV2::new(
            "fixture",
            "Fixture",
            "1.0.0",
            PluginRuntimeKind::Declarative,
        );
        fs::write(stage.join(MANIFEST), canonical(&manifest).unwrap()).unwrap();
        fs::write(stage.join("ui/client.mjs"), "original").unwrap();
        let archive = dir.path().join("test.agipkg");
        let key = dir.path().join("developer.key");
        pack(&stage, &archive).unwrap();
        keygen(&key).unwrap();
        sign(&archive, &key).unwrap();
        let mut files = verify(&fs::read(&archive).unwrap(), None).unwrap().files;
        files.insert("ui/client.mjs".into(), b"substituted".to_vec());
        assert!(verify(&codec::encode(&files).unwrap(), None).is_err());
        let mut doc: Value = serde_json::from_slice(&files[MANIFEST]).unwrap();
        doc["artifact_hashes"] = payload_hashes(&files);
        files.insert(MANIFEST.into(), canonical(&doc).unwrap());
        files.insert(CHECKSUMS.into(), checksums(&files));
        let forged = codec::encode(&files).unwrap();
        assert_eq!(
            verify(&forged, None).err().as_deref(),
            Some("invalid package signature")
        );
        fs::write(&archive, forged).unwrap();
        assert!(sign(&archive, &key).is_err());
    }
}
