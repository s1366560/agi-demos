//! Desktop parent-death watchdog (`PR_SET_PDEATHSIG` on Linux + stdin pipe EOF)
//! and unified graceful shutdown signal handler.

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use tokio::sync::Notify;

#[derive(Clone)]
pub(crate) struct ParentDeathWatchdog {
    triggered: Arc<AtomicBool>,
    notify: Arc<Notify>,
    #[allow(dead_code)]
    stdin_armed: bool,
    #[allow(dead_code)]
    pdeathsig_armed: bool,
}

impl ParentDeathWatchdog {
    fn new() -> Self {
        Self {
            triggered: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            stdin_armed: false,
            pdeathsig_armed: false,
        }
    }

    pub(crate) fn is_triggered(&self) -> bool {
        self.triggered.load(Ordering::Acquire)
    }

    pub(crate) async fn triggered(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.triggered.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }

    pub(crate) fn trigger(&self) {
        self.triggered.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

/// Arm parent-death detection for `--profile desktop`:
/// 1. On Linux, request `PR_SET_PDEATHSIG(SIGTERM)` and race-check `getppid()`
///    against the pre-prctl parent PID and optional `AGISTACK_PARENT_PID`.
/// 2. On all platforms, if stdin (fd 0) is a pipe or socket (NOT `/dev/null`,
///    regular file, or TTY), spawn a detached OS thread watching for EOF so
///    `SIGKILL` of the Electron parent terminates the host cleanly without
///    blocking Tokio's `spawn_blocking` pool on normal `SIGTERM` shutdown.
pub(crate) fn arm_desktop_watchdog() -> ParentDeathWatchdog {
    let mut wd = ParentDeathWatchdog::new();
    let expected_parent_pid = std::env::var("AGISTACK_PARENT_PID")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|&p| p > 0);

    #[cfg(target_os = "linux")]
    {
        // SAFETY: `getppid` and `prctl(PR_SET_PDEATHSIG, SIGTERM)` have no
        // pointer arguments and are thread-safe kernel syscalls.
        let parent_before = unsafe { libc::getppid() };
        let rc = unsafe {
            libc::prctl(
                libc::PR_SET_PDEATHSIG,
                libc::SIGTERM as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
                0 as libc::c_ulong,
            )
        };
        if rc == 0 {
            wd.pdeathsig_armed = true;
            let parent_after = unsafe { libc::getppid() };
            let reparented = parent_after != parent_before;
            let mismatched = expected_parent_pid
                .is_some_and(|exp| parent_after <= 0 || parent_after as u32 != exp);
            if reparented || mismatched {
                tracing::info!(
                    parent_before,
                    parent_after,
                    expected_parent_pid,
                    "desktop parent exited before PR_SET_PDEATHSIG completed; triggering shutdown"
                );
                wd.trigger();
            }
        } else {
            let err = std::io::Error::last_os_error();
            tracing::warn!(error = %err, "failed to arm Linux PR_SET_PDEATHSIG(SIGTERM)");
        }
    }

    #[cfg(all(unix, not(target_os = "linux")))]
    {
        if let Some(exp) = expected_parent_pid {
            // SAFETY: `getppid` is an infallible POSIX syscall with no pointer args.
            let parent_now = unsafe { libc::getppid() };
            if parent_now <= 0 || parent_now as u32 != exp {
                tracing::info!(
                    parent_now,
                    expected_parent_pid = exp,
                    "desktop parent PID mismatch detected; triggering shutdown"
                );
                wd.trigger();
            }
        }
    }

    if !wd.is_triggered() && stdin_is_pipe_or_socket() {
        let triggered = Arc::clone(&wd.triggered);
        let notify = Arc::clone(&wd.notify);
        match std::thread::Builder::new()
            .name("agistack-desktop-watchdog".into())
            .spawn(move || {
                watch_reader_until_eof(std::io::stdin(), &triggered, &notify);
                tracing::info!(
                    "desktop parent stdin pipe closed; triggering graceful host shutdown"
                );
            }) {
            Ok(_) => {
                wd.stdin_armed = true;
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to spawn desktop stdin watchdog thread");
            }
        }
    }

    wd
}

#[cfg(unix)]
fn stdin_is_pipe_or_socket() -> bool {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `st.as_mut_ptr()` points to valid writable storage for `libc::stat`.
    let rc = unsafe { libc::fstat(libc::STDIN_FILENO, st.as_mut_ptr()) };
    if rc != 0 {
        return false;
    }
    // SAFETY: `fstat` succeeded so `st` is fully initialized.
    let st = unsafe { st.assume_init() };
    matches!(st.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK)
}

#[cfg(windows)]
fn stdin_is_pipe_or_socket() -> bool {
    const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
    const FILE_TYPE_PIPE: u32 = 0x0003;
    const INVALID_HANDLE_VALUE: isize = -1;

    extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn GetFileType(h_file: isize) -> u32;
    }

    // SAFETY: Standard Win32 console/handle inspection APIs with no pointer args.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle == 0 || handle == INVALID_HANDLE_VALUE {
        return false;
    }
    unsafe { GetFileType(handle) == FILE_TYPE_PIPE }
}

#[cfg(not(any(unix, windows)))]
fn stdin_is_pipe_or_socket() -> bool {
    false
}

pub(crate) fn watch_reader_until_eof<R: Read>(
    mut reader: R,
    triggered: &AtomicBool,
    notify: &Notify,
) {
    let mut buf = [0u8; 64];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    triggered.store(true, Ordering::Release);
    notify.notify_waiters();
}

/// Unified graceful shutdown future for `--profile desktop` and `--profile cloud`.
/// On `--profile desktop` (`watchdog = Some(wd)`), `ctrl_c` and `SIGTERM`
/// (including Linux `PR_SET_PDEATHSIG(SIGTERM)`) also call `wd.trigger()` so
/// the 3s server drain cap and 1s kernel disposal cap apply uniformly even
/// when stdin is `/dev/null` and an SSE/WS stream remains open.
pub(crate) async fn shutdown_signal(watchdog: Option<ParentDeathWatchdog>) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    let parent_death = async {
        if let Some(wd) = watchdog.as_ref() {
            wd.triggered().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    tokio::select! {
        _ = ctrl_c => {
            if let Some(wd) = watchdog.as_ref() {
                wd.trigger();
            }
        }
        _ = terminate => {
            if let Some(wd) = watchdog.as_ref() {
                wd.trigger();
            }
        }
        _ = parent_death => {}
    }
    tracing::info!("shutdown signal received; disposing zero-privilege plugin fibers");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;
    use std::time::Duration;

    struct ScriptedReader {
        step: usize,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let current = self.step;
            self.step += 1;
            match current {
                0 => {
                    let bytes = b"ping";
                    buf[..bytes.len()].copy_from_slice(bytes);
                    Ok(bytes.len())
                }
                1 => Err(io::Error::new(io::ErrorKind::Interrupted, "eintr")),
                _ => Ok(0),
            }
        }
    }

    #[tokio::test]
    async fn watch_reader_until_eof_triggers_notify_after_draining_bytes() {
        let wd = ParentDeathWatchdog::new();
        assert!(!wd.is_triggered());

        let triggered = Arc::clone(&wd.triggered);
        let notify = Arc::clone(&wd.notify);
        let waiter = tokio::spawn(async move {
            tokio::time::timeout(Duration::from_secs(2), wd.triggered())
                .await
                .expect("watchdog must wake on EOF");
            assert!(wd.is_triggered());
        });

        let handle = std::thread::spawn(move || {
            watch_reader_until_eof(ScriptedReader { step: 0 }, &triggered, &notify);
        });
        handle.join().unwrap();
        waiter.await.unwrap();
    }

    #[tokio::test]
    async fn triggered_wakes_when_pre_triggered_and_on_concurrent_trigger() {
        // 1. Pre-triggered watchdog returns immediately.
        let pre = ParentDeathWatchdog::new();
        pre.trigger();
        tokio::time::timeout(Duration::from_millis(200), pre.triggered())
            .await
            .expect("pre-triggered watchdog must return immediately");

        // 2. Concurrent trigger wakes multiple registered waiters without lost wakeups.
        for _ in 0..32 {
            let wd = ParentDeathWatchdog::new();
            let w1 = wd.clone();
            let w2 = wd.clone();
            let t1 = tokio::spawn(async move {
                w1.triggered().await;
            });
            let t2 = tokio::spawn(async move {
                w2.triggered().await;
            });
            tokio::task::yield_now().await;
            wd.trigger();
            tokio::time::timeout(Duration::from_secs(2), async {
                t1.await.unwrap();
                t2.await.unwrap();
            })
            .await
            .expect("all waiters must wake when trigger() fires");
        }
    }
}
