//! Hardened ephemeral command execution via `bollard` with guaranteed container
//! stop + force-remove on normal exit, error, timeout, cancellation, or future drop.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agistack_core::{
    CoreError, CoreResult, LoopCancellation, SandboxDenialClass, SandboxMode, SubprocessOutput,
    SubprocessPort, SubprocessRequest,
};
use async_trait::async_trait;
use bollard::container::{
    Config, CreateContainerOptions, LogOutput, LogsOptions, RemoveContainerOptions,
    StartContainerOptions, StopContainerOptions, WaitContainerOptions,
};
use bollard::models::{HostConfig, Mount, MountTypeEnum};
use bollard::Docker;
use futures::StreamExt;

use crate::{gerr, is_status, DockerContainerRuntime, MANAGED_LABEL, MANAGED_VALUE};

pub const DEFAULT_EPHEMERAL_PIDS_LIMIT: i64 = 256;
pub const DEFAULT_EPHEMERAL_MEMORY_BYTES: i64 = 512 * 1024 * 1024;
pub const DEFAULT_EPHEMERAL_NANO_CPUS: i64 = 2_000_000_000;
const EPHEMERAL_LABEL: &str = "agistack.ephemeral";

/// Hardened specification for executing a one-shot command inside an ephemeral container.
#[derive(Debug, Clone)]
pub struct EphemeralCommandSpec {
    pub image: String,
    pub workspace_root: PathBuf,
    pub cwd: Option<String>,
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
    pub mode: SandboxMode,
    pub allow_network: bool,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
    pub pids_limit: i64,
    pub memory_bytes: Option<i64>,
    pub nano_cpus: Option<i64>,
    pub cancel: Option<LoopCancellation>,
}

impl EphemeralCommandSpec {
    pub fn new(
        image: impl Into<String>,
        workspace_root: impl Into<PathBuf>,
        cmd: Vec<String>,
    ) -> Self {
        Self {
            image: image.into(),
            workspace_root: workspace_root.into(),
            cwd: None,
            cmd,
            env: Vec::new(),
            mode: SandboxMode::WorkspaceWrite,
            allow_network: false,
            timeout_ms: 30_000,
            max_output_bytes: 256 * 1024,
            pids_limit: DEFAULT_EPHEMERAL_PIDS_LIMIT,
            memory_bytes: Some(DEFAULT_EPHEMERAL_MEMORY_BYTES),
            nano_cpus: Some(DEFAULT_EPHEMERAL_NANO_CPUS),
            cancel: None,
        }
    }
}

/// Bounded result of an ephemeral container command execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EphemeralCommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
    pub duration_ms: u64,
    pub container_id: String,
}

/// Pure, daemon-independent container config builder enforcing hardened defaults:
/// `cap_drop: ["ALL"]`, `no-new-privileges:true`, `pids_limit`, `network_mode`,
/// bind mount `:ro`/`:rw` with `readonly_rootfs` for `ReadOnly`, and cwd containment.
pub(crate) fn build_ephemeral_container_config(
    spec: &EphemeralCommandSpec,
    ws_canon: &Path,
) -> CoreResult<Config<String>> {
    if spec.image.trim().is_empty() {
        return Err(CoreError::Tool(
            "docker sandbox image cannot be empty".into(),
        ));
    }
    if spec.cmd.is_empty() {
        return Err(CoreError::Tool(
            "docker sandbox command cannot be empty".into(),
        ));
    }

    let working_dir = resolve_container_working_dir(spec.cwd.as_deref(), ws_canon)?;
    let read_only = spec.mode == SandboxMode::ReadOnly;

    let workspace_mount = Mount {
        target: Some("/workspace".to_string()),
        source: Some(ws_canon.to_string_lossy().into_owned()),
        typ: Some(MountTypeEnum::BIND),
        read_only: Some(read_only),
        ..Default::default()
    };

    let host_config = HostConfig {
        mounts: Some(vec![workspace_mount]),
        cap_drop: Some(vec!["ALL".to_string()]),
        security_opt: Some(vec!["no-new-privileges:true".to_string()]),
        pids_limit: Some(spec.pids_limit.max(16)),
        network_mode: Some(if spec.allow_network {
            "bridge".to_string()
        } else {
            "none".to_string()
        }),
        memory: spec.memory_bytes,
        nano_cpus: spec.nano_cpus,
        readonly_rootfs: Some(read_only),
        ..Default::default()
    };

    let env = if spec.env.is_empty() {
        None
    } else {
        Some(
            spec.env
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>(),
        )
    };

    let mut labels = HashMap::new();
    labels.insert(MANAGED_LABEL.to_string(), MANAGED_VALUE.to_string());
    labels.insert(EPHEMERAL_LABEL.to_string(), "true".to_string());

    Ok(Config {
        image: Some(spec.image.clone()),
        cmd: Some(spec.cmd.clone()),
        working_dir: Some(working_dir),
        env,
        network_disabled: Some(!spec.allow_network),
        attach_stdout: Some(true),
        attach_stderr: Some(true),
        tty: Some(false),
        labels: Some(labels),
        host_config: Some(host_config),
        ..Default::default()
    })
}

fn resolve_container_working_dir(cwd: Option<&str>, ws_canon: &Path) -> CoreResult<String> {
    let Some(raw) = cwd.map(str::trim).filter(|s| !s.is_empty() && *s != ".") else {
        return Ok("/workspace".to_string());
    };
    let path = Path::new(raw);
    if path.is_absolute() {
        let canon = std::fs::canonicalize(path)
            .map_err(|_| CoreError::Tool("docker sandbox cwd must stay within workspace".into()))?;
        let rel = canon
            .strip_prefix(ws_canon)
            .map_err(|_| CoreError::Tool("docker sandbox cwd must stay within workspace".into()))?;
        let joined = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        if joined.is_empty() {
            Ok("/workspace".to_string())
        } else {
            Ok(format!("/workspace/{joined}"))
        }
    } else {
        let mut segments = Vec::new();
        for comp in path.components() {
            match comp {
                Component::Normal(seg) => segments.push(seg.to_string_lossy().into_owned()),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(CoreError::Tool(
                        "docker sandbox cwd must stay within workspace".into(),
                    ));
                }
            }
        }
        if segments.is_empty() {
            return Ok("/workspace".to_string());
        }
        let host_candidate = segments
            .iter()
            .fold(ws_canon.to_path_buf(), |acc, seg| acc.join(seg));
        let mut probe = host_candidate.as_path();
        while !probe.exists() && std::fs::symlink_metadata(probe).is_err() {
            let Some(parent) = probe.parent() else {
                return Err(CoreError::Tool(
                    "docker sandbox cwd must stay within workspace".into(),
                ));
            };
            probe = parent;
        }
        let existing_canon = std::fs::canonicalize(probe)
            .map_err(|_| CoreError::Tool("docker sandbox cwd must stay within workspace".into()))?;
        let canon_rel = existing_canon
            .strip_prefix(ws_canon)
            .map_err(|_| CoreError::Tool("docker sandbox cwd must stay within workspace".into()))?;
        let suffix = host_candidate
            .strip_prefix(probe)
            .map_err(|_| CoreError::Tool("docker sandbox cwd must stay within workspace".into()))?;
        let final_rel = canon_rel.join(suffix);
        let joined = final_rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        if joined.is_empty() {
            Ok("/workspace".to_string())
        } else {
            Ok(format!("/workspace/{joined}"))
        }
    }
}

async fn force_stop_and_remove(docker: Docker, container_id: String) {
    match docker
        .stop_container(&container_id, Some(StopContainerOptions { t: 2 }))
        .await
    {
        Ok(()) => {}
        Err(e) if is_status(&e, 304) || is_status(&e, 404) => {}
        Err(_) => {}
    }
    let _ = docker
        .remove_container(
            &container_id,
            Some(RemoveContainerOptions {
                force: true,
                v: true,
                ..Default::default()
            }),
        )
        .await;
}

/// Drop-safe guard ensuring an ephemeral container is always stopped and force-removed
/// even when the owning future is cancelled, timed out, errors, or dropped mid-flight.
struct ContainerCleanupGuard {
    docker: Docker,
    container_id: String,
    cleaned: bool,
}

impl ContainerCleanupGuard {
    fn new(docker: Docker, container_id: String) -> Self {
        Self {
            docker,
            container_id,
            cleaned: false,
        }
    }

    async fn cleanup_now(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        force_stop_and_remove(self.docker.clone(), self.container_id.clone()).await;
    }
}

impl Drop for ContainerCleanupGuard {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        self.cleaned = true;
        let docker = self.docker.clone();
        let id = self.container_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                force_stop_and_remove(docker, id).await;
            });
        }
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

fn append_bounded(dst: &mut Vec<u8>, chunk: &[u8], max_bytes: usize, truncated: &mut bool) {
    if dst.len() < max_bytes {
        let take = (max_bytes - dst.len()).min(chunk.len());
        dst.extend_from_slice(&chunk[..take]);
        if take < chunk.len() {
            *truncated = true;
        }
    } else if !chunk.is_empty() {
        *truncated = true;
    }
}

impl DockerContainerRuntime {
    /// Run a one-shot hardened ephemeral command container via `bollard`,
    /// guaranteeing stop + force-remove on normal completion, error, timeout,
    /// cancellation, or caller drop.
    pub async fn run_ephemeral_command(
        &self,
        spec: &EphemeralCommandSpec,
    ) -> CoreResult<EphemeralCommandOutput> {
        if spec
            .cancel
            .as_ref()
            .is_some_and(LoopCancellation::is_cancelled)
        {
            return Ok(EphemeralCommandOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: String::new(),
                stdout_truncated: false,
                stderr_truncated: false,
                timed_out: false,
                cancelled: true,
                duration_ms: 0,
                container_id: String::new(),
            });
        }

        let spec_owned = spec.clone();
        let config = tokio::task::spawn_blocking(move || -> CoreResult<Config<String>> {
            let ws_canon = std::fs::canonicalize(&spec_owned.workspace_root).map_err(gerr)?;
            build_ephemeral_container_config(&spec_owned, &ws_canon)
        })
        .await
        .map_err(|e| CoreError::Container(format!("docker config resolve task failed: {e}")))??;

        self.ensure_image(&spec.image).await?;

        let created = self
            .docker
            .create_container(None::<CreateContainerOptions<String>>, config)
            .await
            .map_err(gerr)?;
        let container_id = created.id;
        let mut guard = ContainerCleanupGuard::new(self.docker.clone(), container_id.clone());

        let started = Instant::now();
        if let Err(err) = self
            .docker
            .start_container(&container_id, None::<StartContainerOptions<String>>)
            .await
        {
            guard.cleanup_now().await;
            return Err(gerr(err));
        }

        let max_bytes = spec.max_output_bytes.max(1024);
        let docker_for_logs = self.docker.clone();
        let id_for_logs = container_id.clone();
        let mut log_task = tokio::spawn(async move {
            let mut stdout_buf = Vec::new();
            let mut stderr_buf = Vec::new();
            let mut stdout_truncated = false;
            let mut stderr_truncated = false;
            let mut stream = docker_for_logs.logs(
                &id_for_logs,
                Some(LogsOptions::<String> {
                    follow: true,
                    stdout: true,
                    stderr: true,
                    tail: "all".to_string(),
                    ..Default::default()
                }),
            );
            while let Some(item) = stream.next().await {
                match item {
                    Ok(LogOutput::StdOut { message }) => {
                        append_bounded(&mut stdout_buf, &message, max_bytes, &mut stdout_truncated);
                    }
                    Ok(LogOutput::StdErr { message }) => {
                        append_bounded(&mut stderr_buf, &message, max_bytes, &mut stderr_truncated);
                    }
                    Ok(LogOutput::Console { message }) => {
                        append_bounded(&mut stdout_buf, &message, max_bytes, &mut stdout_truncated);
                    }
                    Ok(LogOutput::StdIn { .. }) => {}
                    Err(_) => break,
                }
            }
            (
                String::from_utf8_lossy(&stdout_buf).into_owned(),
                String::from_utf8_lossy(&stderr_buf).into_owned(),
                stdout_truncated,
                stderr_truncated,
            )
        });

        let timeout = Duration::from_millis(spec.timeout_ms.max(100));
        let mut wait_stream = self.docker.wait_container(
            &container_id,
            Some(WaitContainerOptions {
                condition: "not-running",
            }),
        );

        let (exit_code, timed_out, cancelled) = tokio::select! {
            wait_item = wait_stream.next() => match wait_item {
                Some(Ok(resp)) => (resp.status_code as i32, false, false),
                // bollard 0.17 returns DockerContainerWaitError for non-zero exit codes.
                Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => {
                    (code as i32, false, false)
                }
                Some(Err(err)) => {
                    log_task.abort();
                    guard.cleanup_now().await;
                    return Err(gerr(err));
                }
                None => (-1, false, false),
            },
            _ = tokio::time::sleep(timeout) => {
                guard.cleanup_now().await;
                (-1, true, false)
            },
            _ = wait_for_cancel(spec.cancel.as_ref()) => {
                guard.cleanup_now().await;
                (-1, false, true)
            }
        };

        let log_grace = if timed_out || cancelled {
            Duration::from_millis(500)
        } else {
            Duration::from_secs(2)
        };
        let (stdout, stderr, stdout_truncated, stderr_truncated) =
            match tokio::time::timeout(log_grace, &mut log_task).await {
                Ok(Ok(res)) => res,
                _ => {
                    log_task.abort();
                    (String::new(), String::new(), false, false)
                }
            };

        guard.cleanup_now().await;

        Ok(EphemeralCommandOutput {
            exit_code,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            timed_out,
            cancelled,
            duration_ms: started.elapsed().as_millis() as u64,
            container_id,
        })
    }
}

/// [`SubprocessPort`] adapter backed by [`DockerContainerRuntime::run_ephemeral_command`].
#[derive(Clone)]
pub struct DockerSubprocessAdapter {
    runtime: Arc<DockerContainerRuntime>,
    image: String,
}

impl DockerSubprocessAdapter {
    pub fn new(runtime: Arc<DockerContainerRuntime>, image: impl Into<String>) -> Self {
        Self {
            runtime,
            image: image.into(),
        }
    }
}

#[async_trait]
impl SubprocessPort for DockerSubprocessAdapter {
    async fn run(&self, req: SubprocessRequest) -> CoreResult<SubprocessOutput> {
        let mut cmd = Vec::with_capacity(req.args.len() + 1);
        cmd.push(req.program);
        cmd.extend(req.args);

        let mut spec =
            EphemeralCommandSpec::new(&self.image, PathBuf::from(&req.workspace_root), cmd);
        spec.cwd = req.cwd;
        spec.env = req.extra_env.into_iter().collect();
        spec.mode = req.mode;
        spec.allow_network = req.allow_network;
        spec.timeout_ms = req.timeout_ms;
        spec.max_output_bytes = req.max_output_bytes;
        spec.cancel = req.cancel;

        let out = self.runtime.run_ephemeral_command(&spec).await?;
        let denial = if !out.timed_out
            && !out.cancelled
            && req.mode == SandboxMode::ReadOnly
            && out.exit_code != 0
            && out
                .stderr
                .to_ascii_lowercase()
                .contains("read-only file system")
        {
            Some(SandboxDenialClass::PolicyDenied {
                backend: "docker".to_string(),
                matched_signature: "read-only file system".to_string(),
            })
        } else {
            None
        };

        Ok(SubprocessOutput {
            exit_code: out.exit_code,
            stdout: out.stdout,
            stderr: out.stderr,
            stdout_truncated: out.stdout_truncated,
            stderr_truncated: out.stderr_truncated,
            timed_out: out.timed_out,
            cancelled: out.cancelled,
            duration_ms: out.duration_ms,
            backend: format!("docker:{}", self.image),
            denial,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ephemeral_config_enforces_hardening_and_sandbox_modes() {
        let ws = tempfile::tempdir().unwrap();
        let ws_canon = std::fs::canonicalize(ws.path()).unwrap();

        let ro_spec = EphemeralCommandSpec {
            mode: SandboxMode::ReadOnly,
            allow_network: false,
            ..EphemeralCommandSpec::new("alpine:3.20", &ws_canon, vec!["ls".into()])
        };
        let ro_cfg = build_ephemeral_container_config(&ro_spec, &ws_canon).unwrap();
        assert_eq!(ro_cfg.working_dir.as_deref(), Some("/workspace"));
        assert_eq!(ro_cfg.network_disabled, Some(true));
        let labels = ro_cfg.labels.as_ref().unwrap();
        assert_eq!(
            labels.get("agistack.managed").map(String::as_str),
            Some("true")
        );
        assert_eq!(
            labels.get("agistack.ephemeral").map(String::as_str),
            Some("true")
        );
        let hc = ro_cfg.host_config.as_ref().unwrap();
        assert_eq!(hc.cap_drop.as_deref(), Some(&["ALL".to_string()][..]));
        assert_eq!(
            hc.security_opt.as_deref(),
            Some(&["no-new-privileges:true".to_string()][..])
        );
        assert_eq!(hc.pids_limit, Some(DEFAULT_EPHEMERAL_PIDS_LIMIT));
        assert_eq!(hc.network_mode.as_deref(), Some("none"));
        assert_eq!(hc.readonly_rootfs, Some(true));
        assert_eq!(hc.memory, Some(DEFAULT_EPHEMERAL_MEMORY_BYTES));
        assert_eq!(hc.nano_cpus, Some(DEFAULT_EPHEMERAL_NANO_CPUS));
        let mounts = hc.mounts.as_ref().unwrap();
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].typ, Some(MountTypeEnum::BIND));
        assert_eq!(mounts[0].target.as_deref(), Some("/workspace"));
        assert_eq!(mounts[0].read_only, Some(true));

        let rw_spec = EphemeralCommandSpec {
            mode: SandboxMode::WorkspaceWrite,
            allow_network: true,
            cwd: Some("sub/dir".into()),
            ..EphemeralCommandSpec::new("alpine:3.20", &ws_canon, vec!["sh".into()])
        };
        let rw_cfg = build_ephemeral_container_config(&rw_spec, &ws_canon).unwrap();
        assert_eq!(rw_cfg.working_dir.as_deref(), Some("/workspace/sub/dir"));
        assert_eq!(rw_cfg.network_disabled, Some(false));
        let rw_hc = rw_cfg.host_config.as_ref().unwrap();
        assert_eq!(rw_hc.network_mode.as_deref(), Some("bridge"));
        assert_eq!(rw_hc.readonly_rootfs, Some(false));
        assert_eq!(rw_hc.mounts.as_ref().unwrap()[0].read_only, Some(false));
    }

    #[test]
    fn ephemeral_config_rejects_cwd_traversal_outside_workspace() {
        let ws = tempfile::tempdir().unwrap();
        let ws_canon = std::fs::canonicalize(ws.path()).unwrap();

        for bad_cwd in ["../etc", "sub/../../escape", "/etc"] {
            let mut spec = EphemeralCommandSpec::new("alpine:3.20", &ws_canon, vec!["pwd".into()]);
            spec.cwd = Some(bad_cwd.to_string());
            let err = build_ephemeral_container_config(&spec, &ws_canon).unwrap_err();
            assert!(
                err.to_string().contains("must stay within workspace"),
                "expected traversal rejection for {bad_cwd}, got {err}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn ephemeral_config_rejects_relative_symlink_cwd_escape_with_zero_container_creates() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tokio::net::TcpListener;

        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws.path().join("real_sub")).unwrap();
        let ws_canon = std::fs::canonicalize(ws.path()).unwrap();

        std::os::unix::fs::symlink(outside.path(), ws_canon.join("link_out")).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("missing"),
            ws_canon.join("dangling_link"),
        )
        .unwrap();
        std::os::unix::fs::symlink(ws_canon.join("real_sub"), ws_canon.join("link_in")).unwrap();

        let mut ok_spec = EphemeralCommandSpec::new("alpine:3.20", &ws_canon, vec!["pwd".into()]);
        ok_spec.cwd = Some("link_in".into());
        let ok_cfg = build_ephemeral_container_config(&ok_spec, &ws_canon).unwrap();
        assert_eq!(ok_cfg.working_dir.as_deref(), Some("/workspace/real_sub"));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let server_task = tokio::spawn(async move {
            while let Ok((_stream, _)) = listener.accept().await {
                hits_bg.fetch_add(1, Ordering::SeqCst);
            }
        });

        let docker =
            Docker::connect_with_http(&format!("http://{addr}"), 5, bollard::API_DEFAULT_VERSION)
                .unwrap();
        let runtime = DockerContainerRuntime {
            docker,
            image_pull_policy: crate::ImagePullPolicy::Never,
        };

        for bad_cwd in ["link_out", "link_out/nested", "dangling_link"] {
            let mut spec = EphemeralCommandSpec::new("alpine:3.20", &ws_canon, vec!["pwd".into()]);
            spec.cwd = Some(bad_cwd.to_string());
            let err = runtime.run_ephemeral_command(&spec).await.unwrap_err();
            assert!(
                err.to_string().contains("must stay within workspace"),
                "expected cwd escape rejection for {bad_cwd}, got {err}"
            );
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            0,
            "rejected relative symlink cwds must trigger 0 docker daemon connections"
        );
        server_task.abort();
    }
}
