//! Single-writer ownership of persistent data-directory state across all profiles.

use crate::cli::HostProfile;
use std::{fs::File, io, path::Path};

pub(super) const DATA_DIR_LOCK_FILE: &str = ".agistack-data.lock";

/// Hold the returned handle until the last local store is closed. Never
/// unlink the file: concurrent openers must always lock the same inode.
pub(super) fn acquire(profile: HostProfile, data_dir: &Path) -> io::Result<File> {
    let path = data_dir.join(DATA_DIR_LOCK_FILE);
    let profile_name = profile.as_str();
    lock_file(&path).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            io::Error::new(
                e.kind(),
                format!(
                    "another agistack-host process already holds the lock ({DATA_DIR_LOCK_FILE}) for data directory '{}' (requested --profile {profile_name}). Stop it or select a different --data-dir",
                    data_dir.display()
                ),
            )
        } else {
            io::Error::new(
                e.kind(),
                format!(
                    "cannot lock data directory '{}' ({DATA_DIR_LOCK_FILE}) for --profile {profile_name}: {e}",
                    data_dir.display()
                ),
            )
        }
    })
}

#[cfg(unix)]
fn lock_file(path: &Path) -> io::Result<File> {
    use rustix::fs::{flock, open, FlockOperation, Mode, OFlags};

    let flags =
        OFlags::CREATE | OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
    let file = File::from(open(path, flags, Mode::RUSR | Mode::WUSR)?);
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular lock file"));
    }
    flock(&file, FlockOperation::NonBlockingLockExclusive)?;
    Ok(file)
}

#[cfg(windows)]
fn lock_file(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const ERROR_SHARING_VIOLATION: i32 = 32;
    File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(ERROR_SHARING_VIOLATION) => io::ErrorKind::WouldBlock.into(),
            _ => e,
        })
}

#[cfg(not(any(unix, windows)))]
fn lock_file(_: &Path) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn ownership_is_exclusive_across_all_profiles_per_data_dir() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let _desktop = acquire(HostProfile::Desktop, first.path()).unwrap();
        let _other = acquire(HostProfile::Cloud, second.path()).unwrap();
        for profile in [
            HostProfile::Cloud,
            HostProfile::Desktop,
            HostProfile::Headless,
            HostProfile::Acp,
        ] {
            let err = acquire(profile, first.path()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            let msg = err.to_string();
            assert!(msg.contains(DATA_DIR_LOCK_FILE), "msg={msg}");
            assert!(msg.contains(profile.as_str()), "msg={msg}");
        }
    }

    #[test]
    fn headless_and_acp_acquire_and_release_unified_lock() {
        let data = tempdir().unwrap();
        let headless = acquire(HostProfile::Headless, data.path()).unwrap();
        for profile in [HostProfile::Desktop, HostProfile::Cloud, HostProfile::Acp] {
            let err = acquire(profile, data.path()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        }
        drop(headless);

        let acp = acquire(HostProfile::Acp, data.path()).unwrap();
        for profile in [
            HostProfile::Desktop,
            HostProfile::Cloud,
            HostProfile::Headless,
        ] {
            let err = acquire(profile, data.path()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
        }
        drop(acp);

        assert!(acquire(HostProfile::Desktop, data.path()).is_ok());
    }

    #[test]
    fn leftover_file_does_not_prevent_restart() {
        let data = tempdir().unwrap();
        let guard = acquire(HostProfile::Cloud, data.path()).unwrap();
        drop(guard);
        assert!(data.path().join(DATA_DIR_LOCK_FILE).is_file());
        assert_eq!(data.path().read_dir().unwrap().count(), 1);
        assert!(acquire(HostProfile::Desktop, data.path()).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_not_a_lock_file() {
        let data = tempdir().unwrap();
        let outside = data.path().join("unrelated");
        std::os::unix::fs::symlink(&outside, data.path().join(DATA_DIR_LOCK_FILE)).unwrap();
        assert!(acquire(HostProfile::Cloud, data.path()).is_err());
        assert!(!outside.exists());
    }
}
