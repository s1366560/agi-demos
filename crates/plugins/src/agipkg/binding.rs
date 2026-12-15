//! An install approval is scoped to the exact preview, including its trust
//! decision. A changed publisher allowlist invalidates a previous preview.
use super::{codec, err, PackageTrust};
use crate::{archive::ExtractBudget, fiber_bridge::InstalledPackageState, PluginManager};
use sha2::{Digest, Sha256};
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
            digest: &mut Sha256,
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
                digest.update((name.len() as u64).to_be_bytes());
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
                    digest.update((data.len() as u64).to_be_bytes());
                    digest.update(Sha256::digest(data));
                }
            }
            Ok(())
        }
        let mut digest = Sha256::new();
        digest.update([self.trusted as u8, self.portable as u8]);
        walk(
            dir,
            0,
            self.portable,
            &mut ExtractBudget::default(),
            &mut digest,
        )?;
        Ok(format!("{:x}", digest.finalize()))
    }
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
