//! A tracked run owns its OS lock before it publishes a running row. A
//! second process or a hot activation can probe without guessing a timeout.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs::File,
    path::{Path, PathBuf},
    sync::LazyLock,
};

static MEMORY: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

struct MemoryOwner(String);
impl Drop for MemoryOwner {
    fn drop(&mut self) {
        if let Ok(mut ids) = MEMORY.lock() {
            ids.remove(&self.0);
        }
    }
}

struct Owner {
    path: PathBuf,
    _file: File,
}

impl Drop for Owner {
    fn drop(&mut self) {
        // Unlink only after the last transaction, before releasing the lock.
        let _ = std::fs::remove_file(&self.path);
    }
}

fn unavailable() -> CoreError {
    CoreError::Storage("workflow owner unavailable".into())
}

#[cfg(unix)]
fn open_file(path: &Path) -> CoreResult<File> {
    use rustix::fs::{open, Mode, OFlags};
    let flags =
        OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::RDWR | OFlags::CREATE | OFlags::CLOEXEC;
    let file = File::from(open(path, flags, Mode::RUSR | Mode::WUSR).map_err(|_| unavailable())?);
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata().map_err(|_| unavailable())?;
    if !meta.is_file() || meta.nlink() != 1 || meta.mode() & 0o077 != 0 {
        return Err(unavailable());
    }
    Ok(file)
}

#[cfg(not(unix))]
fn open_file(path: &Path) -> CoreResult<File> {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(|_| unavailable())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(unavailable());
    }
    Ok(file)
}

impl SqliteStateStore {
    pub fn running_workflow_ids(&self) -> CoreResult<Vec<String>> {
        self.db.read_sync(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT run_id FROM workflow_runs WHERE status='running' AND (
                        json_type(steps_json, '$.checkpoint')='object'
                        OR (json_type(steps_json)='array' AND EXISTS (
                            SELECT 1 FROM json_each(steps_json) AS step
                            WHERE CASE WHEN step.type='object' THEN
                              step.value->>'kind'='agent_prompt' AND step.value->>'status'='resumable'
                            END
                        ))
                    )",
                )
                .map_err(storage)?;
            let rows = stmt.query_map([], |row| row.get(0)).map_err(storage)?;
            rows.collect::<Result<_, _>>().map_err(storage)
        })
    }

    pub fn claim_workflow_run(&self, id: &str) -> CoreResult<Option<Box<dyn Send + Sync>>> {
        let db = self
            .db
            .read_sync(|conn| Ok(conn.path().filter(|s| !s.is_empty()).map(PathBuf::from)))?;
        let Some(db) = db else {
            return Ok(MEMORY
                .lock()
                .map_err(|_| unavailable())?
                .insert(id.to_owned())
                .then(|| Box::new(MemoryOwner(id.to_owned())) as Box<dyn Send + Sync>));
        };
        let path = db.with_file_name(format!(
            ".workflow-{:x}.lock",
            Sha256::digest(id.as_bytes())
        ));
        let file = open_file(&path)?;
        if let Err(err) = fs2::FileExt::try_lock_exclusive(&file) {
            return if err.raw_os_error() == fs2::lock_contended_error().raw_os_error() {
                Ok(None)
            } else {
                Err(unavailable())
            };
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let meta = file.metadata().map_err(|_| unavailable())?;
            // The previous owner may have unlinked the inode while we opened it.
            if !std::fs::symlink_metadata(&path)
                .is_ok_and(|m| m.ino() == meta.ino() && m.dev() == meta.dev())
            {
                return Ok(None);
            }
        }
        Ok(Some(Box::new(Owner { path, _file: file })))
    }
}
