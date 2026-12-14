//! Wasm32-clean Execution World filesystem port (`FileSystemPort`), opaque
//! target/version tokens, guarded write intents, and typed `FsError` taxonomy.

pub mod workspace;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::ports::CoreError;

/// Opaque resolved filesystem target. Consumers MUST NOT parse `target_key`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FsTarget {
    /// Backend-canonical identity (local adapter uses canonical realpath / normalized path).
    pub target_key: String,
    /// User/model-facing display path.
    pub display_path: String,
}

/// Opaque freshness token produced by `stat`/`read`/`write_atomic`/`edit`/`patch`
/// and checked by guarded CAS mutations.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FsVersion(pub String);

impl FsVersion {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One authoritative observation of a target within a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FsObservation {
    Present { version: FsVersion },
    Absent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsEntryKind {
    File,
    Directory,
    Symlink,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsInfo {
    pub target: FsTarget,
    pub kind: FsEntryKind,
    pub byte_len: u64,
    pub version: FsVersion,
}

/// Guarded mutation intent passed to [`FileSystemPort::write_atomic`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FsWriteIntent {
    #[default]
    Unconditional,
    CreateIfAbsent,
    ReplaceIfVersion {
        version: FsVersion,
    },
}

impl FsWriteIntent {
    /// Compare an authorized on-disk target to the version seen by this task.
    /// The adapter repeats the CAS inside its writer lock at mutation time.
    pub fn validate(
        tool: &str,
        path: &str,
        observed: Option<&FsObservation>,
        current: Option<&FsInfo>,
    ) -> FsResult<()> {
        match (tool, observed, current) {
            ("edit" | "patch", None, _) | ("write", None, Some(_)) => Err(FsError::NotObserved {
                path: path.into(),
                message: format!("read '{path}' before {tool}"),
            }),
            ("edit" | "patch", Some(FsObservation::Absent), _) => Err(FsError::NotFound {
                path: path.into(),
                message: format!("'{path}' was observed absent"),
            }),
            ("write", Some(FsObservation::Absent), Some(_)) => Err(FsError::StaleVersion {
                path: path.into(),
                message: format!("'{path}' was created since the previous check"),
            }),
            ("write" | "edit" | "patch", Some(FsObservation::Present { version }), info)
                if info.is_none_or(|file| file.version != *version) =>
            {
                Err(FsError::StaleVersion {
                    path: path.into(),
                    message: format!("'{path}' changed since last read. Re-read before {tool}"),
                })
            }
            _ => Ok(()),
        }
    }

    /// Never widen a missing observation into permission to replace a file.
    pub fn guarded(tool: &str, observed: Option<FsObservation>) -> Option<Self> {
        matches!(tool, "write" | "edit" | "patch").then(|| match observed {
            Some(FsObservation::Present { version }) => Self::ReplaceIfVersion { version },
            _ => Self::CreateIfAbsent,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FsError {
    #[error("FS_NOT_OBSERVED: {message}")]
    NotObserved { path: String, message: String },
    #[error("FS_STALE_VERSION: {message}")]
    StaleVersion { path: String, message: String },
    #[error("FS_NOT_FOUND: {message}")]
    NotFound { path: String, message: String },
    #[error("FS_ALREADY_EXISTS: {message}")]
    AlreadyExists { path: String, message: String },
    #[error("FS_PERMISSION_DENIED: {message}")]
    PermissionDenied { path: String, message: String },
    #[error("FS_PATH_ESCAPE: {message}")]
    PathEscape { path: String, message: String },
    #[error("FS_EDIT_NOT_FOUND: {message}")]
    EditNotFound { path: String, message: String },
    #[error("FS_AMBIGUOUS_EDIT: {message}")]
    AmbiguousEdit { path: String, message: String },
    #[error("FS_PATCH_MISMATCH: {message}")]
    PatchMismatch { path: String, message: String },
    #[error("FS_IO_ERROR: {message}")]
    Io { path: String, message: String },
}

impl FsError {
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NotObserved { .. } => "FS_NOT_OBSERVED",
            Self::StaleVersion { .. } => "FS_STALE_VERSION",
            Self::NotFound { .. } => "FS_NOT_FOUND",
            Self::AlreadyExists { .. } => "FS_ALREADY_EXISTS",
            Self::PermissionDenied { .. } => "FS_PERMISSION_DENIED",
            Self::PathEscape { .. } => "FS_PATH_ESCAPE",
            Self::EditNotFound { .. } => "FS_EDIT_NOT_FOUND",
            Self::AmbiguousEdit { .. } => "FS_AMBIGUOUS_EDIT",
            Self::PatchMismatch { .. } => "FS_PATCH_MISMATCH",
            Self::Io { .. } => "FS_IO_ERROR",
        }
    }
}

impl From<FsError> for CoreError {
    fn from(err: FsError) -> Self {
        CoreError::Tool(err.to_string())
    }
}

pub type FsResult<T> = Result<T, FsError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsWriteOutcome {
    pub target: FsTarget,
    pub created: bool,
    pub bytes_written: usize,
    pub lines_written: usize,
    pub version: FsVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEditRequest {
    pub old_text: String,
    pub new_text: String,
    pub replace_all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEditOutcome {
    pub target: FsTarget,
    pub replacements: usize,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub version: FsVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsPatchOutcome {
    pub target: FsTarget,
    pub added_lines: usize,
    pub removed_lines: usize,
    pub total_lines: usize,
    pub version: FsVersion,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsDirEntry {
    pub path: String,
    pub is_dir: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsGrepHit {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// Streaming SHA-256 + metadata version hasher shared by `LocalFileSystemAdapter`
/// (`crates/tools-builtin`) and `FsObservationPolicy` (`crates/harness`) with zero
/// format drift and zero extra `sha2` Cargo dependencies in downstream crates.
#[derive(Default)]
pub struct FsVersionHasher {
    hasher: Sha256,
    hashed_bytes: u64,
}

impl FsVersionHasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, chunk: &[u8]) {
        self.hasher.update(chunk);
        self.hashed_bytes = self.hashed_bytes.saturating_add(chunk.len() as u64);
    }

    pub fn finish(
        self,
        dev: u64,
        ino: u64,
        byte_len: u64,
        mtime_secs: u64,
        mtime_nanos: u32,
    ) -> FsVersion {
        let digest = self.hasher.finalize();
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        FsVersion::new(format!(
            "v1:{dev}:{ino}:{byte_len}:{mtime_secs}.{mtime_nanos}:{hex}"
        ))
    }
}

pub fn compute_fs_version_from_bytes(
    dev: u64,
    ino: u64,
    mtime_secs: u64,
    mtime_nanos: u32,
    bytes: &[u8],
) -> FsVersion {
    let mut h = FsVersionHasher::new();
    h.update(bytes);
    h.finish(dev, ino, bytes.len() as u64, mtime_secs, mtime_nanos)
}

pub fn format_dir_fs_version(dev: u64, ino: u64, mtime_secs: u64, mtime_nanos: u32) -> FsVersion {
    FsVersion::new(format!("v1:dir:{dev}:{ino}:{mtime_secs}.{mtime_nanos}"))
}

#[async_trait]
pub trait FileSystemPort: Send + Sync {
    async fn resolve(&self, path: &str, cwd: Option<&str>) -> FsResult<FsTarget>;
    async fn stat(&self, target: &FsTarget) -> FsResult<Option<FsInfo>>;
    async fn read(&self, target: &FsTarget) -> FsResult<(Vec<u8>, FsVersion)>;
    async fn write_atomic(
        &self,
        target: &FsTarget,
        bytes: &[u8],
        intent: FsWriteIntent,
    ) -> FsResult<FsWriteOutcome>;
    async fn edit(
        &self,
        target: &FsTarget,
        req: &FsEditRequest,
        expected_version: Option<&FsVersion>,
    ) -> FsResult<FsEditOutcome>;
    async fn patch(
        &self,
        target: &FsTarget,
        unified_diff: &str,
        expected_version: Option<&FsVersion>,
    ) -> FsResult<FsPatchOutcome>;
    async fn list(&self, target: &FsTarget, max_depth: usize) -> FsResult<Vec<FsDirEntry>>;
    async fn glob(&self, pattern: &str, cwd: Option<&str>) -> FsResult<Vec<String>>;
    async fn grep(
        &self,
        pattern: &str,
        target: &FsTarget,
        max_matches: usize,
    ) -> FsResult<Vec<FsGrepHit>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_version_detects_single_byte_same_length_change_with_same_metadata() {
        let v1 = compute_fs_version_from_bytes(7, 42, 1_700_000_000, 123_456, b"aaaa");
        let v2 = compute_fs_version_from_bytes(7, 42, 1_700_000_000, 123_456, b"aaab");
        assert_ne!(v1, v2);
        let mut streaming = FsVersionHasher::new();
        streaming.update(b"aa");
        streaming.update(b"ab");
        let v2_stream = streaming.finish(7, 42, 4, 1_700_000_000, 123_456);
        assert_eq!(v2, v2_stream);
    }

    #[test]
    fn fs_error_and_write_intent_serde_roundtrip() {
        let err = FsError::StaleVersion {
            path: "a.txt".into(),
            message: "changed externally".into(),
        };
        assert_eq!(err.code(), "FS_STALE_VERSION");
        let raw = serde_json::to_string(&err).unwrap();
        let parsed: FsError = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, err);

        let intent = FsWriteIntent::ReplaceIfVersion {
            version: FsVersion::new("v1:1:2:4:0.0:abcd"),
        };
        let raw_i = serde_json::to_string(&intent).unwrap();
        let parsed_i: FsWriteIntent = serde_json::from_str(&raw_i).unwrap();
        assert_eq!(parsed_i, intent);
    }
}
