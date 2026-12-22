//! Wasmtime reads executable code from this directory. Never derive it from
//! a profile, package, workspace, manifest, RPC payload or the working directory.
use std::{
    fs::{self, DirBuilder},
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Component, Path, PathBuf},
};

const CACHE: &str = ".agistack-plugin-code-v1";

// Trust the Host's OS account and root, never a replaceable path component.
// Check each component before walking into the next one, without following
// symlinks or relaxing permissions on any existing directory.
fn trusted(path: &Path, uid: u32, private: bool) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    meta.is_dir()
        && if private {
            meta.uid() == uid && meta.mode() & 0o077 == 0
        } else {
            (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0
        }
}

fn ensure_private(path: &Path, uid: u32) -> Option<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    trusted(path, uid, true).then_some(())
}

fn resolve(base: &Path, uid: u32) -> Option<PathBuf> {
    if !base.is_absolute() {
        return None;
    }
    let mut ancestor = PathBuf::new();
    for component in base.components() {
        if !matches!(component, Component::RootDir | Component::Normal(_)) {
            return None;
        }
        ancestor.push(component);
        if !trusted(&ancestor, uid, false) {
            return None;
        }
    }
    base.file_name()?;
    if fs::symlink_metadata(base).ok()?.uid() != uid {
        return None;
    }
    let directory = base.join(CACHE);
    ensure_private(&directory, uid)?;
    Some(directory)
}

pub(super) fn directory() -> Option<PathBuf> {
    // Use only the service account's protected home. In particular, do not
    // follow XDG overrides pointing into a checkout or shared data directory.
    let home = PathBuf::from(std::env::var_os("HOME")?);
    resolve(&home, rustix::process::geteuid().as_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn private_cache_must_belong_to_the_host_and_never_follow_links() {
        let uid = rustix::process::geteuid().as_raw();
        let root = tempfile::tempdir().unwrap();
        let cache = root.path().join(CACHE);
        ensure_private(&cache, uid).unwrap();
        ensure_private(&cache, uid).unwrap();
        assert!(!trusted(&cache, uid.wrapping_add(1), true));
        let link = root.path().join("redirect");
        symlink(&cache, &link).unwrap();
        assert!(ensure_private(&link, uid).is_none());
        assert!(!trusted(&link, uid, false));
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o750)).unwrap();
        assert!(ensure_private(&cache, uid).is_none());
        assert!(trusted(&cache, uid, false));
        fs::set_permissions(&cache, fs::Permissions::from_mode(0o770)).unwrap();
        assert!(!trusted(&cache, uid, false));
        assert!(resolve(Path::new("relative/cache"), uid).is_none());
        assert!(resolve(Path::new("/../cache"), uid).is_none());
    }
}
