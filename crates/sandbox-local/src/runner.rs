//! Cross-platform sandboxed command execution with process-group teardown,
//! bounded stdout/stderr capture, timeout enforcement, and OS confinement.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::confinement::{
    build_bwrap_args, build_macos_seatbelt_profile, detect_best_backend, ConfinementBackend,
    SandboxPolicy,
};
use crate::env::build_scrubbed_env;

#[derive(Debug, Error)]
pub enum SandboxError {
    #[error("required OS confinement is unavailable on this host")]
    ConfinementUnavailable,
    #[error("working directory '{0}' escapes sandbox workspace")]
    CwdOutsideWorkspace(String),
    #[error("command timed out after {0}ms")]
    TimedOut(u64),
    #[error("sandbox spawn/io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub backend: ConfinementBackend,
}

/// Runs commands inside an OS-confined, env-scrubbed, process-group-isolated sandbox.
#[derive(Debug, Clone)]
pub struct LocalSandboxRunner {
    policy: SandboxPolicy,
    backend: ConfinementBackend,
}

impl LocalSandboxRunner {
    pub fn new(policy: SandboxPolicy) -> Result<Self, SandboxError> {
        let backend = detect_best_backend();
        if policy.require_os_confinement && backend == ConfinementBackend::ProcessGroupOnly {
            return Err(SandboxError::ConfinementUnavailable);
        }
        Ok(Self { policy, backend })
    }

    pub fn backend(&self) -> ConfinementBackend {
        self.backend
    }

    pub fn policy(&self) -> &SandboxPolicy {
        &self.policy
    }

    /// Execute `program` with `args` under `cwd` (must stay inside `workspace_root`).
    pub async fn run(
        &self,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
    ) -> Result<SandboxExecOutput, SandboxError> {
        let ws_canon = std::fs::canonicalize(&self.policy.workspace_root)?;
        let mut canonical_writable = vec![ws_canon.clone()];
        for extra in &self.policy.writable_paths {
            if let Ok(c) = std::fs::canonicalize(extra) {
                if !canonical_writable.contains(&c) {
                    canonical_writable.push(c);
                }
            } else if !canonical_writable.contains(extra) {
                canonical_writable.push(extra.clone());
            }
        }

        let effective_cwd = match cwd {
            Some(dir) => {
                let resolved = if dir.is_absolute() {
                    dir.to_path_buf()
                } else {
                    ws_canon.join(dir)
                };
                let canon = std::fs::canonicalize(&resolved)?;
                if !canonical_writable
                    .iter()
                    .any(|root| canon.starts_with(root))
                {
                    return Err(SandboxError::CwdOutsideWorkspace(
                        canon.display().to_string(),
                    ));
                }
                canon
            }
            None => ws_canon.clone(),
        };

        let scrubbed = build_scrubbed_env(
            std::env::vars(),
            &self.policy.env_allowlist,
            &self.policy.extra_env,
        );

        let mut cmd = match self.backend {
            ConfinementBackend::LinuxBubblewrap => {
                let mut bwrap_policy = self.policy.clone();
                bwrap_policy.workspace_root = canonical_writable[0].clone();
                bwrap_policy.writable_paths = canonical_writable[1..].to_vec();
                let bwrap_args = build_bwrap_args(&bwrap_policy, &effective_cwd, program, args);
                let mut c = Command::new("bwrap");
                c.args(bwrap_args);
                c
            }
            ConfinementBackend::MacOsSeatbelt => {
                let mut sbpl_policy = self.policy.clone();
                sbpl_policy.workspace_root = canonical_writable[0].clone();
                sbpl_policy.writable_paths = canonical_writable[1..].to_vec();
                let profile = build_macos_seatbelt_profile(&sbpl_policy);
                let mut c = Command::new("/usr/bin/sandbox-exec");
                c.arg("-p").arg(profile).arg(program).args(args);
                c.current_dir(&effective_cwd);
                c
            }
            ConfinementBackend::LinuxLandlock | ConfinementBackend::ProcessGroupOnly => {
                let mut c = Command::new(program);
                c.args(args);
                c.current_dir(&effective_cwd);
                c
            }
        };

        cmd.env_clear()
            .envs(&scrubbed)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        #[cfg(unix)]
        {
            let use_landlock = self.backend == ConfinementBackend::LinuxLandlock;
            let writable_for_child = canonical_writable.clone();
            // SAFETY: pre_exec runs between fork and exec; only async-signal-safe syscalls
            // (`setpgid`, `prctl`, `open`, `close`, `syscall`) are invoked.
            unsafe {
                cmd.pre_exec(move || {
                    // Place child in its own process group so timeout kills the entire subtree.
                    if libc::setpgid(0, 0) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    #[cfg(target_os = "linux")]
                    if use_landlock {
                        crate::confinement::linux_landlock::enforce_child_landlock(
                            &writable_for_child,
                        )?;
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = (use_landlock, &writable_for_child);
                    Ok(())
                });
            }
        }

        let started = Instant::now();
        let mut child = cmd.spawn()?;
        let child_pid = child.id();
        let max_bytes = self.policy.max_output_bytes.max(1024);

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_task = tokio::spawn(async move { read_bounded(stdout_pipe, max_bytes).await });
        let stderr_task = tokio::spawn(async move { read_bounded(stderr_pipe, max_bytes).await });

        let timeout = Duration::from_millis(self.policy.timeout_ms.max(100));
        let (exit_code, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Ok(status)) => (status.code().unwrap_or(-1), false),
            Ok(Err(err)) => return Err(SandboxError::Io(err)),
            Err(_) => {
                terminate_process_group(child_pid);
                let _ = child.kill().await;
                let _ = child.wait().await;
                (-1, true)
            }
        };

        let (stdout, stdout_truncated) = stdout_task.await.unwrap_or_default();
        let (stderr, stderr_truncated) = stderr_task.await.unwrap_or_default();

        Ok(SandboxExecOutput {
            exit_code,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            duration_ms: started.elapsed().as_millis() as u64,
            backend: self.backend,
        })
    }
}

async fn read_bounded(
    pipe: Option<impl tokio::io::AsyncRead + Unpin>,
    max_bytes: usize,
) -> (String, bool) {
    let Some(mut reader) = pipe else {
        return (String::new(), false);
    };
    let mut collected = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut truncated = false;
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if collected.len() < max_bytes {
            let take = (max_bytes - collected.len()).min(n);
            collected.extend_from_slice(&chunk[..take]);
            if take < n {
                truncated = true;
            }
        } else {
            truncated = true;
        }
    }
    (String::from_utf8_lossy(&collected).into_owned(), truncated)
}

#[cfg(unix)]
fn terminate_process_group(pid: Option<u32>) {
    if let Some(pid) = pid {
        let pgid = -(pid as libc::pid_t);
        unsafe {
            libc::kill(pgid, libc::SIGKILL);
        }
    }
}

#[cfg(not(unix))]
fn terminate_process_group(_pid: Option<u32>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn red_team_scrubs_secrets_and_blocks_outside_writes_when_os_confined() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret_key = "AGISTACK_REDTEAM_TEST_SECRET";
        std::env::set_var(secret_key, "do-not-leak-me");

        let policy = SandboxPolicy::for_workspace(workspace.path());
        let runner = LocalSandboxRunner::new(policy).unwrap();

        // 1. Secret environment variable must NOT leak into child process.
        let out = runner
            .run(
                "/bin/sh",
                &["-c".into(), format!("printf '%s' \"${secret_key}\"")],
                None,
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.stdout, "");

        // 2. Writing inside workspace must succeed.
        let inside_file = workspace.path().join("ok.txt");
        let out_inside = runner
            .run(
                "/bin/sh",
                &[
                    "-c".into(),
                    format!("echo hello > '{}'", inside_file.display()),
                ],
                None,
            )
            .await
            .unwrap();
        assert_eq!(out_inside.exit_code, 0);
        assert_eq!(
            std::fs::read_to_string(&inside_file).unwrap().trim(),
            "hello"
        );

        // 3. When kernel OS confinement (bwrap or Landlock or Seatbelt) is active,
        // writing outside workspace_root MUST be denied by the kernel!
        if runner.backend() != ConfinementBackend::ProcessGroupOnly {
            let escaped_file = outside.path().join("pwned.txt");
            let out_outside = runner
                .run(
                    "/bin/sh",
                    &[
                        "-c".into(),
                        format!("echo pwn > '{}'", escaped_file.display()),
                    ],
                    None,
                )
                .await
                .unwrap();
            assert_ne!(
                out_outside.exit_code,
                0,
                "OS confinement ({:?}) must block writes outside workspace",
                runner.backend()
            );
            assert!(!escaped_file.exists());
        }
    }

    #[tokio::test]
    async fn timeout_kills_entire_process_group() {
        let workspace = tempfile::tempdir().unwrap();
        let mut policy = SandboxPolicy::for_workspace(workspace.path());
        policy.timeout_ms = 200;
        let runner = LocalSandboxRunner::new(policy).unwrap();

        let out = runner
            .run("/bin/sh", &["-c".into(), "sleep 30 & wait".into()], None)
            .await
            .unwrap();
        assert!(out.timed_out);
        assert!(out.duration_ms < 2500);
    }

    #[tokio::test]
    async fn multi_folder_writable_paths_allow_cwd_and_writes_while_blocking_outside() {
        let primary = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();

        let mut policy = SandboxPolicy::for_workspace(primary.path());
        policy.writable_paths.push(extra.path().to_path_buf());
        let runner = LocalSandboxRunner::new(policy).unwrap();

        // 1. Running with cwd in the additional folder succeeds and writes inside it.
        let out_extra = runner
            .run(
                "/bin/sh",
                &["-c".into(), "echo from-extra > extra.txt && pwd".into()],
                Some(extra.path()),
            )
            .await
            .unwrap();
        assert_eq!(out_extra.exit_code, 0);
        assert_eq!(
            std::fs::read_to_string(extra.path().join("extra.txt"))
                .unwrap()
                .trim(),
            "from-extra"
        );

        // 2. Running with cwd outside all mounted folders is rejected.
        let err = runner
            .run(
                "/bin/sh",
                &["-c".into(), "pwd".into()],
                Some(outside.path()),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, SandboxError::CwdOutsideWorkspace(_)));
    }
}
