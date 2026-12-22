//! Cross-platform sandboxed command execution with process-group teardown,
//! bounded stdout/stderr capture, timeout enforcement, and OS confinement.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use agistack_core::{
    CoreError, CoreResult, LoopCancellation, SandboxDenialClass, SandboxMode, SubprocessOutput,
    SubprocessPort, SubprocessRequest,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::confinement::{
    build_bwrap_args, build_macos_seatbelt_profile, classify_denial, detect_best_backend,
    ConfinementBackend, SandboxPolicy,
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
    #[serde(default)]
    pub cancelled: bool,
    pub duration_ms: u64,
    pub backend: ConfinementBackend,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub denial: Option<SandboxDenialClass>,
}

/// Runs commands inside an OS-confined, env-scrubbed, process-group-isolated sandbox.
#[derive(Debug, Clone)]
pub struct LocalSandboxRunner {
    policy: SandboxPolicy,
    backend: ConfinementBackend,
}

impl LocalSandboxRunner {
    pub fn new(policy: SandboxPolicy) -> Result<Self, SandboxError> {
        let backend = if policy.mode == SandboxMode::DangerFullAccess {
            ConfinementBackend::ProcessGroupOnly
        } else {
            let detected = detect_best_backend();
            if policy.require_os_confinement && detected == ConfinementBackend::ProcessGroupOnly {
                return Err(SandboxError::ConfinementUnavailable);
            }
            detected
        };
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
        self.run_with_cancel(program, args, cwd, None).await
    }

    /// Execute `program` with `args` under `cwd` and optional cooperative cancellation.
    pub async fn run_with_cancel(
        &self,
        program: &str,
        args: &[String],
        cwd: Option<&Path>,
        cancel: Option<&LoopCancellation>,
    ) -> Result<SandboxExecOutput, SandboxError> {
        if cancel.is_some_and(LoopCancellation::is_cancelled) {
            return Ok(SandboxExecOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: true,
                duration_ms: 0,
                backend: self.backend,
                denial: None,
            });
        }

        let ws_root = self.policy.workspace_root.clone();
        let cwd_owned = cwd.map(Path::to_path_buf);
        let mode = self.policy.mode;
        let writable_paths = self.policy.writable_paths.clone();
        let (ws_canon, effective_cwd, canonical_writable) =
            tokio::task::spawn_blocking(move || -> Result<_, SandboxError> {
                let ws_canon = std::fs::canonicalize(&ws_root)?;
                let mut roots = vec![ws_canon.clone()];
                for extra in &writable_paths {
                    let root = std::fs::canonicalize(extra)?;
                    if !roots.contains(&root) {
                        roots.push(root);
                    }
                }
                let effective_cwd = match cwd_owned {
                    Some(dir) => {
                        let resolved = if dir.is_absolute() {
                            dir
                        } else {
                            ws_canon.join(dir)
                        };
                        let canon = std::fs::canonicalize(&resolved)?;
                        if !roots.iter().any(|root| canon.starts_with(root)) {
                            return Err(SandboxError::CwdOutsideWorkspace(
                                canon.display().to_string(),
                            ));
                        }
                        canon
                    }
                    None => ws_canon.clone(),
                };
                if mode == SandboxMode::ReadOnly {
                    roots.clear();
                }
                Ok((ws_canon, effective_cwd, roots))
            })
            .await
            .map_err(|e| {
                SandboxError::Io(std::io::Error::other(format!(
                    "sandbox path resolve task failed: {e}"
                )))
            })??;

        let scrubbed = build_scrubbed_env(
            std::env::vars(),
            &self.policy.env_allowlist,
            &self.policy.extra_env,
        );

        let extra_writable = if canonical_writable.len() > 1 {
            canonical_writable[1..].to_vec()
        } else {
            Vec::new()
        };

        let mut cmd = match self.backend {
            ConfinementBackend::LinuxBubblewrap => {
                let mut bwrap_policy = self.policy.clone();
                bwrap_policy.workspace_root = ws_canon.clone();
                bwrap_policy.writable_paths = extra_writable;
                let bwrap_args = build_bwrap_args(&bwrap_policy, &effective_cwd, program, args);
                let mut c = Command::new("bwrap");
                c.args(bwrap_args);
                c
            }
            ConfinementBackend::MacOsSeatbelt => {
                let mut sbpl_policy = self.policy.clone();
                sbpl_policy.workspace_root = ws_canon.clone();
                sbpl_policy.writable_paths = extra_writable;
                let profile =
                    tokio::task::spawn_blocking(move || build_macos_seatbelt_profile(&sbpl_policy))
                        .await
                        .map_err(std::io::Error::other)?;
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
            let read_only_for_child = vec![ws_canon.clone()];
            let writable_for_child = canonical_writable.clone();
            let allow_network = self.policy.allow_network;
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
                            &read_only_for_child,
                            &writable_for_child,
                            allow_network,
                        )?;
                    }
                    #[cfg(not(target_os = "linux"))]
                    let _ = (
                        use_landlock,
                        &read_only_for_child,
                        &writable_for_child,
                        allow_network,
                    );
                    Ok(())
                });
            }
        }

        let started = Instant::now();
        let mut child = cmd.spawn()?;
        let child_pid = child.id();
        // Declared AFTER `child` so LIFO drop kills the process group BEFORE `child`
        // is reaped, eliminating PID-reuse races on mid-flight future drops.
        let mut pg_guard = ProcessGroupGuard::new(child_pid);
        let max_bytes = self.policy.max_output_bytes.max(1024);

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let stdout_task = tokio::spawn(async move { read_bounded(stdout_pipe, max_bytes).await });
        let stderr_task = tokio::spawn(async move { read_bounded(stderr_pipe, max_bytes).await });

        let timeout = Duration::from_millis(self.policy.timeout_ms.max(100));
        let (exit_code, timed_out, cancelled) = tokio::select! {
            wait_res = child.wait() => match wait_res {
                Ok(status) => {
                    pg_guard.disarm();
                    (status.code().unwrap_or(-1), false, false)
                }
                Err(err) => {
                    pg_guard.terminate_now();
                    return Err(SandboxError::Io(err));
                }
            },
            _ = tokio::time::sleep(timeout) => {
                pg_guard.terminate_now();
                let _ = child.kill().await;
                let _ = child.wait().await;
                (-1, true, false)
            },
            _ = wait_for_cancel(cancel) => {
                pg_guard.terminate_now();
                let _ = child.kill().await;
                let _ = child.wait().await;
                (-1, false, true)
            }
        };

        let (stdout, stdout_truncated) = stdout_task.await.unwrap_or_default();
        let (stderr, stderr_truncated) = stderr_task.await.unwrap_or_default();
        let denial = if timed_out || cancelled {
            None
        } else {
            classify_denial(self.backend, exit_code, &stderr)
        };

        Ok(SandboxExecOutput {
            exit_code,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            cancelled,
            duration_ms: started.elapsed().as_millis() as u64,
            backend: self.backend,
            denial,
        })
    }
}

/// [`SubprocessPort`] adapter backed by [`LocalSandboxRunner`] with fail-closed
/// OS confinement by default.
#[derive(Debug, Clone)]
pub struct LocalSubprocessAdapter {
    require_os_confinement: bool,
}

impl Default for LocalSubprocessAdapter {
    fn default() -> Self {
        Self {
            require_os_confinement: true,
        }
    }
}

impl LocalSubprocessAdapter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_require_os_confinement(mut self, required: bool) -> Self {
        self.require_os_confinement = required;
        self
    }
}

#[async_trait]
impl SubprocessPort for LocalSubprocessAdapter {
    async fn run(&self, req: SubprocessRequest) -> CoreResult<SubprocessOutput> {
        let mut policy = SandboxPolicy::for_workspace(&req.workspace_root)
            .with_mode(req.mode)
            .with_require_os_confinement(self.require_os_confinement);
        policy.writable_paths = req.writable_paths.into_iter().map(PathBuf::from).collect();
        policy.allow_network = req.allow_network;
        policy.timeout_ms = req.timeout_ms;
        policy.max_output_bytes = req.max_output_bytes;
        policy.env_allowlist = req.env_allowlist;
        policy.extra_env = req.extra_env;

        let runner = LocalSandboxRunner::new(policy)
            .map_err(|e| CoreError::Tool(format!("sandbox init failed: {e}")))?;
        let out = runner
            .run_with_cancel(
                &req.program,
                &req.args,
                req.cwd.as_deref().map(Path::new),
                req.cancel.as_ref(),
            )
            .await
            .map_err(|e| CoreError::Tool(format!("sandbox exec failed: {e}")))?;

        Ok(SubprocessOutput {
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            stdout_truncated: out.stdout_truncated,
            stderr_truncated: out.stderr_truncated,
            timed_out: out.timed_out,
            cancelled: out.cancelled,
            duration_ms: out.duration_ms,
            backend: out.backend.as_str().to_string(),
            denial: out.denial,
        })
    }
}

async fn wait_for_cancel(cancel: Option<&LoopCancellation>) {
    let Some(token) = cancel else {
        std::future::pending::<()>().await;
        return;
    };
    while !token.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(25)).await;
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

/// Drop-safe guard ensuring the child's entire Unix process group is killed if
/// `run_with_cancel` is dropped mid-flight before `child.wait()` completes.
struct ProcessGroupGuard {
    pid: Option<u32>,
}

impl ProcessGroupGuard {
    fn new(pid: Option<u32>) -> Self {
        Self { pid }
    }

    fn terminate_now(&mut self) {
        if let Some(pid) = self.pid.take() {
            terminate_process_group(Some(pid));
        }
    }

    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for ProcessGroupGuard {
    fn drop(&mut self) {
        self.terminate_now();
    }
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
    use crate::confinement::os_confinement_available;

    fn test_policy_for_host(ws: &Path) -> SandboxPolicy {
        let policy = SandboxPolicy::for_workspace(ws);
        if os_confinement_available() {
            policy
        } else {
            policy.with_mode(SandboxMode::DangerFullAccess)
        }
    }

    #[tokio::test]
    async fn default_policy_fails_closed_when_os_confinement_unavailable() {
        let workspace = tempfile::tempdir().unwrap();
        let policy = SandboxPolicy::for_workspace(workspace.path());
        assert!(policy.require_os_confinement);
        assert_eq!(policy.mode, SandboxMode::WorkspaceWrite);

        if !os_confinement_available() {
            let err = LocalSandboxRunner::new(policy).unwrap_err();
            assert!(matches!(err, SandboxError::ConfinementUnavailable));

            let adapter = LocalSubprocessAdapter::new();
            let req = SubprocessRequest::new(
                "/bin/sh",
                vec!["-c".into(), "echo hi".into()],
                workspace.path().to_string_lossy().to_string(),
            );
            let adapter_err = adapter.run(req).await.unwrap_err().to_string();
            assert!(
                adapter_err.contains("OS confinement is unavailable"),
                "unexpected error: {adapter_err}"
            );
        } else {
            // When real OS confinement is available, ReadOnly must block writes inside workspace.
            let ro_runner = LocalSandboxRunner::new(policy.with_mode(SandboxMode::ReadOnly))
                .expect("OS-confined ReadOnly runner");
            let blocked = workspace.path().join("blocked.txt");
            let out = ro_runner
                .run(
                    "/bin/sh",
                    &["-c".into(), format!("echo no > '{}'", blocked.display())],
                    None,
                )
                .await
                .unwrap();
            assert_ne!(out.exit_code, 0);
            assert!(!blocked.exists());
            assert!(matches!(
                out.denial,
                Some(SandboxDenialClass::PolicyDenied { .. })
            ));
        }
    }

    #[tokio::test]
    async fn red_team_scrubs_secrets_and_blocks_outside_writes_when_os_confined() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret_key = "AGISTACK_REDTEAM_TEST_SECRET";
        std::env::set_var(secret_key, "do-not-leak-me");

        let policy = test_policy_for_host(workspace.path());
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
        let mut policy = test_policy_for_host(workspace.path());
        policy.timeout_ms = 200;
        let runner = LocalSandboxRunner::new(policy).unwrap();

        let out = runner
            .run("/bin/sh", &["-c".into(), "sleep 30 & wait".into()], None)
            .await
            .unwrap();
        assert!(out.timed_out);
        assert!(!out.cancelled);
        assert!(out.duration_ms < 2500);
    }

    #[tokio::test]
    async fn local_subprocess_adapter_honors_pre_and_mid_run_cancellation() {
        let workspace = tempfile::tempdir().unwrap();
        let adapter = LocalSubprocessAdapter::new();

        // Pre-cancelled token exits immediately without spawning.
        let pre_cancel = LoopCancellation::new();
        pre_cancel.cancel();
        let pre_req = SubprocessRequest::new(
            "/bin/sh",
            vec!["-c".into(), "sleep 30".into()],
            workspace.path().to_string_lossy().to_string(),
        )
        .with_mode(SandboxMode::DangerFullAccess)
        .with_cancel(Some(pre_cancel));
        let pre_out = adapter.run(pre_req).await.unwrap();
        assert!(pre_out.cancelled);
        assert!(!pre_out.timed_out);

        // Mid-run cancellation kills the process group promptly.
        let mid_cancel = LoopCancellation::new();
        let trigger = mid_cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            trigger.cancel();
        });
        let mid_req = SubprocessRequest::new(
            "/bin/sh",
            vec!["-c".into(), "sleep 30 & wait".into()],
            workspace.path().to_string_lossy().to_string(),
        )
        .with_mode(SandboxMode::DangerFullAccess)
        .with_timeout_ms(15_000)
        .with_cancel(Some(mid_cancel));
        let mid_out = adapter.run(mid_req).await.unwrap();
        assert!(mid_out.cancelled);
        assert!(!mid_out.timed_out);
        assert!(mid_out.duration_ms < 2500);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dropping_run_with_cancel_future_kills_background_grandchildren() {
        let workspace = tempfile::tempdir().unwrap();
        let pid_file = workspace.path().join("grandchild.pid");
        let tmp_file = workspace.path().join("grandchild.pid.tmp");

        let mut policy =
            SandboxPolicy::for_workspace(workspace.path()).with_mode(SandboxMode::DangerFullAccess);
        policy.timeout_ms = 30_000;
        let runner = LocalSandboxRunner::new(policy).unwrap();

        let script = format!(
            "sleep 60 & echo $! > '{}' && mv '{}' '{}'; wait",
            tmp_file.display(),
            tmp_file.display(),
            pid_file.display()
        );
        let handle = tokio::spawn(async move {
            runner
                .run_with_cancel("/bin/sh", &["-c".into(), script], None, None)
                .await
        });

        let mut grandchild_pid: Option<libc::pid_t> = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(&pid_file) {
                if let Ok(pid) = text.trim().parse::<libc::pid_t>() {
                    if pid > 1 {
                        grandchild_pid = Some(pid);
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let pid = grandchild_pid.expect("grandchild pid should be recorded");
        assert_eq!(
            unsafe { libc::kill(pid, 0) },
            0,
            "grandchild must be alive before future drop"
        );

        handle.abort();
        let _ = handle.await;

        let mut exited = false;
        let kill_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < kill_deadline {
            let rc = unsafe { libc::kill(pid, 0) };
            if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                exited = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        if !exited {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
            }
            panic!("grandchild pid {pid} survived run_with_cancel future drop");
        }
    }
    #[tokio::test]
    async fn multi_folder_writable_paths_allow_cwd_and_writes_while_blocking_outside() {
        let primary = tempfile::tempdir().unwrap();
        let extra = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();

        let mut policy = test_policy_for_host(primary.path());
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
