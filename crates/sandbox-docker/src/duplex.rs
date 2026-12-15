//! Interactive, ephemeral stdin/stdout sessions. No host bind mounts or host
//! path arguments. A trusted image receives an isolated workspace snapshot.
mod snapshot;

use agistack_core::{CoreError, CoreResult};
use bollard::container::{
    AttachContainerOptions, AttachContainerResults, Config, CreateContainerOptions,
    DownloadFromContainerOptions, ListContainersOptions, LogOutput, StartContainerOptions,
    StopContainerOptions, UploadToContainerOptions,
};
use bollard::models::{HostConfig, HostConfigLogConfig};
use bollard::Docker;
use futures::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;

use super::ephemeral::{force_stop_and_remove, ContainerCleanupGuard};
use super::{gerr, is_status, DockerContainerRuntime, MANAGED_LABEL, MANAGED_VALUE};
pub use snapshot::TextFiles;

const DUPLEX: &str = "agistack.duplex.v1";
const EXPIRES: &str = "agistack.duplex.expires";
const MAX_IO: usize = 1024 * 1024;
const TOTAL_IO: usize = 16 * MAX_IO;

pub struct DuplexSpec {
    /// Pinned by image ID after inspecting the provisioned tag.
    pub image_id: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub network: bool,
    pub writable: bool,
    pub files: TextFiles,
    pub timeout_ms: u64,
    pub pids_limit: i64,
    pub memory_bytes: i64,
    pub nano_cpus: i64,
}

fn epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn failed() -> CoreError {
    CoreError::Container("duplex sandbox unavailable".into())
}

impl DockerContainerRuntime {
    pub async fn duplex_image_id(&self, image: &str) -> CoreResult<String> {
        let info = self.docker.inspect_image(image).await.map_err(gerr)?;
        // Do not permit a Dockerfile VOLUME to overlay the snapshot.
        if info
            .config
            .and_then(|cfg| cfg.volumes)
            .is_some_and(|v| !v.is_empty())
        {
            return Err(failed());
        }
        info.id.ok_or_else(failed)
    }

    /// Lease deadlines are immutable upper bounds, including on host restart.
    /// Unrelated containers, live leases and missing/malformed labels are skipped.
    pub async fn reap_expired_duplex(&self) -> CoreResult<usize> {
        let filters = HashMap::from([(
            "label".to_owned(),
            vec![
                format!("{MANAGED_LABEL}={MANAGED_VALUE}"),
                format!("{DUPLEX}=true"),
            ],
        )]);
        let list = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters,
                ..Default::default()
            }))
            .await
            .map_err(gerr)?;
        let mut count = 0;
        for item in list {
            let (Some(labels), Some(id)) = (item.labels, item.id) else {
                continue;
            };
            let owned = item.names.unwrap_or_default().iter().any(|name| {
                name.trim_start_matches('/')
                    .strip_prefix("agistack-duplex-")
                    .is_some_and(|suffix| uuid::Uuid::parse_str(suffix).is_ok())
            });
            if owned
                && labels
                    .get(MANAGED_LABEL)
                    .is_some_and(|v| v == MANAGED_VALUE)
                && labels.get(DUPLEX).is_some_and(|v| v == "true")
                && labels
                    .get(EXPIRES)
                    .and_then(|v| v.parse::<u64>().ok())
                    .is_some_and(|t| t > 0 && t <= epoch_ms())
            {
                force_stop_and_remove(self.docker.clone(), id, 0).await;
                count += 1;
            }
        }
        Ok(count)
    }

    fn duplex_config(&self, spec: &DuplexSpec, expires: u64) -> CoreResult<Config<String>> {
        if !spec.image_id.starts_with("sha256:")
            || spec.command.trim().is_empty()
            || !(1..=86_400_000).contains(&spec.timeout_ms)
        {
            return Err(failed());
        }
        self.hardening.validate()?;
        let memory = spec
            .memory_bytes
            .clamp(16 * 1024 * 1024, super::DEFAULT_EPHEMERAL_MEMORY_BYTES);
        let host_config = HostConfig {
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges:true".into()]),
            pids_limit: Some(spec.pids_limit.clamp(16, self.hardening.pids_limit)),
            memory: Some(memory),
            memory_swap: Some(memory),
            nano_cpus: Some(
                spec.nano_cpus
                    .clamp(1_000_000, super::DEFAULT_EPHEMERAL_NANO_CPUS),
            ),
            network_mode: Some(if spec.network { "bridge" } else { "none" }.into()),
            log_config: Some(HostConfigLogConfig {
                typ: Some("none".into()),
                ..Default::default()
            }),
            tmpfs: Some(HashMap::from([(
                "/tmp".into(),
                "rw,nosuid,nodev,size=64m,mode=1777".into(),
            )])),
            ..Default::default()
        };
        Ok(Config {
            image: Some(spec.image_id.clone()),
            entrypoint: Some(vec![spec.command.clone()]),
            cmd: Some(spec.args.clone()),
            user: Some("65532:65532".into()),
            env: Some(spec.env.clone()),
            working_dir: Some("/workspace".into()),
            open_stdin: Some(true),
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(false),
            network_disabled: Some(!spec.network),
            host_config: Some(host_config),
            labels: Some(HashMap::from([
                (MANAGED_LABEL.into(), MANAGED_VALUE.into()),
                (DUPLEX.into(), "true".into()),
                (EXPIRES.into(), expires.to_string()),
            ])),
            ..Default::default()
        })
    }

    async fn verify_empty_workspace(&self, id: &str) -> CoreResult<()> {
        let mut archive = self.docker.download_from_container(
            id,
            Some(DownloadFromContainerOptions { path: "/workspace" }),
        );
        let mut bytes = vec![];
        while let Some(part) = archive.next().await {
            let data = match part {
                Ok(data) => data,
                Err(e) if bytes.is_empty() && is_status(&e, 404) => return Ok(()),
                Err(_) => return Err(failed()),
            };
            if bytes.len() + data.len() > 64 * 1024 {
                return Err(failed());
            }
            bytes.extend_from_slice(&data);
        }
        snapshot::verify_empty(&bytes)
    }

    pub async fn open_duplex(&self, spec: DuplexSpec) -> CoreResult<DockerDuplex> {
        let bytes = snapshot::pack(&spec.files, spec.writable)?;
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(spec.timeout_ms.min(86_400_000));
        let config = self.duplex_config(
            &spec,
            epoch_ms()
                .saturating_add(spec.timeout_ms)
                .saturating_add(5000),
        )?;
        let name = format!("agistack-duplex-{}", uuid::Uuid::new_v4());
        let mut cleanup = ContainerCleanupGuard::new(self.docker.clone(), name.clone(), 0);
        let opts = CreateContainerOptions {
            name,
            platform: None,
        };
        let created = self
            .docker
            .create_container(Some(opts), config)
            .await
            .map_err(gerr)?;
        let id = created.id;
        cleanup.bind_id(id.clone());
        self.verify_empty_workspace(&id).await?;
        self.docker
            .upload_to_container(
                &id,
                Some(UploadToContainerOptions {
                    path: "/",
                    no_overwrite_dir_non_dir: "true",
                }),
                bytes.into(),
            )
            .await
            .map_err(gerr)?;
        // Attach before start so a peer cannot race its startup greeting.
        let pipes = self
            .docker
            .attach_container(
                &id,
                Some(AttachContainerOptions::<String> {
                    stdin: Some(true),
                    stdout: Some(true),
                    stderr: Some(true),
                    stream: Some(true),
                    ..Default::default()
                }),
            )
            .await
            .map_err(gerr)?;
        self.docker
            .start_container(&id, None::<StartContainerOptions<String>>)
            .await
            .map_err(gerr)?;
        let (interrupt, mut rx) = watch::channel(false);
        let monitor_docker = self.docker.clone();
        let monitor_id = id.clone();
        let watchdog = tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => (),
                _ = rx.changed() => (),
            }
            force_stop_and_remove(monitor_docker, monitor_id, 0).await;
        });
        Ok(DockerDuplex {
            pipes,
            id,
            docker: self.docker.clone(),
            cleanup,
            interrupt,
            watchdog,
            remaining: TOTAL_IO,
        })
    }
}

pub struct DockerDuplex {
    pipes: AttachContainerResults,
    pub id: String,
    docker: Docker,
    cleanup: ContainerCleanupGuard,
    interrupt: watch::Sender<bool>,
    watchdog: tokio::task::JoinHandle<()>,
    remaining: usize,
}

impl DockerDuplex {
    pub fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        let interrupt = self.interrupt.clone();
        Arc::new(move || {
            interrupt.send_replace(true);
        })
    }

    pub async fn send(&mut self, data: &[u8]) -> CoreResult<()> {
        if data.len() > MAX_IO {
            return Err(failed());
        }
        self.remaining = self.remaining.checked_sub(data.len()).ok_or_else(failed)?;
        self.pipes.input.write_all(data).await.map_err(gerr)?;
        self.pipes.input.flush().await.map_err(gerr)
    }

    pub async fn receive(&mut self) -> CoreResult<Option<Vec<u8>>> {
        while let Some(item) = self.pipes.output.next().await {
            let chunk = item.map_err(gerr)?;
            self.remaining = self
                .remaining
                .checked_sub(chunk.as_ref().len())
                .ok_or_else(failed)?;
            if let LogOutput::StdOut { message } = chunk {
                if message.len() > MAX_IO {
                    return Err(failed());
                }
                return Ok(Some(message.to_vec()));
            }
        }
        Ok(None)
    }

    async fn collect_snapshot(&mut self) -> CoreResult<TextFiles> {
        // The peer must be quiescent before any byte of the diff is read.
        match self
            .docker
            .stop_container(&self.id, Some(StopContainerOptions { t: 0 }))
            .await
        {
            Ok(()) => (),
            Err(e) if is_status(&e, 304) => (),
            Err(e) => return Err(gerr(e)),
        }
        let mut stream = self.docker.download_from_container(
            &self.id,
            Some(DownloadFromContainerOptions { path: "/workspace" }),
        );
        let mut bytes = Vec::new();
        while let Some(data) = stream.next().await {
            let data = data.map_err(gerr)?;
            if bytes.len() + data.len() > snapshot::MAX_STREAM {
                return Err(failed());
            }
            bytes.extend_from_slice(&data);
        }
        snapshot::unpack(&bytes)
    }

    pub async fn close(&mut self, collect: bool) -> CoreResult<TextFiles> {
        let result = if collect {
            self.collect_snapshot().await
        } else {
            Ok(TextFiles::new())
        };
        self.cleanup.cleanup_now().await;
        self.watchdog.abort();
        result
    }
}

impl Drop for DockerDuplex {
    fn drop(&mut self) {
        self.watchdog.abort();
    }
}

#[cfg(test)]
mod tests;
