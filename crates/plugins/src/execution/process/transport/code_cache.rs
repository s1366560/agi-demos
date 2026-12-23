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
    !meta.file_type().is_symlink()
        && meta.is_dir()
        && if private {
            meta.uid() == uid && meta.mode() & 0o077 == 0
        } else {
            (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0
        }
}

fn trusted_ancestor(path: &Path, uid: u32, allow_sticky: bool) -> Option<bool> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    if (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0 {
        return Some(meta.uid() == 0);
    }
    if allow_sticky && meta.uid() == 0 && (meta.mode() & 0o1000 != 0) {
        return Some(false);
    }
    None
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

fn resolve_scratch_parent(base: &Path, uid: u32, hops: u8) -> Option<PathBuf> {
    if !base.is_absolute() {
        return None;
    }
    let mut current = PathBuf::new();
    let mut parent_root_locked = false;
    for component in base.components() {
        if !matches!(component, Component::RootDir | Component::Normal(_)) {
            return None;
        }
        current.push(component);
        #[cfg(target_os = "macos")]
        if parent_root_locked {
            if let Ok(meta) = fs::symlink_metadata(&current) {
                if meta.file_type().is_symlink() && meta.uid() == 0 && hops > 0 {
                    let target = fs::read_link(&current).ok()?;
                    let resolved = if target.is_absolute() {
                        target
                    } else {
                        current.parent()?.join(target)
                    };
                    current = resolve_scratch_parent(&resolved, uid, hops - 1)?;
                    let meta = fs::symlink_metadata(&current).ok()?;
                    parent_root_locked = meta.uid() == 0 && (meta.mode() & 0o022 == 0);
                    continue;
                }
            }
        }
        let _ = (parent_root_locked, hops);
        parent_root_locked = trusted_ancestor(&current, uid, true)?;
    }
    Some(current)
}

pub(super) fn directory() -> Option<PathBuf> {
    // Use only the service account's protected home. In particular, do not
    // follow XDG overrides pointing into a checkout or shared data directory.
    let home = PathBuf::from(std::env::var_os("HOME")?);
    resolve(&home, rustix::process::geteuid().as_raw())
}

pub(super) fn scratch_parent() -> Option<PathBuf> {
    let base = std::env::temp_dir();
    resolve_scratch_parent(&base, rustix::process::geteuid().as_raw(), 4)
}

pub(super) fn is_private_dir(path: &Path) -> bool {
    trusted(path, rustix::process::geteuid().as_raw(), true)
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

    #[test]
    fn scratch_parent_rejects_traversal_symlinks_and_untrusted_writable_dirs() {
        let uid = rustix::process::geteuid().as_raw();
        assert!(resolve_scratch_parent(Path::new("relative/tmp"), uid, 4).is_none());
        assert!(resolve_scratch_parent(Path::new("/tmp/../tmp"), uid, 4).is_none());

        let root = tempfile::tempdir().unwrap();
        let private_dir = root.path().join("private");
        fs::create_dir(&private_dir).unwrap();
        fs::set_permissions(&private_dir, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(resolve_scratch_parent(&private_dir, uid, 4).is_some());

        let link = root.path().join("symlink_tmp");
        symlink(&private_dir, &link).unwrap();
        assert!(resolve_scratch_parent(&link, uid, 4).is_none());

        let world_writable = root.path().join("world_writable");
        fs::create_dir(&world_writable).unwrap();
        fs::set_permissions(&world_writable, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(resolve_scratch_parent(&world_writable, uid, 4).is_none());

        // A user-owned directory with sticky bit is still not a root-owned sticky temp root.
        if uid != 0 {
            let user_sticky = root.path().join("user_sticky");
            fs::create_dir(&user_sticky).unwrap();
            fs::set_permissions(&user_sticky, fs::Permissions::from_mode(0o1777)).unwrap();
            assert!(resolve_scratch_parent(&user_sticky, uid, 4).is_none());
        }
    }
}
