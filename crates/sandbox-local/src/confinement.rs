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

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfinementBackend {
    LinuxBubblewrap,
    LinuxLandlock,
    MacOsSeatbelt,
    ProcessGroupOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxPolicy {
    pub workspace_root: PathBuf,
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
    /// When true, refuse execution if no OS filesystem confinement backend is available.
    #[serde(default)]
    pub require_os_confinement: bool,
}

fn default_timeout_ms() -> u64 {
    30_000
}

fn default_max_output_bytes() -> usize {
    256 * 1024
}

impl SandboxPolicy {
    pub fn for_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            writable_paths: Vec::new(),
            allow_network: false,
            timeout_ms: default_timeout_ms(),
            max_output_bytes: default_max_output_bytes(),
            env_allowlist: Vec::new(),
            extra_env: BTreeMap::new(),
            require_os_confinement: false,
        }
    }

    pub fn all_writable_paths(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.workspace_root.clone()];
        paths.extend(self.writable_paths.iter().cloned());
        paths
    }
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
        "--tmpfs".to_string(),
        "/tmp".to_string(),
        "--unshare-pid".to_string(),
        "--die-with-parent".to_string(),
        "--new-session".to_string(),
    ];
    if !policy.allow_network {
        cmd.push("--unshare-net".to_string());
    }
    for writable in policy.all_writable_paths() {
        let s = writable.to_string_lossy().to_string();
        cmd.push("--bind".to_string());
        cmd.push(s.clone());
        cmd.push(s);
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

    #[repr(C, packed)]
    struct PathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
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

    /// Enforce Landlock in the current (child) process: allow read-only access
    /// across `/`, and read-write access strictly under `writable_paths` plus `/dev/null`.
    pub fn enforce_child_landlock(writable_paths: &[std::path::PathBuf]) -> std::io::Result<()> {
        let attr = RulesetAttr {
            handled_access_fs: ALL_FS_V1,
        };
        let ruleset_fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                &attr as *const RulesetAttr,
                std::mem::size_of::<RulesetAttr>(),
                0u32,
            )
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

        // Allow read/execute across root filesystem, write strictly inside workspace + /dev/null.
        add_path(Path::new("/"), READ_ONLY_FS)?;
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

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(args.contains(&"--unshare-net".to_string()));
        assert!(args.contains(&"--unshare-pid".to_string()));
        assert!(args.contains(&"/tmp/ws".to_string()));
    }

    #[test]
    fn macos_seatbelt_denies_default_and_allows_only_workspace_writes() {
        let policy = SandboxPolicy::for_workspace("/Users/dev/project");
        let sbpl = build_macos_seatbelt_profile(&policy);
        assert!(sbpl.contains("(deny default)"));
        assert!(sbpl.contains("(deny network*)"));
        assert!(sbpl.contains("(allow file-write* (subpath \"/Users/dev/project\"))"));
    }
}
