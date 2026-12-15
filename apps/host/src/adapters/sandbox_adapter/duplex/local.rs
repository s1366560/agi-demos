//! Desktop-only operator-approved subprocess. Never used as a Docker fallback.
use super::*;
use std::process::Stdio;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::watch;

pub(super) fn spawn(
    endpoint: &Endpoint,
    env: BTreeMap<String, String>,
    timeout_ms: u64,
) -> RuntimeResult<Box<dyn SandboxSession>> {
    let cwd = endpoint.cwd.as_deref().ok_or_else(unavailable)?;
    if endpoint.command.canonicalize().ok().as_ref() != Some(&endpoint.command)
        || cwd.canonicalize().ok().as_deref() != Some(cwd)
        || endpoint
            .home
            .as_ref()
            .is_some_and(|h| h.canonicalize().ok().as_ref() != Some(h))
    {
        return Err(unavailable());
    }
    let mut cmd = Command::new(&endpoint.command);
    cmd.args(&endpoint.args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("AGISTACK_MODELS_DEV_OFFLINE", "1")
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(home) = &endpoint.home {
        cmd.env("HOME", home);
    }
    #[cfg(unix)]
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|_| unavailable())?;
    let input = child.stdin.take().ok_or_else(unavailable)?;
    let output = child.stdout.take().ok_or_else(unavailable)?;
    let (stop, mut rx) = watch::channel(false);
    let reap = tokio::spawn(async move {
        #[cfg(unix)]
        let pid = child.id();
        tokio::select! {
            _=child.wait()=>(),
            _=rx.changed()=>(),
            _=tokio::time::sleep(Duration::from_millis(timeout_ms))=>(),
        }
        #[cfg(unix)]
        if let Some(pid) = pid {
            let _ = Command::new("/bin/kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
        let _ = child.start_kill();
        let _ = child.wait().await;
    });
    Ok(Box::new(Local {
        input,
        output,
        cwd: cwd.to_string_lossy().into_owned(),
        stop,
        reap,
    }))
}

struct Local {
    input: ChildStdin,
    output: ChildStdout,
    cwd: String,
    stop: watch::Sender<bool>,
    reap: tokio::task::JoinHandle<()>,
}

#[async_trait]
impl SandboxSession for Local {
    fn cwd(&self) -> &str {
        &self.cwd
    }
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        let stop = self.stop.clone();
        Arc::new(move || {
            stop.send_replace(true);
        })
    }
    async fn send(&mut self, data: &[u8]) -> RuntimeResult<()> {
        self.input
            .write_all(data)
            .await
            .map_err(|_| unavailable())?;
        self.input.flush().await.map_err(|_| unavailable())
    }
    async fn receive(&mut self) -> RuntimeResult<Option<Vec<u8>>> {
        let mut buf = vec![0; 8192];
        let n = self
            .output
            .read(&mut buf)
            .await
            .map_err(|_| unavailable())?;
        buf.truncate(n);
        Ok((n != 0).then_some(buf))
    }
    async fn close(&mut self, _collect: bool) -> RuntimeResult<Vec<SnapshotFile>> {
        self.stop.send_replace(true);
        (&mut self.reap).await.map_err(|_| unavailable())?;
        Ok(vec![])
    }
}
