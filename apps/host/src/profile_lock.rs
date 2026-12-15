//! Single-writer ownership of persistent HTTP profile state.

use crate::cli::HostProfile;
use std::{fs::File, io, path::Path};

/// Hold the returned handle until the last local store is closed. Never
/// unlink the file: concurrent openers must always lock the same inode.
pub(super) fn acquire(profile: HostProfile, data_dir: &Path) -> io::Result<Option<File>> {
    let name = match profile {
        HostProfile::Cloud | HostProfile::Desktop => profile.as_str(),
        HostProfile::Headless | HostProfile::Acp => return Ok(None),
    };
    let path = data_dir.join(format!(".agistack-{name}.lock"));
    lock_file(&path).map(Some).map_err(|e| {
        if e.kind() == io::ErrorKind::WouldBlock {
            io::Error::new(
                e.kind(),
                format!("another agistack-host owns this data directory for --profile {name}. Stop it or select a different --data-dir"),
            )
        } else {
            io::Error::new(e.kind(), format!("cannot lock data directory for --profile {name}: {e}"))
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
    fn ownership_is_scoped_to_directory_and_profile() {
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        let _desktop = acquire(HostProfile::Desktop, first.path())
            .unwrap()
            .unwrap();
        let _cloud = acquire(HostProfile::Cloud, first.path()).unwrap().unwrap();
        let _other = acquire(HostProfile::Cloud, second.path()).unwrap().unwrap();
        for profile in [HostProfile::Cloud, HostProfile::Desktop] {
            let err = acquire(profile, first.path()).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            assert!(err.to_string().contains(profile.as_str()));
        }
    }

    #[test]
    fn leftover_file_does_not_prevent_restart() {
        let data = tempdir().unwrap();
        let guard = acquire(HostProfile::Cloud, data.path()).unwrap().unwrap();
        drop(guard);
        assert_eq!(data.path().read_dir().unwrap().count(), 1);
        assert!(acquire(HostProfile::Cloud, data.path()).unwrap().is_some());
    }

    #[test]
    fn non_http_profiles_skip_locking_and_io() {
        let data = tempdir().unwrap();
        let missing = data.path().join("missing");
        for profile in [HostProfile::Headless, HostProfile::Acp] {
            assert!(acquire(profile, &missing).unwrap().is_none());
        }
        assert!(!missing.exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_is_not_a_lock_file() {
        let data = tempdir().unwrap();
        let outside = data.path().join("unrelated");
        std::os::unix::fs::symlink(&outside, data.path().join(".agistack-cloud.lock")).unwrap();
        assert!(acquire(HostProfile::Cloud, data.path()).is_err());
        assert!(!outside.exists());
    }
}
