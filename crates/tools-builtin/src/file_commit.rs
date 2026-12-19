//! Only the native atomic writer can take this task-local, single-use sender.
//! A plugin cannot submit a receipt through the tool response or host API.
use agistack_core::agent::loop_driver::{EffectCapture, EffectReporter, EffectWork};
use agistack_core::ports::{CoreResult, ToolResult};
use agistack_core::tool_permission::permission_input_digest;
use async_trait::async_trait;
use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
};

pub struct FileCommitObserver;
pub(crate) type Slot = Arc<Mutex<Option<EffectReporter>>>;
tokio::task_local! {static COMMIT:Slot;}

#[async_trait]
impl EffectCapture for FileCommitObserver {
    async fn observe(
        &self,
        reporter: EffectReporter,
        work: EffectWork<'_>,
    ) -> CoreResult<ToolResult> {
        COMMIT
            .scope(Arc::new(Mutex::new(Some(reporter))), work)
            .await
    }
}

pub(crate) fn current() -> Option<Slot> {
    COMMIT.try_with(Arc::clone).ok()
}

/// Called inside the blocking writer while the target stripe is held. The
/// pre-rename inode survives the atomic rename and distinguishes replacements
/// with identical bytes. A closed receipt channel never authorizes a commit.
pub(crate) fn prepared(
    slot: Slot,
    file: &fs::File,
    tmp: &Path,
    dest: &Path,
    content: &[u8],
) -> Option<()> {
    let reporter = slot.lock().ok()?.take()?;
    let meta = file.metadata().ok()?;
    let identity = crate::local_fs::extract_file_meta_tuple(&meta);
    let (dev, ino, secs, nanos) = identity;
    if ino == 0 {
        return None;
    }
    let version =
        agistack_core::fs_port::compute_fs_version_from_bytes(dev, ino, secs, nanos, content);
    let target = permission_input_digest(&serde_json::to_string(dest.to_str()?).ok()?).ok()?;
    let receipt =
        serde_json::json!({"kind":"atomic-rename.v1","version":version.as_str(),"target":target});
    // No filesystem mutation may depend indefinitely on saturated journal
    // workers. Dropping the receiver also invalidates any late acknowledgement.
    let original = target_identity(dest).ok()?;
    let granted = tokio::runtime::Handle::current().block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(30),
            reporter.prepare(receipt),
        )
        .await
        .unwrap_or(false)
    });
    let current = fs::symlink_metadata(tmp).ok()?;
    (granted
        && fs::canonicalize(dest.parent()?).ok()? == dest.parent()?
        && target_identity(dest).ok()? == original
        && change_time(&meta) == change_time(&current)
        && current.is_file()
        && current.len() == meta.len()
        && crate::local_fs::extract_file_meta_tuple(&current) == identity)
        .then_some(())
}

/// Notice even same-length edits followed by an mtime restoration on Unix.
fn change_time(meta: &fs::Metadata) -> (i64, i64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.ctime(), meta.ctime_nsec())
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        (0, 0)
    }
}

#[derive(PartialEq, Eq)]
struct TargetIdentity {
    identity: (u64, u64, u64, u32),
    changed: (i64, i64),
    len: u64,
}
fn target_identity(path: &Path) -> std::io::Result<Option<TargetIdentity>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(TargetIdentity {
            identity: crate::local_fs::extract_file_meta_tuple(&meta),
            changed: change_time(&meta),
            len: meta.len(),
        })),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
