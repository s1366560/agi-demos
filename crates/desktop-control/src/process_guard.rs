//! Cancellation-safe child-process runner that terminates and synchronously
//! reaps spawned native helpers on drop before callers release arbiter locks.

use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;

use crate::driver::build_clean_command;

const MAX_REAP_POLLS: usize = 50;
const REAP_POLL_SLEEP: Duration = Duration::from_millis(1);

/// RAII child guard ensuring a spawned native helper is killed and reaped on
/// drop (cancellation, timeout, or early error return).
pub(crate) struct KillAndReapChild {
    child: Option<Child>,
}

impl KillAndReapChild {
    pub(crate) fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    pub(crate) fn child_mut(&mut self) -> Option<&mut Child> {
        self.child.as_mut()
    }

    pub(crate) fn disarm(&mut self) {
        self.child = None;
    }

    pub(crate) fn kill_and_reap_now(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        let _ = child.start_kill();
        for _ in 0..MAX_REAP_POLLS {
            match child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => std::thread::sleep(REAP_POLL_SLEEP),
            }
        }
    }
}

impl Drop for KillAndReapChild {
    fn drop(&mut self) {
        self.kill_and_reap_now();
    }
}

/// Runs a fixed-path native helper with `env_clear()`, piped stdout/stderr,
/// and synchronous kill-and-reap on future cancellation.
pub(crate) async fn run_clean_command_output(path: &Path, args: &[&str]) -> Result<Output, String> {
    let bin = path.display();
    let mut child = build_clean_command(path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to execute '{bin}': {e}"))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let mut guard = KillAndReapChild::new(child);

    let read_stdout = async {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe.take() {
            pipe.read_to_end(&mut buf).await?;
        }
        Ok::<Vec<u8>, std::io::Error>(buf)
    };
    let read_stderr = async {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe.take() {
            pipe.read_to_end(&mut buf).await?;
        }
        Ok::<Vec<u8>, std::io::Error>(buf)
    };
    let wait_child = async {
        let child = guard
            .child_mut()
            .expect("child present while awaiting wait()");
        child.wait().await
    };

    let (stdout, stderr, status) = tokio::try_join!(read_stdout, read_stderr, wait_child)
        .map_err(|e| format!("failed to execute '{bin}': {e}"))?;
    guard.disarm();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Writes `stdin_bytes` to a fixed-path native helper with `Stdio::null()`
/// stdout/stderr and synchronous kill-and-reap on timeout or cancellation.
pub(crate) async fn run_clean_command_with_stdin(
    path: &Path,
    args: &[&str],
    stdin_bytes: &[u8],
    timeout: Duration,
) -> Result<(), String> {
    let bin = path.display();
    let mut child = build_clean_command(path)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("failed to spawn '{bin}': {e}"))?;
    let stdin_pipe = child.stdin.take();
    let mut guard = KillAndReapChild::new(child);

    if let Some(mut stdin) = stdin_pipe {
        stdin
            .write_all(stdin_bytes)
            .await
            .map_err(|e| format!("failed writing stdin to '{bin}': {e}"))?;
        let _ = stdin.shutdown().await;
    }

    let wait_res = tokio::time::timeout(timeout, async {
        let child = guard
            .child_mut()
            .expect("child present while awaiting wait()");
        child.wait().await
    })
    .await;

    match wait_res {
        Ok(Ok(status)) => {
            guard.disarm();
            if status.success() {
                Ok(())
            } else {
                Err(format!("'{bin}' exited with status {status}"))
            }
        }
        Ok(Err(e)) => Err(format!("failed awaiting '{bin}': {e}")),
        Err(_) => {
            guard.kill_and_reap_now();
            Err(format!("'{bin}' timed out after {timeout:?}"))
        }
    }
}
