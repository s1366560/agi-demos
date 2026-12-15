//! Wasm32-clean Execution World subprocess port (`SubprocessPort`),
//! 3-tier `SandboxMode`, `SandboxDenialClass`, and unified `HARDENED_GIT_ARGS`.

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::loop_driver::LoopCancellation;
use crate::ports::CoreResult;

/// Hardened leading `git` flags neutralizing arbitrary hook execution and
/// `.gitattributes` clean/smudge/process LFS filters on untrusted repositories.
pub const HARDENED_GIT_ARGS: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "filter.lfs.clean=",
    "-c",
    "filter.lfs.smudge=",
    "-c",
    "filter.lfs.process=",
];

/// Prepend [`HARDENED_GIT_ARGS`] before `subcommand_args`.
pub fn hardened_git_args<I, S>(subcommand_args: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let mut out: Vec<String> = HARDENED_GIT_ARGS.iter().map(|s| (*s).to_string()).collect();
    out.extend(subcommand_args.into_iter().map(Into::into));
    out
}

/// Three-tier filesystem effect mode for confined subprocess execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxMode {
    /// Read-only filesystem view; only required sinks such as `/dev/null` are writable.
    /// Workspace root and extra writable paths are omitted from all backend write rules.
    ReadOnly,
    /// Default confined mode: writes restricted strictly to `workspace_root` + extra roots.
    #[default]
    WorkspaceWrite,
    /// Explicit opt-out bypassing OS filesystem confinement (still enforces env scrub,
    /// workspace cwd validation, timeout, cancellation, and process-group cleanup).
    DangerFullAccess,
}

impl SandboxMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "read_only" | "read-only" | "readonly" => Some(Self::ReadOnly),
            "workspace_write" | "workspace-write" | "workspacewrite" => Some(Self::WorkspaceWrite),
            "danger_full_access" | "danger-full-access" | "dangerfullaccess" => {
                Some(Self::DangerFullAccess)
            }
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::WorkspaceWrite => "workspace_write",
            Self::DangerFullAccess => "danger_full_access",
        }
    }
}

/// Classification distinguishing OS confinement policy denials from sandbox runner failures.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SandboxDenialClass {
    /// OS confinement actively blocked a forbidden operation (e.g. `EROFS` under
    /// `bwrap`, `EACCES` under Linux Landlock, `EPERM` under macOS Seatbelt).
    PolicyDenied {
        backend: String,
        matched_signature: String,
    },
    /// The sandbox runner itself failed before executing the wrapped command
    /// (e.g. `bwrap: ...`, `sandbox-exec: ...`, or Landlock setup failure).
    RunnerFailed { backend: String, detail: String },
}

/// Runtime-neutral confined subprocess execution request.
#[derive(Debug, Clone)]
pub struct SubprocessRequest {
    pub program: String,
    pub args: Vec<String>,
    pub workspace_root: String,
    pub cwd: Option<String>,
    pub writable_paths: Vec<String>,
    pub env_allowlist: Vec<String>,
    pub extra_env: BTreeMap<String, String>,
    pub mode: SandboxMode,
    pub allow_network: bool,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub cancel: Option<LoopCancellation>,
}

impl SubprocessRequest {
    pub fn new(
        program: impl Into<String>,
        args: Vec<String>,
        workspace_root: impl Into<String>,
    ) -> Self {
        Self {
            program: program.into(),
            args,
            workspace_root: workspace_root.into(),
            cwd: None,
            writable_paths: Vec::new(),
            env_allowlist: Vec::new(),
            extra_env: BTreeMap::new(),
            mode: SandboxMode::WorkspaceWrite,
            allow_network: false,
            timeout_ms: 30_000,
            max_output_bytes: 256 * 1024,
            cancel: None,
        }
    }

    pub fn with_cwd(mut self, cwd: impl Into<String>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn with_writable_paths(mut self, paths: Vec<String>) -> Self {
        self.writable_paths = paths;
        self
    }

    pub fn with_env_allowlist(mut self, keys: Vec<String>) -> Self {
        self.env_allowlist = keys;
        self
    }

    pub fn with_extra_env(mut self, extra_env: BTreeMap<String, String>) -> Self {
        self.extra_env = extra_env;
        self
    }

    pub fn with_mode(mut self, mode: SandboxMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_allow_network(mut self, allow_network: bool) -> Self {
        self.allow_network = allow_network;
        self
    }

    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_max_output_bytes(mut self, max_output_bytes: usize) -> Self {
        self.max_output_bytes = max_output_bytes;
        self
    }

    pub fn with_cancel(mut self, cancel: Option<LoopCancellation>) -> Self {
        self.cancel = cancel;
        self
    }
}

/// Bounded outcome of a confined subprocess invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubprocessOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<SandboxDenialClass>,
}

/// Hexagonal port for executing confined subprocesses (local OS sandbox or Docker).
#[async_trait]
pub trait SubprocessPort: Send + Sync {
    async fn run(&self, req: SubprocessRequest) -> CoreResult<SubprocessOutput>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_mode_parse_and_as_str_roundtrip() {
        assert_eq!(SandboxMode::parse("read_only"), Some(SandboxMode::ReadOnly));
        assert_eq!(SandboxMode::parse("read-only"), Some(SandboxMode::ReadOnly));
        assert_eq!(SandboxMode::parse("readonly"), Some(SandboxMode::ReadOnly));
        assert_eq!(
            SandboxMode::parse("workspace_write"),
            Some(SandboxMode::WorkspaceWrite)
        );
        assert_eq!(
            SandboxMode::parse("workspace-write"),
            Some(SandboxMode::WorkspaceWrite)
        );
        assert_eq!(
            SandboxMode::parse("danger_full_access"),
            Some(SandboxMode::DangerFullAccess)
        );
        assert_eq!(
            SandboxMode::parse("danger-full-access"),
            Some(SandboxMode::DangerFullAccess)
        );
        assert_eq!(SandboxMode::parse("invalid"), None);
        assert_eq!(SandboxMode::ReadOnly.as_str(), "read_only");
        assert_eq!(SandboxMode::WorkspaceWrite.as_str(), "workspace_write");
        assert_eq!(SandboxMode::DangerFullAccess.as_str(), "danger_full_access");
    }

    #[test]
    fn hardened_git_args_prepends_hook_and_lfs_disables() {
        assert!(HARDENED_GIT_ARGS.contains(&"core.hooksPath=/dev/null"));
        assert!(HARDENED_GIT_ARGS.contains(&"filter.lfs.clean="));
        assert!(HARDENED_GIT_ARGS.contains(&"filter.lfs.smudge="));
        assert!(HARDENED_GIT_ARGS.contains(&"filter.lfs.process="));

        let args = hardened_git_args(["worktree", "list"]);
        assert_eq!(args.len(), HARDENED_GIT_ARGS.len() + 2);
        assert_eq!(args[args.len() - 2], "worktree");
        assert_eq!(args[args.len() - 1], "list");
    }

    #[test]
    fn sandbox_denial_class_json_roundtrip() {
        let denied = SandboxDenialClass::PolicyDenied {
            backend: "linux_bubblewrap".into(),
            matched_signature: "read-only file system".into(),
        };
        let raw = serde_json::to_string(&denied).unwrap();
        let parsed: SandboxDenialClass = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed, denied);

        let failed = SandboxDenialClass::RunnerFailed {
            backend: "macos_seatbelt".into(),
            detail: "sandbox-exec: profile parse error".into(),
        };
        let raw_f = serde_json::to_string(&failed).unwrap();
        let parsed_f: SandboxDenialClass = serde_json::from_str(&raw_f).unwrap();
        assert_eq!(parsed_f, failed);
    }
}
