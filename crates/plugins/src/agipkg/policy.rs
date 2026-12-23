//! Installation and boot both verify the staged bytes. Compatibility overrides
//! never confer publisher trust, and the embedded public key cannot grant it.
use std::{fs, path::Path, sync::atomic::Ordering};

use agistack_runtime::PluginManifestV2;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{codec, err, verified_directory, CHECKSUMS, MANIFEST, SIGNATURE};
use crate::{
    diagnostics::compute_dir_sha256, load_package_manifest, PluginManager, ResolvedRemotePackage,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageTrust {
    pub portable: bool,
    pub signer_key_id: Option<String>,
    pub trusted: bool,
    pub risk_accepted: bool,
    pub curated: bool,
}

pub(crate) fn is_package(path: &str) -> bool {
    path.split(['?', '#'])
        .next()
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".agipkg"))
}

pub(crate) fn has_metadata(document: &Value) -> bool {
    document.get("sdk_api_version").is_some() || document.get("artifact_hashes").is_some()
}

fn has_markers(dir: &Path) -> Result<bool, String> {
    if dir.join(CHECKSUMS).try_exists().map_err(err)?
        || dir.join(SIGNATURE).try_exists().map_err(err)?
    {
        return Ok(true);
    }
    let path = dir.join(MANIFEST);
    if !path.try_exists().map_err(err)? {
        return Ok(false);
    }
    let data = codec::read_file(&path, crate::archive::MAX_ARCHIVE_FILE_BYTES)?;
    Ok(has_metadata(&serde_json::from_slice(&data).map_err(err)?))
}

fn read_dir_compatibility_contracts(
    dir: &Path,
) -> Result<agistack_runtime::CompatibilityContracts, String> {
    let path = dir.join(MANIFEST);
    if !path.try_exists().map_err(err)? {
        return Ok(agistack_runtime::CompatibilityContracts::default());
    }
    let data = codec::read_file(&path, crate::archive::MAX_ARCHIVE_FILE_BYTES)?;
    let doc: Value = serde_json::from_slice(&data).map_err(err)?;
    agistack_runtime::CompatibilityContracts::from_manifest_value(&doc)
}

/// These host request handlers were removed. A valid signature or a local risk
/// override cannot make a required handler available. Optional grants may have
/// a fallback, and independent implementations may use any package ID.
fn check_host_requirements(manifest: &PluginManifestV2) -> Result<(), String> {
    for grant in &manifest.permissions.required {
        if matches!(
            grant.as_str(),
            "event:request:host.agent.op"
                | "event:request:host.llm.op"
                | "event:request:host.dev_workspace.op"
                | "event:request:host.mcp.op"
                | "event:request:host.memory.op"
                | "event:request:host.ptc.eval"
                | "event:request:host.fs.catalog"
                | "event:request:host.sandbox.tool_exec"
        ) {
            return Err(format!(
                "{}@{} requires retired host capability '{grant}'. Install a compatible signed package (0.2.1 or newer for first-party plugins).",
                manifest.id, manifest.version
            ));
        }
    }
    Ok(())
}

pub(crate) fn copy_source(source: &Path, stage: &Path) -> Result<(), String> {
    if has_markers(source)? {
        codec::materialize(&codec::read_dir(source)?, stage)
    } else {
        crate::diagnostics::copy_dir_safe(source, stage)
    }
}

/// Keep legacy import compatibility, but a renamed signed package must still
/// have a unique, canonical TAR representation (no duplicate or hidden files).
pub(crate) fn extract(bytes: &[u8], dest: &Path, portable: bool) -> Result<(), String> {
    if portable {
        return codec::materialize(&super::verify(bytes, None)?.files, dest);
    }
    crate::extract_archive_safe(bytes, dest)?;
    if has_markers(dest)? {
        super::verify(bytes, None)?;
    }
    Ok(())
}

pub(crate) fn unchanged(root: &Path, digest: &str) -> Result<(), String> {
    fn regular(path: &Path, depth: usize) -> Result<(), String> {
        let stat = fs::symlink_metadata(path).map_err(err)?;
        if stat.is_file() {
            return Ok(());
        }
        if !stat.is_dir() || depth > crate::archive::MAX_ARCHIVE_DEPTH {
            return Err("unsafe installed package tree".into());
        }
        for item in fs::read_dir(path).map_err(err)? {
            regular(&item.map_err(err)?.path(), depth + 1)?;
        }
        Ok(())
    }
    regular(root, 0)?;
    if compute_dir_sha256(root)? != digest {
        return Err("installed package was modified".into());
    }
    Ok(())
}

impl PluginManager {
    pub(crate) fn read_candidate(
        &self,
        dir: &Path,
    ) -> Result<(PluginManifestV2, PackageTrust), String> {
        let (manifest, contracts, trust) = self.read_package_metadata_with_contracts(dir)?;
        for cap in &contracts.required_capabilities {
            if cap == "execution:process" && crate::plugin_host_executable().is_err() {
                return Err(format!(
                    "ERR_CLIENT_UPGRADE_REQUIRED: plugin '{}' v{} requires host capability '{cap}' which is unavailable on this client",
                    manifest.id, manifest.version
                ));
            }
        }
        if manifest.runtime.kind == agistack_runtime::PluginRuntimeKind::Mcp
            && manifest.runtime.parallel
        {
            let target = crate::compat_resolver::current_host_os_arch();
            for server in &manifest.runtime.mcp_servers {
                if let Some(variants) = server.get("program_variants").and_then(Value::as_object) {
                    if !variants.contains_key(&target) {
                        return Err(format!(
                            "ERR_UNSUPPORTED_ENVIRONMENT: plugin '{}' v{} does not ship a signed MCP program for target '{target}'",
                            manifest.id, manifest.version
                        ));
                    }
                }
            }
        }
        self.kernel
            .preflight_guest_service_with_contracts(&manifest, &contracts)
            .map_err(|error| {
                let message = error.to_string();
                if message.contains("incompatible guest service contract")
                    || message.contains("unavailable guest service")
                {
                    format!("ERR_CLIENT_UPGRADE_REQUIRED: {message}")
                } else {
                    err(message)
                }
            })?;
        Ok((manifest, trust))
    }

    /// Signed metadata only. Loading or running a package requires read_candidate.
    pub(crate) fn read_package_metadata(
        &self,
        dir: &Path,
    ) -> Result<(PluginManifestV2, PackageTrust), String> {
        let (manifest, _, trust) = self.read_package_metadata_with_contracts(dir)?;
        Ok((manifest, trust))
    }

    pub(crate) fn read_package_metadata_with_contracts(
        &self,
        dir: &Path,
    ) -> Result<
        (
            PluginManifestV2,
            agistack_runtime::CompatibilityContracts,
            PackageTrust,
        ),
        String,
    > {
        let portable = has_markers(dir)?;
        let (manifest, contracts, signer_key_id, trusted) = if portable {
            let verified = verified_directory(dir, &self.profile_dir)?;
            (
                verified.manifest,
                verified.contracts,
                verified.signer_key_id,
                verified.trusted,
            )
        } else {
            let manifest = load_package_manifest(dir)?;
            let contracts = read_dir_compatibility_contracts(dir)?;
            (manifest, contracts, None, false)
        };
        check_host_requirements(&manifest)?;
        crate::manifest::check_package_transport(&manifest)?;
        if agistack_runtime::scoped_api::service::service_name(&manifest)
            .map_err(err)?
            .is_some()
            && !trusted
        {
            return Err("guest service requires a trusted publisher".into());
        }
        Ok((
            manifest,
            contracts,
            PackageTrust {
                portable,
                signer_key_id,
                trusted,
                risk_accepted: false,
                curated: false,
            },
        ))
    }

    pub(crate) fn requires_publisher_trust(
        &self,
        trust: &PackageTrust,
        remote: Option<&ResolvedRemotePackage>,
    ) -> bool {
        !trust.curated
            && (trust.portable || remote.is_some() || self.strict_packages.load(Ordering::Acquire))
    }

    pub(crate) fn authorize_install(
        &self,
        dir: &Path,
        remote: Option<&ResolvedRemotePackage>,
        curated: bool,
        accept_risk: bool,
        update_id: Option<&str>,
    ) -> Result<(PluginManifestV2, PackageTrust), String> {
        let (manifest, mut trust) = self.read_candidate(dir)?;
        if update_id.is_some_and(|id| id != manifest.id) {
            return Err("update changed plugin identity".into());
        }
        trust.check_binding(&manifest, remote)?;
        trust.check_parallel(&manifest)?;
        trust.curated = curated;
        if self.requires_publisher_trust(&trust, remote) && !trust.trusted {
            // A global mounted package cannot be exempted for just one tenant.
            if !matches!(self.profile_name.as_str(), "desktop" | "headless") || !accept_risk {
                return Err("untrusted publisher: configure trusted_publishers.json or explicitly accept risk in a local development profile".into());
            }
            trust.risk_accepted = true;
            self.logs.record(
                "warn",
                "install",
                Some(&manifest.id),
                None,
                "Explicit risk accepted for an untrusted publisher",
                json!({"signer_key_id":trust.signer_key_id,"version":manifest.version}),
            );
        }
        self.prevent_downgrade(&manifest.id, &trust)?;
        Ok((manifest, trust))
    }

    pub(crate) fn prevent_downgrade(&self, id: &str, trust: &PackageTrust) -> Result<(), String> {
        let ledger = self
            .ledger
            .read()
            .map_err(|_| "package ledger unavailable")?;
        if let Some(previous) = ledger
            .packages
            .get(id)
            .and_then(|p| p.package_trust.as_ref())
        {
            if (previous.portable && !trust.portable)
                || (previous.trusted && !trust.trusted)
                || (previous.signer_key_id.is_some()
                    && previous.signer_key_id != trust.signer_key_id
                    && !trust.trusted)
            {
                return Err("publisher trust downgrade rejected".into());
            }
        }
        Ok(())
    }

    /// Installed legacy packages predating signature support can migrate only
    /// when the previous installation record still matches their exact bytes.
    pub(crate) fn read_installed(
        &self,
        dir: &Path,
    ) -> Result<(PluginManifestV2, Option<String>), String> {
        let (manifest, current) = self.read_candidate(dir)?;
        // A development directory cannot opt itself into parallel execution
        // by bypassing install. This also applies when migrating a legacy row.
        current.check_parallel(&manifest)?;
        let ledger = self
            .ledger
            .read()
            .map_err(|_| "package ledger unavailable")?;
        let previous = ledger.packages.get(&manifest.id);
        let strict = self.strict_packages.load(Ordering::Acquire);
        if current.portable
            || strict
            || previous
                .and_then(|p| p.package_trust.as_ref())
                .is_some_and(|p| p.portable)
        {
            let previous = previous.ok_or("missing package installation record")?;
            if dir != self.installed_dir.join(&manifest.id) || previous.version != manifest.version
            {
                return Err("installed package identity changed".into());
            }
            unchanged(dir, &previous.sha256)?;
            if let Some(record) = &previous.package_trust {
                if current.portable != record.portable
                    || current.signer_key_id != record.signer_key_id
                    || (record.trusted && !current.trusted)
                    || !(record.curated
                        || current.trusted
                        || (record.risk_accepted
                            && matches!(self.profile_name.as_str(), "desktop" | "headless")))
                {
                    return Err("installed package trust revoked".into());
                }
            } else if current.portable {
                return Err("missing verified package provenance".into());
            }
        }
        let binding = (current.portable || strict)
            .then(|| current.binding(dir))
            .transpose()?;
        Ok((manifest, binding))
    }

    pub(crate) async fn inspect_entries(
        &self,
        dir: &Path,
        manifest: &PluginManifestV2,
        allow_legacy_runtime: bool,
    ) -> Result<(), String> {
        crate::verify_package_entries(dir, manifest)?;
        if manifest.runtime.kind == agistack_runtime::PluginRuntimeKind::WasmModule
            || (allow_legacy_runtime && !self.strict_packages.load(Ordering::Acquire))
        {
            self.validate_package_runtime(dir, manifest).await?;
        }
        Ok(())
    }
}

impl PackageTrust {
    fn check_parallel(&self, manifest: &PluginManifestV2) -> Result<(), String> {
        if manifest.runtime.parallel
            && !(self.portable && self.trusted && self.signer_key_id.is_some())
        {
            return Err("parallel packages require a trusted signature".into());
        }
        Ok(())
    }

    pub(crate) fn check_binding(
        &self,
        manifest: &PluginManifestV2,
        remote: Option<&ResolvedRemotePackage>,
    ) -> Result<(), String> {
        if let Some(download) = remote {
            if download
                .expected_plugin_id
                .as_ref()
                .is_some_and(|id| id != &manifest.id)
                || download
                    .expected_version
                    .as_ref()
                    .is_some_and(|version| version != &manifest.version)
                || download
                    .expected_signer_key_id
                    .as_ref()
                    .is_some_and(|id| Some(id) != self.signer_key_id.as_ref())
            {
                return Err("package does not match market identity, version or signer".into());
            }
        }
        Ok(())
    }
}

impl ResolvedRemotePackage {
    pub(crate) fn requires_portable_package(&self) -> bool {
        is_package(&self.url)
            || self.expected_signer_key_id.is_some()
            || self.url.starts_with("oci://")
    }
}

#[cfg(test)]
#[path = "policy_tests.rs"]
mod tests;
