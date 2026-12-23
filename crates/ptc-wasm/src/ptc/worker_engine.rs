//! Engine for a single immutable, signed module per worker. The in-process
//! QuickJS engine and native Wasmtime adapter retain their existing defaults.

use std::{
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};
use wasmtime::{Cache, CacheConfig, Config, Engine};

static WORKER: OnceLock<Result<Engine, String>> = OnceLock::new();

fn worker_config(cache: Option<Cache>) -> Config {
    let mut config = super::base_config();
    // Keep optimized guest code for repeated calls. Workers never expose
    // backtraces, so there is no need to record debug maps.
    config
        .wasm_backtrace_max_frames(None)
        .generate_address_map(false)
        .cache(cache);
    crate::wasm_module::configure_process_allocator(&mut config);
    config
}

// Wasmtime will load native code. Do not follow redirected or shared files,
// and bound the work even if the account's cache has grown unexpectedly.
#[cfg(unix)]
fn check_tree(path: &Path, uid: u32, depth: u8, remaining: &mut usize) -> Option<()> {
    use std::os::unix::fs::MetadataExt;

    for entry in std::fs::read_dir(path).ok()? {
        *remaining = remaining.checked_sub(1)?;
        let entry = entry.ok()?;
        let metadata = entry.metadata().ok()?;
        if metadata.file_type().is_symlink()
            || metadata.uid() != uid
            || metadata.mode() & 0o022 != 0
        {
            return None;
        }
        if metadata.is_dir() {
            check_tree(&entry.path(), uid, depth.checked_sub(1)?, remaining)?;
        } else if !metadata.is_file() || metadata.nlink() != 1 {
            return None;
        }
    }
    Some(())
}

#[cfg(unix)]
fn trusted_ancestor(path: &Path, uid: u32) -> Option<bool> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return None;
    }
    if (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0 {
        return Some(meta.uid() == 0);
    }
    if meta.uid() == 0 && (meta.mode() & 0o1000 != 0) {
        return Some(false);
    }
    None
}

#[cfg(unix)]
fn check_ancestors(parent: &Path, uid: u32, hops: u8) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    let mut parent_root_locked = false;
    for component in parent.components() {
        if !matches!(component, Component::RootDir | Component::Normal(_)) {
            return None;
        }
        current.push(component);
        #[cfg(target_os = "macos")]
        if parent_root_locked {
            use std::os::unix::fs::MetadataExt;
            if let Ok(meta) = std::fs::symlink_metadata(&current) {
                if meta.file_type().is_symlink() && meta.uid() == 0 && hops > 0 {
                    let target = std::fs::read_link(&current).ok()?;
                    let resolved = if target.is_absolute() {
                        target
                    } else {
                        current.parent()?.join(target)
                    };
                    current = check_ancestors(&resolved, uid, hops - 1)?;
                    let meta = std::fs::symlink_metadata(&current).ok()?;
                    parent_root_locked = meta.uid() == 0 && (meta.mode() & 0o022 == 0);
                    continue;
                }
            }
        }
        let _ = (parent_root_locked, hops);
        parent_root_locked = trusted_ancestor(&current, uid)?;
    }
    Some(current)
}

/// The parent selects a trusted directory or fresh per-mount scratch.
/// No guest input or default Wasmtime cache paths participate.
fn mount_cache(path: &Path) -> Option<Cache> {
    if !path.is_absolute()
        || !path
            .components()
            .all(|component| matches!(component, Component::RootDir | Component::Normal(_)))
    {
        return None;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = rustix::process::geteuid().as_raw();
        let parent = path.parent()?;
        let file_name = path.file_name()?;
        let resolved = check_ancestors(parent, uid, 4)?.join(file_name);
        let metadata = std::fs::symlink_metadata(&resolved).ok()?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
        {
            return None;
        }
        check_tree(&resolved, uid, 4, &mut 256)?;
        let mut config = CacheConfig::new();
        config
            .with_directory(&resolved)
            .with_baseline_compression_level(1)
            .with_optimized_compression_level(1)
            .with_cleanup_interval(std::time::Duration::from_secs(60))
            .with_file_count_soft_limit(32)
            .with_files_total_size_soft_limit(64 * 1024 * 1024);
        Cache::new(config).ok()
    }
}

/// Restrict newly created cache files inside the isolated worker process to the
/// owner (`0o077`), preventing `umask 0002` from invalidating warm cache reads.
pub fn restrict_worker_umask() {
    #[cfg(unix)]
    {
        rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    }
}

/// Called by the sibling executable before processing any input. A missing
/// or unavailable scratch directory only costs a fresh compilation.
pub fn init_worker(private_mount_dir: Option<&Path>) -> wasmtime::Result<&'static Engine> {
    WORKER
        .get_or_init(|| {
            super::engine_with_ticker(worker_config(private_mount_dir.and_then(mount_cache)))
        })
        .as_ref()
        .map_err(|message| wasmtime::Error::msg(message.clone()))
}

/// The request worker compiles native code on one background thread. Keep
/// parallel compilation for synchronous package validation and installation.
pub fn init_request_worker(directory: Option<&Path>) -> wasmtime::Result<bool> {
    let cache = directory.and_then(mount_cache);
    let empty = cache.as_ref().is_none_or(|cache| {
        std::fs::read_dir(cache.directory()).is_ok_and(|mut entries| entries.next().is_none())
    });
    WORKER
        .get_or_init(|| {
            let mut config = worker_config(cache);
            config.parallel_compilation(false);
            super::engine_with_ticker(config)
        })
        .as_ref()
        .map_err(|message| wasmtime::Error::msg(message.clone()))?;
    Ok(empty)
}

pub(crate) fn worker_engine() -> wasmtime::Result<&'static Engine> {
    init_worker(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::Module;

    fn scratch() -> tempfile::TempDir {
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        builder.tempdir().unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn two_engines_share_only_identical_code_in_the_same_private_cache() {
        let one = scratch();
        let two = scratch();
        let compile = |dir: &Path, value: u32| {
            let cache = mount_cache(dir).expect("valid private cache");
            let engine = Engine::new(&worker_config(Some(cache.clone()))).unwrap();
            let code =
                wat::parse_str(format!("(module (func (result i32) i32.const {value}))")).unwrap();
            let _module = Module::from_binary(&engine, &code).unwrap();
            (cache.cache_hits(), cache.cache_misses())
        };
        assert_eq!(compile(one.path(), 1), (0, 1));
        assert_eq!(compile(one.path(), 1), (1, 0));
        assert_eq!(compile(one.path(), 2), (0, 1));
        assert_eq!(compile(two.path(), 1), (0, 1));
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_disables_disk_cache_fail_closed() {
        let dir = scratch();
        assert!(mount_cache(dir.path()).is_none());
        assert!(Engine::new(&worker_config(None)).is_ok());
    }

    #[test]
    fn worker_and_shared_engines_share_process_trap_handler_config() {
        let _shared = crate::ptc::shared_engine().expect("shared engine");
        assert!(Engine::new(&worker_config(None)).is_ok());
    }

    #[test]
    fn absent_or_relative_cache_does_not_enable_default_lookup() {
        assert!(mount_cache(Path::new(".")).is_none());
        let dir = scratch();
        assert!(mount_cache(&dir.path().join("missing")).is_none());
        assert!(
            mount_cache(&dir.path().join("..").join(dir.path().file_name().unwrap())).is_none()
        );
        assert!(Engine::new(&worker_config(None)).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn shared_or_redirected_directories_are_never_read_as_native_code() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = scratch();
        let other = scratch();
        let link = other.path().join("link");
        symlink(dir.path(), &link).unwrap();
        assert!(mount_cache(&link).is_none());
        assert!(mount_cache(other.path()).is_none());

        // A private child under a symlinked ancestor must also be rejected.
        let nested = dir.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        std::fs::set_permissions(&nested, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(mount_cache(&link.join("nested")).is_none());

        // A private child under a non-sticky world-writable ancestor must be rejected.
        let writable_parent = scratch();
        let private_leaf = writable_parent.path().join("leaf");
        std::fs::create_dir(&private_leaf).unwrap();
        std::fs::set_permissions(&private_leaf, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::set_permissions(
            writable_parent.path(),
            std::fs::Permissions::from_mode(0o777),
        )
        .unwrap();
        assert!(mount_cache(&private_leaf).is_none());

        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
        assert!(mount_cache(dir.path()).is_none());
    }
}
