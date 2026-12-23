//! A worker has no access to a Host socket, environment, package paths or keys.
//! It receives one verified module and is never asked to load a different one.
use super::*;
use agistack_plugin_host_protocol::{encode_wasm, read_frame, write_frame, VERSION};
use std::{io, path::PathBuf, process::Stdio};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Resolve a trusted sibling binary without consulting PATH or plugin settings.
pub fn plugin_host_executable() -> io::Result<PathBuf> {
    let mut path = std::env::current_exe()?;
    let host = path.file_stem().is_some_and(|name| name == "agistack-host");
    path.pop();
    // Cargo runs tests and benchmarks in <profile>/build/<pkg>/<hash>/out
    // (older toolchains used <profile>/deps). A deployed Host always uses
    // its own directory, even when the install path resembles a build tree.
    if !host {
        if path.ends_with("deps") {
            path.pop();
        } else if path.ends_with("out")
            && path
                .ancestors()
                .nth(3)
                .is_some_and(|p| p.ends_with("build"))
        {
            path = path
                .ancestors()
                .nth(4)
                .ok_or(io::ErrorKind::NotFound)?
                .into();
        }
    }
    path.push(format!(
        "agistack-plugin-host{}",
        std::env::consts::EXE_SUFFIX
    ));
    Ok(path)
}

#[cfg(unix)]
mod code_cache;

// A private, mount-scoped fallback when no trusted persistent cache exists.
#[cfg(unix)]
fn new_mount_cache() -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let parent = code_cache::scratch_parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "untrusted temp dir"))?;
    let mut dir = tempfile::Builder::new();
    dir.prefix("agistack-code-")
        .permissions(std::fs::Permissions::from_mode(0o700));
    let created = dir.tempdir_in(parent)?;
    if !code_cache::is_private_dir(created.path()) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "untrusted scratch cache dir",
        ));
    }
    Ok(created)
}

// The same plugin can be mounted again. Scope scratch space to an activation,
// and release it even if a caller still holds a retired route handler.
#[derive(Default)]
pub(super) struct MountCache {
    #[cfg(unix)]
    scratch: Mutex<Option<tempfile::TempDir>>,
}

impl MountCache {
    fn path(&self) -> Option<PathBuf> {
        #[cfg(unix)]
        {
            if let Some(directory) = code_cache::directory() {
                return Some(directory);
            }
            self.scratch()
        }
        #[cfg(not(unix))]
        {
            None
        }
    }

    #[cfg(unix)]
    fn scratch(&self) -> Option<PathBuf> {
        let mut cache = self.scratch.lock().ok()?;
        if cache.is_none() {
            *cache = new_mount_cache().ok();
        }
        cache.as_ref().map(|dir| dir.path().to_owned())
    }

    pub(super) fn retire(&self) {
        #[cfg(unix)]
        {
            let cache = self
                .scratch
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take();
            drop(cache);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Purpose {
    Preflight,
    Request,
}

fn spawn(
    cache: Option<PathBuf>,
    purpose: Purpose,
) -> io::Result<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let exe = plugin_host_executable()?;
    let mut command = Command::new(&exe);
    if matches!(purpose, Purpose::Request) {
        command.arg("--on-request");
    }
    if let Some(dir) = cache {
        command.arg("--mount-cache").arg(dir);
    }
    command.env_clear();
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system_root);
    }
    let mut child = command
        .current_dir(exe.parent().ok_or(io::ErrorKind::NotFound)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
    let output = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
    // Keep the same buffer across Ready, callbacks and responses. A small
    // frame's length and payload normally arrive in one pipe read.
    Ok((child, input, BufReader::new(output)))
}

const START_BUDGET: Duration = Duration::from_secs(30);

pub async fn validate_process_module(
    manifest: &PluginManifestV2,
    bytes: &[u8],
) -> Result<(), String> {
    let validate = async {
        let (mut child, mut input, mut output) = spawn(None, Purpose::Preflight)?;
        let hello = HostFrame::Validate {
            version: VERSION,
            manifest: Box::new(manifest.clone()),
            wasm: encode_wasm(bytes)?,
        };
        write_frame(&mut input, &hello).await?;
        drop(input);
        let response: WorkerFrame = read_frame(&mut output).await?;
        if !matches!(response, WorkerFrame::Ready { version: VERSION })
            || !child.wait().await?.success()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok::<_, io::Error>(())
    };
    timeout(START_BUDGET, validate)
        .await
        .map_err(|_| "plugin worker validation timed out")?
        .map_err(|e| format!("plugin worker validation failed: {}", e.kind()))
}

pub(super) struct Worker {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Worker {
    pub(super) async fn start(
        module: &Module,
        cache: &MountCache,
        purpose: Purpose,
    ) -> Result<Self, &'static str> {
        let start = async {
            let (child, mut input, mut output) =
                spawn(cache.path(), purpose).map_err(|_| "plugin worker missing")?;
            let hello = HostFrame::Init {
                version: VERSION,
                manifest: Box::new(module.manifest.clone()),
                // This execution profile declares no settings, including when
                // the previous version left configuration on disk.
                config: serde_json::json!({}),
                wasm: encode_wasm(&module.bytes).map_err(|_| "invalid wasm size")?,
            };
            write_frame(&mut input, &hello)
                .await
                .map_err(|_| "plugin worker initialization failed")?;
            match read_frame(&mut output).await {
                Ok(WorkerFrame::Ready { version: VERSION }) => Ok(Self {
                    child,
                    input,
                    output,
                }),
                Ok(WorkerFrame::Rejected) => {
                    Err("wasm guest activation failed or manifest mismatch")
                }
                _ => Err("invalid plugin worker handshake"),
            }
        };
        timeout(START_BUDGET, start)
            .await
            .map_err(|_| "plugin worker startup timed out")?
    }

    pub(super) async fn shutdown(mut self) {
        // Closing the private pipe also cancels outstanding tasks if the worker
        // cannot process an explicit Shutdown (e.g. a frame was only partly sent).
        drop(self.input);
        if !matches!(
            timeout(Duration::from_secs(1), self.child.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = self.child.kill().await;
        }
    }

    pub(super) async fn serve(
        &mut self,
        mut outbound: mpsc::Receiver<HostFrame>,
        pending: &Pending,
        stats: &ProcessStats,
    ) -> &'static str {
        let read = async {
            let mut promoted = false;
            loop {
                let frame: WorkerFrame = match read_frame(&mut self.output).await {
                    Ok(frame) => frame,
                    Err(_) => return "worker_exited",
                };
                if matches!(frame, WorkerFrame::Promoted) {
                    if promoted {
                        return "protocol_error";
                    }
                    promoted = true;
                    stats.promoted();
                    continue;
                }
                let id = match &frame {
                    WorkerFrame::Call { id, .. } | WorkerFrame::Response { id, .. } => *id,
                    _ => return "protocol_error",
                };
                // A cancelled caller has removed its entry. Never dispatch a
                // late callback to a later request or let it block other calls.
                let Ok(map) = pending.lock() else {
                    return "protocol_error";
                };
                if let Some(tx) = map.get(&id) {
                    if matches!(tx.try_send(frame), Err(mpsc::error::TrySendError::Full(_))) {
                        return "protocol_error";
                    }
                }
            }
        };
        let write = async {
            while let Some(frame) = outbound.recv().await {
                if let Err(e) = write_frame(&mut self.input, &frame).await {
                    // InvalidData is returned during bounded serialization,
                    // before writing any bytes. Reject only the offending call.
                    if e.kind() != io::ErrorKind::InvalidData {
                        return "worker_exited";
                    }
                    let id = match frame {
                        HostFrame::Invoke { id, .. } => id,
                        HostFrame::Reply { id, .. } => {
                            if write_frame(&mut self.input, &HostFrame::Cancel { id })
                                .await
                                .is_err()
                            {
                                return "worker_exited";
                            }
                            id
                        }
                        _ => return "protocol_error",
                    };
                    if let Ok(mut map) = pending.lock() {
                        map.remove(&id);
                    }
                }
            }
            "closed"
        };
        tokio::select! {
            reason = read => reason,
            reason = write => reason,
            _ = self.child.wait() => "worker_exited",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn scratch_is_private_and_expires_with_the_mount() {
        let first = MountCache::default();
        let path = first.scratch().unwrap();
        assert!(path.is_absolute());
        assert_eq!(Some(&path), first.scratch().as_ref());
        assert_ne!(path, MountCache::default().scratch().unwrap());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        first.retire();
        assert!(!path.exists());
    }

    #[cfg(not(unix))]
    #[test]
    fn non_unix_mount_cache_disables_disk_caching() {
        assert!(MountCache::default().path().is_none());
    }
}
