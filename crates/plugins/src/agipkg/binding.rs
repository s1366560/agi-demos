//! An install approval is scoped to the exact preview, including its trust
//! decision. A changed publisher allowlist invalidates a previous preview.
use super::{codec, err, PackageTrust};
use crate::{archive::ExtractBudget, fiber_bridge::InstalledPackageState, PluginManager};
use ring::digest;
use std::{fs, path::Path};

#[derive(Default)]
pub(crate) struct InstallBinding<'a> {
    pub expected_sha256: Option<&'a str>,
    pub update_id: Option<&'a str>,
}

impl PackageTrust {
    pub(crate) fn binding(&self, dir: &Path) -> Result<String, String> {
        fn walk(
            dir: &Path,
            depth: usize,
            portable: bool,
            budget: &mut ExtractBudget,
            digest: &mut digest::Context,
        ) -> Result<(), String> {
            if depth > crate::archive::MAX_ARCHIVE_DEPTH
                || !fs::symlink_metadata(dir).map_err(err)?.is_dir()
            {
                return Err("unsafe package directory".into());
            }
            let mut children = Vec::new();
            for entry in fs::read_dir(dir).map_err(err)? {
                let entry = entry.map_err(err)?;
                let name = entry
                    .file_name()
                    .into_string()
                    .map_err(|_| "non-UTF-8 package path")?;
                // Legacy source copies omit compiler and VCS directories. Portable
                // packages reject these paths and never omit anything from the hash.
                if !portable && matches!(name.as_str(), ".git" | "target" | "node_modules") {
                    continue;
                }
                children.push((name, entry.path()));
                if children.len() > crate::archive::MAX_ARCHIVE_FILES {
                    return Err("too many package entries".into());
                }
            }
            children.sort();
            for (name, path) in children {
                digest.update(&(name.len() as u64).to_be_bytes());
                digest.update(name.as_bytes());
                let stat = fs::symlink_metadata(&path).map_err(err)?;
                if stat.is_dir() {
                    digest.update(b"D");
                    budget.reserve_dir()?;
                    walk(&path, depth + 1, portable, budget, digest)?;
                    digest.update(b"E");
                } else {
                    let data = codec::read_file(&path, budget.reserve_file(Some(stat.len()))?)?;
                    budget.commit_bytes(data.len() as u64)?;
                    digest.update(b"F");
                    digest.update(&(data.len() as u64).to_be_bytes());
                    digest.update(digest::digest(&digest::SHA256, &data).as_ref());
                }
            }
            Ok(())
        }
        let mut digest = digest::Context::new(&digest::SHA256);
        digest.update(&[self.trusted as u8, self.portable as u8]);
        walk(
            dir,
            0,
            self.portable,
            &mut ExtractBudget::default(),
            &mut digest,
        )?;
        Ok(super::digest_hex(digest.finish()))
    }
}

/// Snapshot the exact signed bytes for this mount. The package can retire or
/// roll back while an admitted request is waiting to start its first worker.
pub(crate) fn process_module(
    pkg: &InstalledPackageState,
    profile: &Path,
) -> Result<Vec<u8>, String> {
    let mut verified = super::verified_directory(&pkg.dir, profile)?;
    if !verified.trusted || verified.signer_key_id.is_none() || verified.manifest != pkg.manifest {
        return Err("invalid process package identity".into());
    }
    // Match compute_dir_sha256 using the same in-memory snapshot as signature verification.
    let mut hasher = digest::Context::new(&digest::SHA256);
    for (path, bytes) in &verified.files {
        hasher.update(path.as_bytes());
        hasher.update(b"\0");
        hasher.update(bytes);
        hasher.update(b"\0");
    }
    let expected = super::digest_hex(hasher.finish());
    if pkg.dir.file_name().and_then(|s| s.to_str()) != Some(expected.as_str()) {
        return Err("unexpected process artifact digest".into());
    }
    verified
        .files
        .remove(
            pkg.manifest
                .runtime
                .entry
                .as_ref()
                .ok_or("missing wasm entry")?,
        )
        .filter(|bytes| bytes.len() <= agistack_plugin_host_protocol::MAX_WASM_BYTES)
        .ok_or_else(|| "invalid process module".into())
}

impl PluginManager {
    pub(crate) fn revalidate_mount(&self, pkg: &InstalledPackageState) -> Result<(), String> {
        if let Some(expected) = &pkg.package_binding {
            let (manifest, trust) = self.read_candidate(&pkg.dir)?;
            if manifest != pkg.manifest || trust.binding(&pkg.dir)? != *expected {
                return Err("package content or publisher trust changed".into());
            }
        }
        Ok(())
    }
}

#[test]
fn previous_installation_digests_remain_valid() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("docs")).unwrap();
    fs::write(root.path().join("empty"), []).unwrap();
    fs::write(root.path().join("docs/bin"), [0, 255]).unwrap();
    let trust = PackageTrust {
        portable: true,
        signer_key_id: Some("fixture".into()),
        trusted: true,
        risk_accepted: false,
        curated: false,
    };
    // Existing ledger records hash relative paths and bytes separated by NUL.
    assert_eq!(
        crate::diagnostics::compute_dir_sha256(root.path()).unwrap(),
        "8ad943fe7ac2779aeb5eb48ad61ec93d3a0677127f670365165d3c75ddaf1915"
    );
    // Approval instead binds trust flags and a length-prefixed directory tree.
    assert_eq!(
        trust.binding(root.path()).unwrap(),
        "8783ac6952115a650944fc4caef435785007c82013ff5c410ba011f56c9dedf2"
    );
}
