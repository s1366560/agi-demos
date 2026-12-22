//! OS-native filesystem & network confinement policy builders.
//!
//! - Linux: Bubblewrap (`bwrap`) mount/PID/network namespaces when available,
//!   with Linux Landlock LSM (`landlock_create_ruleset` / `landlock_restrict_self`)
//!   kernel filesystem confinement as zero-dependency fallback.
//! - macOS: Seatbelt (`/usr/bin/sandbox-exec`) SBPL profile restricting writes
//!   strictly to `workspace_root` and explicit `writable_paths`.
//! - Windows: Process isolation with Job Object termination.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use agistack_core::{SandboxDenialClass, SandboxMode};
use serde::{Deserialize, Serialize};

mod seatbelt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfinementBackend {
    LinuxBubblewrap,
    LinuxLandlock,
    MacOsSeatbelt,
    ProcessGroupOnly,
}

impl ConfinementBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxBubblewrap => "linux_bubblewrap",
            Self::LinuxLandlock => "linux_landlock",
            Self::MacOsSeatbelt => "macos_seatbelt",
            Self::ProcessGroupOnly => "process_group_only",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub workspace_root: PathBuf,
    #[serde(default)]
    pub mode: SandboxMode,
    #[serde(default)]
    pub writable_paths: Vec<PathBuf>,
    #[serde(default)]
    pub allow_network: bool,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_max_output_bytes")]
    pub max_output_bytes: usize,
    #[serde(default)]
    pub env_allowlist: Vec<String>,
    #[serde(default)]
    pub extra_env: BTreeMap<String, String>,
    /// When true (the fail-closed default), refuse execution if no OS filesystem
    /// confinement backend is available and `mode != SandboxMode::DangerFullAccess`.
    #[serde(default = "default_true")]
    pub require_os_confinement: bool,
    /// Additional sensitive paths (e.g. `data_dir/credential-vault`, `~/.ssh`) masked
    /// from read access inside OS-confined sandboxes.
    #[serde(default)]
    pub denied_read_paths: Vec<PathBuf>,
}

fn default_true() -> bool {
    true
}

fn default_timeout_ms() -> u64 {
    30_000
}

fn default_max_output_bytes() -> usize {
    256 * 1024
}

fn registered_denied_read_paths() -> &'static std::sync::RwLock<Vec<PathBuf>> {
    static PATHS: std::sync::OnceLock<std::sync::RwLock<Vec<PathBuf>>> = std::sync::OnceLock::new();
    PATHS.get_or_init(|| std::sync::RwLock::new(Vec::new()))
}

/// Register a host-level sensitive path (such as `data_dir/credential-vault`) to be
/// denied read access in all subsequent local OS sandboxes.
pub fn register_default_denied_read_path(path: impl Into<PathBuf>) {
    let path = path.into();
    if let Ok(mut guard) = registered_denied_read_paths().write() {
        if !guard.contains(&path) {
            guard.push(path);
        }
    }
}

/// Sensitive user credential directories shadowed from sandbox read access by default.
pub fn default_sensitive_read_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        let base = PathBuf::from(home);
        for rel in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".kube",
            ".docker",
            ".config/gcloud",
        ] {
            paths.push(base.join(rel));
        }
    }
    if let Ok(data_dir) = std::env::var("AGISTACK_DATA_DIR") {
        let trimmed = data_dir.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed).join("credential-vault"));
        }
    }
    if let Ok(guard) = registered_denied_read_paths().read() {
        for p in guard.iter() {
            if !paths.contains(p) {
                paths.push(p.clone());
            }
        }
    }
    paths
}

impl SandboxPolicy {
    pub fn for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            mode: SandboxMode::WorkspaceWrite,
            writable_paths: Vec::new(),
            allow_network: false,
            timeout_ms: default_timeout_ms(),
            max_output_bytes: default_max_output_bytes(),
            env_allowlist: Vec::new(),
            extra_env: BTreeMap::new(),
            require_os_confinement: true,
            denied_read_paths: Vec::new(),
        }
    }

    pub fn with_mode(mut self, mode: SandboxMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn with_require_os_confinement(mut self, require: bool) -> Self {
        self.require_os_confinement = require;
        self
    }

    pub fn all_writable_paths(&self) -> Vec<PathBuf> {
        match self.mode {
            SandboxMode::ReadOnly => Vec::new(),
            SandboxMode::WorkspaceWrite | SandboxMode::DangerFullAccess => {
                let mut paths = vec![self.workspace_root.clone()];
                paths.extend(self.writable_paths.iter().cloned());
                paths
            }
        }
    }

    /// Deduplicated sensitive paths that must never be readable by confined subprocesses,
    /// skipping any path that overlaps with `workspace_root` or `writable_paths`.
    pub fn effective_denied_read_paths(&self) -> Vec<PathBuf> {
        let mut allowed = vec![self.workspace_root.clone()];
        allowed.extend(self.writable_paths.iter().cloned());
        let mut out = Vec::new();
        for candidate in default_sensitive_read_paths()
            .into_iter()
            .chain(self.denied_read_paths.iter().cloned())
        {
            if allowed.iter().any(|w| overlaps(w, &candidate)) {
                continue;
            }
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
        out
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Construct `bwrap` command-line arguments confining writes to `policy.all_writable_paths()`.
pub fn build_bwrap_args(
    policy: &SandboxPolicy,
    cwd: &Path,
    program: &str,
    args: &[String],
) -> Vec<String> {
    let mut cmd = vec![
        "--ro-bind".to_string(),
        "/".to_string(),
        "/".to_string(),
        "--dev".to_string(),
        "/dev".to_string(),
        "--proc".to_string(),
        "/proc".to_string(),
    ];
    if policy.mode != SandboxMode::ReadOnly {
        cmd.push("--tmpfs".to_string());
        cmd.push("/tmp".to_string());
    }
    // Shadow sensitive user credential directories/files so `--ro-bind / /`
    // cannot expose ~/.ssh, ~/.aws, ~/.gnupg, or credential-vault secrets.
    for denied in policy.effective_denied_read_paths() {
        let Ok(meta) = std::fs::symlink_metadata(&denied) else {
            continue;
        };
        let s = denied.to_string_lossy().to_string();
        if meta.is_dir() && policy.mode != SandboxMode::ReadOnly {
            cmd.push("--tmpfs".to_string());
            cmd.push(s);
        } else if meta.is_file() {
            cmd.push("--ro-bind".to_string());
            cmd.push("/dev/null".to_string());
            cmd.push(s);
        }
    }
    cmd.extend([
        "--unshare-pid".to_string(),
        "--die-with-parent".to_string(),
        "--new-session".to_string(),
    ]);
    if !policy.allow_network {
        cmd.push("--unshare-net".to_string());
    }
    if policy.mode != SandboxMode::ReadOnly {
        for writable in policy.all_writable_paths() {
            let s = writable.to_string_lossy().to_string();
            cmd.push("--bind".to_string());
            cmd.push(s.clone());
            cmd.push(s);
        }
    }
    cmd.push("--chdir".to_string());
    cmd.push(cwd.to_string_lossy().to_string());
    cmd.push("--".to_string());
    cmd.push(program.to_string());
    cmd.extend(args.iter().cloned());
    cmd
}

/// Construct a macOS Seatbelt SBPL profile confining writes to `policy.all_writable_paths()`.
pub fn build_macos_seatbelt_profile(policy: &SandboxPolicy) -> String {
    let mut lines = vec![
        "(version 1)".to_string(),
        "(deny default)".to_string(),
        "(allow process*)".to_string(),
        "(allow sysctl-read)".to_string(),
        "(allow mach-lookup)".to_string(),
        "(allow file-read*)".to_string(),
        "(allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") (literal \"/dev/tty\"))".to_string(),
    ];
    for denied in seatbelt::denied_read_paths(policy) {
        let escaped = denied
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        lines.push(format!("(deny file-read* (subpath \"{escaped}\"))"));
    }
    if policy.allow_network {
        lines.push("(allow network*)".to_string());
    } else {
        lines.push("(deny network*)".to_string());
    }
    for writable in policy.all_writable_paths() {
        let escaped = writable
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        lines.push(format!("(allow file-write* (subpath \"{escaped}\"))"));
    }
    lines.join("\n")
}

/// Probe whether Linux Bubblewrap (`bwrap`) is installed and permitted by the kernel.
/// Cached process-wide via `OnceLock` so tool invocations never block async threads.
#[cfg(target_os = "linux")]
pub fn probe_bwrap_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("bwrap")
            .args(["--ro-bind", "/", "/", "--", "/bin/true"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

#[cfg(not(target_os = "linux"))]
pub fn probe_bwrap_available() -> bool {
    false
}

/// Linux Landlock LSM kernel enforcement applied inside `pre_exec` right before `execve`.
#[cfg(target_os = "linux")]
pub mod linux_landlock {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1 << 0;
    const LANDLOCK_RULE_PATH_BENEATH: u32 = 1;

    // Landlock ABI v1 filesystem access rights.
    const ACCESS_FS_EXECUTE: u64 = 1 << 0;
    const ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
    const ACCESS_FS_READ_FILE: u64 = 1 << 2;
    const ACCESS_FS_READ_DIR: u64 = 1 << 3;
    const ACCESS_FS_REMOVE_DIR: u64 = 1 << 4;
    const ACCESS_FS_REMOVE_FILE: u64 = 1 << 5;
    const ACCESS_FS_MAKE_CHAR: u64 = 1 << 6;
    const ACCESS_FS_MAKE_DIR: u64 = 1 << 7;
    const ACCESS_FS_MAKE_REG: u64 = 1 << 8;
    const ACCESS_FS_MAKE_SOCK: u64 = 1 << 9;
    const ACCESS_FS_MAKE_FIFO: u64 = 1 << 10;
    const ACCESS_FS_MAKE_BLOCK: u64 = 1 << 11;
    const ACCESS_FS_MAKE_SYM: u64 = 1 << 12;

    // Landlock ABI v4 TCP network access rights (`<linux/landlock.h>`).
    pub const LANDLOCK_ACCESS_NET_BIND_TCP: u64 = 1 << 0;
    pub const LANDLOCK_ACCESS_NET_CONNECT_TCP: u64 = 1 << 1;

    const ALL_FS_V1: u64 = ACCESS_FS_EXECUTE
        | ACCESS_FS_WRITE_FILE
        | ACCESS_FS_READ_FILE
        | ACCESS_FS_READ_DIR
        | ACCESS_FS_REMOVE_DIR
        | ACCESS_FS_REMOVE_FILE
        | ACCESS_FS_MAKE_CHAR
        | ACCESS_FS_MAKE_DIR
        | ACCESS_FS_MAKE_REG
        | ACCESS_FS_MAKE_SOCK
        | ACCESS_FS_MAKE_FIFO
        | ACCESS_FS_MAKE_BLOCK
        | ACCESS_FS_MAKE_SYM;

    const READ_ONLY_FS: u64 = ACCESS_FS_EXECUTE | ACCESS_FS_READ_FILE | ACCESS_FS_READ_DIR;

    #[repr(C)]
    struct RulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C)]
    struct RulesetAttrV4 {
        handled_access_fs: u64,
        handled_access_net: u64,
    }

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// Compute the Landlock ABI v4 `handled_access_net` bitmask.
    /// When `abi >= 4` and `!allow_network`, handling bind+connect without adding
    /// any net-port rules denies all TCP egress and listening sockets in the child.
    pub const fn handled_access_net_for_policy(abi: i32, allow_network: bool) -> u64 {
        if abi >= 4 && !allow_network {
            LANDLOCK_ACCESS_NET_BIND_TCP | LANDLOCK_ACCESS_NET_CONNECT_TCP
        } else {
            0
        }
    }

    pub fn probe_landlock_abi() -> Option<i32> {
        let abi = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<RulesetAttr>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if abi >= 1 {
            Some(abi as i32)
        } else {
            None
        }
    }

    const SYSTEM_READ_ONLY_DIRS: &[&str] = &[
        "/usr",
        "/bin",
        "/sbin",
        "/lib",
        "/lib64",
        "/lib32",
        "/etc",
        "/proc",
        "/sys",
        "/dev",
        "/opt",
        "/go",
        "/nix",
        "/run",
        "/var/lib",
        "/var/cache",
    ];

    /// Enforce Landlock in the current (child) process: allow read-only access only
    /// under standard system directories and `read_only_paths` (never `/` or `$HOME`),
    /// read-write strictly under `writable_paths` plus `/dev/null`, and block TCP
    /// egress/bind on ABI >= 4 when `allow_network` is `false`.
    pub fn enforce_child_landlock(
        read_only_paths: &[std::path::PathBuf],
        writable_paths: &[std::path::PathBuf],
        allow_network: bool,
    ) -> std::io::Result<()> {
        let abi = probe_landlock_abi().unwrap_or(1);
        let handled_access_net = handled_access_net_for_policy(abi, allow_network);
        let ruleset_fd = if handled_access_net != 0 {
            let attr = RulesetAttrV4 {
                handled_access_fs: ALL_FS_V1,
                handled_access_net,
            };
            unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &attr as *const RulesetAttrV4,
                    std::mem::size_of::<RulesetAttrV4>(),
                    0u32,
                )
            }
        } else {
            let attr = RulesetAttr {
                handled_access_fs: ALL_FS_V1,
            };
            unsafe {
                libc::syscall(
                    libc::SYS_landlock_create_ruleset,
                    &attr as *const RulesetAttr,
                    std::mem::size_of::<RulesetAttr>(),
                    0u32,
                )
            }
        };
        if ruleset_fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let ruleset_fd = ruleset_fd as i32;

        let add_path = |path: &Path, access: u64| -> std::io::Result<()> {
            let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else {
                return Ok(());
            };
            let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if fd < 0 {
                return Ok(());
            }
            let rule = PathBeneathAttr {
                allowed_access: access,
                parent_fd: fd,
            };
            let rc = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset_fd,
                    LANDLOCK_RULE_PATH_BENEATH,
                    &rule as *const PathBeneathAttr,
                    0u32,
                )
            };
            unsafe {
                libc::close(fd);
            }
            if rc < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        };

        for sys_dir in SYSTEM_READ_ONLY_DIRS {
            add_path(Path::new(sys_dir), READ_ONLY_FS)?;
        }
        for path in read_only_paths {
            add_path(path, READ_ONLY_FS)?;
        }
        add_path(
            Path::new("/dev/null"),
            ACCESS_FS_WRITE_FILE | ACCESS_FS_READ_FILE,
        )?;
        for path in writable_paths {
            add_path(path, ALL_FS_V1)?;
        }

        let no_new_privs = unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
        if no_new_privs < 0 {
            unsafe { libc::close(ruleset_fd) };
            return Err(std::io::Error::last_os_error());
        }

        let restrict_rc =
            unsafe { libc::syscall(libc::SYS_landlock_restrict_self, ruleset_fd, 0u32) };
        unsafe { libc::close(ruleset_fd) };
        if restrict_rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Detect the strongest OS confinement backend available on this host.
pub fn detect_best_backend() -> ConfinementBackend {
    #[cfg(target_os = "linux")]
    {
        if probe_bwrap_available() {
            return ConfinementBackend::LinuxBubblewrap;
        }
        if linux_landlock::probe_landlock_abi().is_some() {
            return ConfinementBackend::LinuxLandlock;
        }
        ConfinementBackend::ProcessGroupOnly
    }
    #[cfg(target_os = "macos")]
    {
        if Path::new("/usr/bin/sandbox-exec").exists() {
            return ConfinementBackend::MacOsSeatbelt;
        }
        ConfinementBackend::ProcessGroupOnly
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        ConfinementBackend::ProcessGroupOnly
    }
}

/// Return true when an OS filesystem confinement backend (`bwrap`, Landlock, or Seatbelt)
/// is available on this host.
pub fn os_confinement_available() -> bool {
    detect_best_backend() != ConfinementBackend::ProcessGroupOnly
}

/// Classify a non-zero sandbox exit into a runner failure vs backend-specific OS policy denial.
/// Runner failure rules are checked strictly before policy denial signatures.
pub fn classify_denial(
    backend: ConfinementBackend,
    exit_code: i32,
    stderr: &str,
) -> Option<SandboxDenialClass> {
    if exit_code == 0 {
        return None;
    }

    // Step 1: Runner failure rules FIRST (never misclassify sandbox bootstrap errors as policy denials).
    match backend {
        ConfinementBackend::LinuxBubblewrap => {
            for line in stderr.lines() {
                if line.to_ascii_lowercase().contains("bwrap: ") {
                    return Some(SandboxDenialClass::RunnerFailed {
                        backend: backend.as_str().into(),
                        detail: line.trim().into(),
                    });
                }
            }
        }
        ConfinementBackend::MacOsSeatbelt => {
            for line in stderr.lines() {
                if line.to_ascii_lowercase().contains("sandbox-exec: ") {
                    return Some(SandboxDenialClass::RunnerFailed {
                        backend: backend.as_str().into(),
                        detail: line.trim().into(),
                    });
                }
            }
        }
        ConfinementBackend::LinuxLandlock => {
            for line in stderr.lines() {
                let lower = line.trim().to_ascii_lowercase();
                if lower == "landlock-run: partial enforcement (older landlock abi)" {
                    continue;
                }
                if (exit_code == 125 && lower.contains("landlock-run: "))
                    || lower.contains("landlock_restrict_self")
                    || lower.contains("landlock_create_ruleset")
                {
                    return Some(SandboxDenialClass::RunnerFailed {
                        backend: backend.as_str().into(),
                        detail: line.trim().into(),
                    });
                }
            }
        }
        ConfinementBackend::ProcessGroupOnly => {}
    }

    // Step 2: Strict per-backend OS denial dialect (never cross-backend union).
    let signatures: &[&str] = match backend {
        ConfinementBackend::LinuxBubblewrap => &["read-only file system", "erofs"],
        ConfinementBackend::LinuxLandlock => &["permission denied", "eacces"],
        ConfinementBackend::MacOsSeatbelt => &["operation not permitted", "eperm"],
        ConfinementBackend::ProcessGroupOnly => &[],
    };
    let lower_stderr = stderr.to_ascii_lowercase();
    for sig in signatures {
        if lower_stderr.contains(sig) {
            return Some(SandboxDenialClass::PolicyDenied {
                backend: backend.as_str().into(),
                matched_signature: (*sig).to_string(),
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_and_serde_are_fail_closed_workspace_write() {
        let policy = SandboxPolicy::for_workspace("/tmp/ws");
        assert!(policy.require_os_confinement);
        assert_eq!(policy.mode, SandboxMode::WorkspaceWrite);

        let from_json: SandboxPolicy =
            serde_json::from_str(r#"{"workspace_root":"/tmp/ws"}"#).unwrap();
        assert!(from_json.require_os_confinement);
        assert_eq!(from_json.mode, SandboxMode::WorkspaceWrite);
    }

    #[test]
    fn bwrap_args_bind_workspace_and_unshare_network_when_disallowed() {
        let policy = SandboxPolicy::for_workspace("/tmp/ws");
        let args = build_bwrap_args(
            &policy,
            Path::new("/tmp/ws"),
            "/bin/sh",
            &["-c".into(), "id".into()],
        );
        assert!(args.contains(&"--ro-bind".to_string()));
        assert!(args.contains(&"--tmpfs".to_string()));
        assert!(args.contains(&"--bind".to_string()));
        assert!(args.contains(&"--unshare-net".to_string()));
        assert!(args.contains(&"--unshare-pid".to_string()));
        assert!(args.contains(&"/tmp/ws".to_string()));
    }

    #[test]
    fn read_only_mode_omits_writable_mounts_and_tmpfs_across_backends() {
        let mut policy = SandboxPolicy::for_workspace("/tmp/ws").with_mode(SandboxMode::ReadOnly);
        policy.writable_paths.push(PathBuf::from("/tmp/extra"));
        assert!(policy.all_writable_paths().is_empty());

        let args = build_bwrap_args(
            &policy,
            Path::new("/tmp/ws"),
            "/bin/sh",
            &["-c".into(), "ls".into()],
        );
        assert!(args.contains(&"--ro-bind".to_string()));
        assert!(!args.contains(&"--bind".to_string()));
        assert!(!args.contains(&"--tmpfs".to_string()));
        assert!(args.contains(&"--chdir".to_string()));

        let sbpl = build_macos_seatbelt_profile(&policy);
        assert!(sbpl.contains("(deny default)"));
        assert!(sbpl.contains("/dev/null"));
        assert!(!sbpl.contains("(allow file-write* (subpath "));
    }

    #[test]
    fn macos_seatbelt_denies_default_and_allows_only_workspace_writes() {
        let policy = SandboxPolicy::for_workspace("/Users/dev/project");
        let sbpl = build_macos_seatbelt_profile(&policy);
        assert!(sbpl.contains("(deny default)"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(sbpl.contains("(allow file-write* (subpath \"/Users/dev/project\"))"));
    }

    #[test]
    fn classify_denial_prioritizes_runner_failure_and_enforces_backend_dialects() {
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxBubblewrap,
                0,
                "Read-only file system"
            ),
            None
        );
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxBubblewrap,
                1,
                "touch: cannot touch '/x': Read-only file system"
            ),
            Some(SandboxDenialClass::PolicyDenied {
                backend: "linux_bubblewrap".into(),
                matched_signature: "read-only file system".into(),
            })
        );
        // Runner failure wins even if stderr also contains a policy denial signature.
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxBubblewrap,
                1,
                "bwrap: execvp failed: Read-only file system"
            ),
            Some(SandboxDenialClass::RunnerFailed {
                backend: "linux_bubblewrap".into(),
                detail: "bwrap: execvp failed: Read-only file system".into(),
            })
        );

        // Landlock matches EACCES / Permission denied, NOT EROFS.
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxLandlock,
                1,
                "sh: cannot create /etc/x: Permission denied"
            ),
            Some(SandboxDenialClass::PolicyDenied {
                backend: "linux_landlock".into(),
                matched_signature: "permission denied".into(),
            })
        );
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxLandlock,
                1,
                "Read-only file system"
            ),
            None
        );
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxLandlock,
                125,
                "landlock-run: partial enforcement (older landlock abi)\nlandlock-run: failed to apply"
            ),
            Some(SandboxDenialClass::RunnerFailed {
                backend: "linux_landlock".into(),
                detail: "landlock-run: failed to apply".into(),
            })
        );
        assert_eq!(
            classify_denial(
                ConfinementBackend::LinuxLandlock,
                1,
                "landlock-run: partial enforcement (older landlock abi)"
            ),
            None
        );

        // Seatbelt matches EPERM / Operation not permitted and runner errors.
        assert_eq!(
            classify_denial(
                ConfinementBackend::MacOsSeatbelt,
                1,
                "touch: /etc/x: Operation not permitted"
            ),
            Some(SandboxDenialClass::PolicyDenied {
                backend: "macos_seatbelt".into(),
                matched_signature: "operation not permitted".into(),
            })
        );
        assert_eq!(
            classify_denial(
                ConfinementBackend::MacOsSeatbelt,
                71,
                "sandbox-exec: line 3: syntax error"
            ),
            Some(SandboxDenialClass::RunnerFailed {
                backend: "macos_seatbelt".into(),
                detail: "sandbox-exec: line 3: syntax error".into(),
            })
        );

        assert_eq!(
            classify_denial(ConfinementBackend::ProcessGroupOnly, 1, "Permission denied"),
            None
        );
    }

    #[test]
    fn sensitive_credential_paths_are_denied_in_seatbelt_and_landlock_v4_blocks_tcp() {
        let mut policy = SandboxPolicy::for_workspace("/Users/dev/project");
        policy
            .denied_read_paths
            .push(PathBuf::from("/var/lib/agistack/credential-vault"));
        let sbpl = build_macos_seatbelt_profile(&policy);
        assert!(sbpl.contains("(deny file-read* (subpath \"/var/lib/agistack/credential-vault\"))"));

        #[cfg(target_os = "linux")]
        {
            assert_eq!(linux_landlock::handled_access_net_for_policy(3, false), 0);
            assert_eq!(linux_landlock::handled_access_net_for_policy(4, true), 0);
            let mask = linux_landlock::handled_access_net_for_policy(4, false);
            assert_ne!(mask & linux_landlock::LANDLOCK_ACCESS_NET_CONNECT_TCP, 0);
            assert_ne!(mask & linux_landlock::LANDLOCK_ACCESS_NET_BIND_TCP, 0);
        }
    }
}
