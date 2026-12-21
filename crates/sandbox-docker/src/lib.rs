//! `agistack-sandbox-docker`: the **production sandbox-provisioning** adapter
//! behind the [`ContainerRuntime`] port (F9, `10-production-migration.md` §3).
//!
//! [`DockerContainerRuntime`] drives a real Docker daemon over the local socket
//! (`bollard`) to create/start/stop/remove the isolated containers that host a
//! remote MCP [`ToolHost`](agistack_core::ports::ToolHost). It is the Rust
//! re-expression of the Python `MCPSandboxAdapter` container lifecycle.
//!
//! **Server-only.** `bollard` pulls in the hyper + tokio HTTP stack, so — exactly
//! like `adapters-postgres` / `adapters-redis` / `adapters-s3` — it never enters
//! the core/wasm path (ADR-0001). The core only ever sees `dyn ContainerRuntime`;
//! the in-memory sibling [`InMemoryContainerRuntime`](agistack_adapters_mem) is
//! the browser/device tier and the state-machine conformance oracle.
//!
//! Every container this adapter creates carries a managed label
//! (`agistack.managed=true`) so [`list`](DockerContainerRuntime::list) only ever
//! returns containers this layer owns, never unrelated host containers.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};

use async_trait::async_trait;
use bollard::container::{
    Config, CreateContainerOptions, InspectContainerOptions, ListContainersOptions,
    RemoveContainerOptions, StartContainerOptions, StopContainerOptions,
};
use bollard::image::CreateImageOptions;
use bollard::models::{
    ContainerStateStatusEnum, HostConfig, Mount, MountPointTypeEnum, MountTypeEnum,
    PortBinding as DockerPortBinding, Volume,
};
use bollard::volume::{CreateVolumeOptions, RemoveVolumeOptions};
use bollard::Docker;
use futures::StreamExt;
use serde::{Deserialize, Serialize};

use agistack_core::ports::{
    ContainerRuntime, ContainerSpec, ContainerState, ContainerStatus, CoreError, CoreResult,
    NamedVolumeMount, PortBinding,
};

pub mod archive;
pub mod duplex;
pub mod ephemeral;
pub mod exec;
pub use archive::{pack_single_file_tar, unpack_single_file_tar, DEFAULT_MAX_ARCHIVE_FILE_BYTES};
pub use ephemeral::{
    DockerSubprocessAdapter, EphemeralCommandOutput, EphemeralCommandSpec,
    DEFAULT_EPHEMERAL_MEMORY_BYTES, DEFAULT_EPHEMERAL_NANO_CPUS, DEFAULT_EPHEMERAL_PIDS_LIMIT,
};
pub use exec::{DockerExecOutput, DockerExecSpec};

/// Label stamped on every managed container so `list` scopes to this layer's
/// fleet rather than the whole host.
pub(crate) const MANAGED_LABEL: &str = "agistack.managed";
pub(crate) const MANAGED_VALUE: &str = "true";

/// Configurable Docker container hardening policy derived from `profiles/*.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DockerHardeningPolicy {
    pub cap_drop: Vec<String>,
    pub no_new_privileges: bool,
    pub pids_limit: i64,
    pub bind_loopback_only: bool,
}

impl Default for DockerHardeningPolicy {
    fn default() -> Self {
        Self {
            cap_drop: vec!["ALL".to_string()],
            no_new_privileges: true,
            pids_limit: DEFAULT_PIDS_LIMIT,
            bind_loopback_only: true,
        }
    }
}

impl DockerHardeningPolicy {
    pub fn validate(&self) -> CoreResult<()> {
        if !(16..=65_536).contains(&self.pids_limit) {
            return Err(CoreError::Container(format!(
                "docker pids_limit {} out of bounds (expected 16..=65536)",
                self.pids_limit
            )));
        }
        Ok(())
    }
}

/// [`ContainerRuntime`] backed by a live Docker daemon via `bollard`.
#[derive(Clone)]
pub struct DockerContainerRuntime {
    pub(crate) docker: Docker,
    pub(crate) image_pull_policy: ImagePullPolicy,
    pub(crate) hardening: DockerHardeningPolicy,
}

/// Server-only image acquisition policy for the Docker sandbox adapter.
///
/// This stays out of the portable [`ContainerRuntime`] port because browser,
/// device and wasm tiers must not learn Docker daemon semantics.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImagePullPolicy {
    /// Never contact a registry. Container creation fails if the image is absent.
    Never,
    /// Pull only when `inspect_image` says the configured image is missing.
    IfMissing,
    /// Pull before every container create.
    Always,
}

impl ImagePullPolicy {
    /// Parse deployment-friendly values used by env vars and runbooks.
    pub fn parse(raw: &str) -> Option<Self> {
        let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
        match normalized.as_str() {
            "never" | "false" | "0" | "off" | "no" => Some(Self::Never),
            "missing" | "if-missing" | "true" | "1" | "on" | "yes" => Some(Self::IfMissing),
            "always" => Some(Self::Always),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::IfMissing => "if_missing",
            Self::Always => "always",
        }
    }
}

impl std::fmt::Display for ImagePullPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

pub(crate) fn gerr<E: std::fmt::Display>(e: E) -> CoreError {
    CoreError::Container(e.to_string())
}

pub(crate) fn is_status(e: &bollard::errors::Error, code: u16) -> bool {
    matches!(
        e,
        bollard::errors::Error::DockerResponseServerError { status_code, .. } if *status_code == code
    )
}

fn parse_port_key(key: &str) -> Option<u16> {
    let (port, proto) = key.split_once('/')?;
    if proto != "tcp" {
        return None;
    }
    port.parse::<u16>().ok()
}

impl DockerContainerRuntime {
    /// Connect to the local Docker daemon (honoring `DOCKER_HOST`, else the
    /// default socket) and verify it is reachable with a `ping`.
    pub async fn connect() -> CoreResult<Self> {
        Self::connect_with_image_pull_policy(ImagePullPolicy::Never).await
    }

    /// Connect with an explicit image pull policy. Production server wiring uses
    /// this to make cold hosts self-heal by pulling sandbox images without
    /// changing the core `ContainerRuntime` contract.
    pub async fn connect_with_image_pull_policy(
        image_pull_policy: ImagePullPolicy,
    ) -> CoreResult<Self> {
        let docker = Docker::connect_with_local_defaults().map_err(gerr)?;
        docker.ping().await.map_err(gerr)?;
        Ok(Self {
            docker,
            image_pull_policy,
            hardening: DockerHardeningPolicy::default(),
        })
    }

    /// Connect directly to an explicit Unix domain socket path without mutating process-wide
    /// `DOCKER_HOST`.
    #[cfg(unix)]
    pub async fn connect_unix(socket_path: &str) -> CoreResult<Self> {
        let docker = Docker::connect_with_unix(socket_path, 120, bollard::API_DEFAULT_VERSION)
            .map_err(gerr)?;
        docker.ping().await.map_err(gerr)?;
        Ok(Self {
            docker,
            image_pull_policy: ImagePullPolicy::Never,
            hardening: DockerHardeningPolicy::default(),
        })
    }

    /// Inspect a managed container to discover any attached `agistack-sbx-ws-*` named workspace
    /// volumes and their required ownership labels. Refuses to inspect/reclaim volumes on
    /// unmanaged containers.
    pub async fn inspect_managed_workspace_volumes(
        &self,
        container_id: &str,
    ) -> CoreResult<Vec<(String, Vec<(String, String)>)>> {
        let info = match self
            .docker
            .inspect_container(container_id, None::<InspectContainerOptions>)
            .await
        {
            Ok(info) => info,
            Err(e) if is_status(&e, 404) => return Ok(Vec::new()),
            Err(e) => return Err(gerr(e)),
        };

        let labels = info.config.as_ref().and_then(|c| c.labels.as_ref());
        let is_managed = labels
            .and_then(|l| l.get(MANAGED_LABEL))
            .is_some_and(|v| v == MANAGED_VALUE);
        if !is_managed {
            return Ok(Vec::new());
        }

        let sandbox_name = labels
            .and_then(|l| l.get("agistack.sandbox_name"))
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut required_labels = vec![(MANAGED_LABEL.to_string(), MANAGED_VALUE.to_string())];
        if let Some(name) = sandbox_name {
            required_labels.push(("agistack.sandbox_name".to_string(), name.to_string()));
        }

        let mut vol_names: Vec<String> = Vec::new();
        let push_unique = |out: &mut Vec<String>, name: &str| {
            if name.starts_with("agistack-sbx-ws-") && !out.iter().any(|v| v == name) {
                out.push(name.to_string());
            }
        };

        if let Some(mounts) = info.mounts.as_ref() {
            for m in mounts {
                if m.typ == Some(MountPointTypeEnum::VOLUME) {
                    if let Some(name) = m.name.as_deref() {
                        push_unique(&mut vol_names, name);
                    }
                }
            }
        }
        if let Some(hc_mounts) = info.host_config.as_ref().and_then(|hc| hc.mounts.as_ref()) {
            for m in hc_mounts {
                if m.typ == Some(MountTypeEnum::VOLUME) {
                    if let Some(src) = m.source.as_deref() {
                        push_unique(&mut vol_names, src);
                    }
                }
            }
        }
        if vol_names.is_empty() {
            if let Some(suffix) = sandbox_name.and_then(|n| n.strip_prefix("agistack-sbx-")) {
                if !suffix.is_empty() {
                    push_unique(&mut vol_names, &format!("agistack-sbx-ws-{suffix}"));
                }
            }
        }

        Ok(vol_names
            .into_iter()
            .map(|name| (name, required_labels.clone()))
            .collect())
    }

    pub fn with_hardening(mut self, hardening: DockerHardeningPolicy) -> Self {
        self.hardening = hardening;
        self
    }

    pub fn hardening(&self) -> &DockerHardeningPolicy {
        &self.hardening
    }

    /// Probe whether an image is already known to the daemon.
    pub async fn has_image(&self, image: &str) -> CoreResult<bool> {
        match self.docker.inspect_image(image).await {
            Ok(_) => Ok(true),
            Err(e) if is_status(&e, 404) => Ok(false),
            Err(e) => Err(gerr(e)),
        }
    }

    pub(crate) async fn ensure_image(&self, image: &str) -> CoreResult<()> {
        match self.image_pull_policy {
            ImagePullPolicy::Never => Ok(()),
            ImagePullPolicy::IfMissing if self.has_image(image).await? => Ok(()),
            ImagePullPolicy::IfMissing | ImagePullPolicy::Always => self.pull_image(image).await,
        }
    }

    async fn pull_image(&self, image: &str) -> CoreResult<()> {
        let options = CreateImageOptions::<String> {
            from_image: image.to_string(),
            ..Default::default()
        };
        let mut stream = self.docker.create_image(Some(options), None, None);
        while let Some(item) = stream.next().await {
            item.map_err(gerr)?;
        }
        Ok(())
    }

    fn validate_volume_labels(volume: &Volume, mount: &NamedVolumeMount) -> CoreResult<()> {
        if mount
            .labels
            .iter()
            .all(|(key, value)| volume.labels.get(key) == Some(value))
        {
            return Ok(());
        }
        Err(CoreError::Container(format!(
            "named volume {} has mismatched ownership labels",
            mount.name
        )))
    }

    async fn ensure_named_volume(&self, mount: &NamedVolumeMount) -> CoreResult<()> {
        let volume = match self.docker.inspect_volume(&mount.name).await {
            Ok(volume) => volume,
            Err(error) if is_status(&error, 404) => {
                let labels = mount.labels.iter().cloned().collect();
                self.docker
                    .create_volume(CreateVolumeOptions {
                        name: mount.name.clone(),
                        driver: "local".to_string(),
                        driver_opts: HashMap::new(),
                        labels,
                    })
                    .await
                    .map_err(gerr)?
            }
            Err(error) => return Err(gerr(error)),
        };
        Self::validate_volume_labels(&volume, mount)
    }
}

pub const DEFAULT_PIDS_LIMIT: i64 = 512;
const DEFAULT_HOST_BIND_IP: &str = "127.0.0.1";

fn normalize_loopback_bind_ip(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(DEFAULT_HOST_BIND_IP.to_string());
    }
    let ip: IpAddr = if let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        // Brackets are valid strictly for a single IPv6 literal such as "[::1]".
        IpAddr::V6(inner.parse::<Ipv6Addr>().ok()?)
    } else {
        trimmed.parse::<IpAddr>().ok()?
    };
    ip.is_loopback().then(|| ip.to_string())
}

/// Build a hardened Docker container configuration from a portable [`ContainerSpec`]
/// using [`DockerHardeningPolicy::default`].
pub fn build_container_config(spec: &ContainerSpec) -> CoreResult<Config<String>> {
    build_container_config_with_policy(spec, &DockerHardeningPolicy::default())
}

/// Build a hardened Docker container configuration enforcing an explicit [`DockerHardeningPolicy`]:
/// - rejects non-loopback host port bindings (`0.0.0.0`, `::`, public IPs, hostnames, malformed brackets)
///   when `bind_loopback_only` is true, and emits canonical numeric loopback IPs,
/// - applies configured `cap_drop`, `no-new-privileges:true`, and `pids_limit`.
pub fn build_container_config_with_policy(
    spec: &ContainerSpec,
    policy: &DockerHardeningPolicy,
) -> CoreResult<Config<String>> {
    policy.validate()?;

    let mut labels: HashMap<String, String> = spec
        .labels
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    labels.insert(MANAGED_LABEL.to_string(), MANAGED_VALUE.to_string());

    let env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();

    let mut exposed_ports: HashMap<String, HashMap<(), ()>> = HashMap::new();
    let mut port_bindings: HashMap<String, Option<Vec<DockerPortBinding>>> = HashMap::new();
    for binding in &spec.ports {
        let raw_ip = binding
            .host_ip
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_HOST_BIND_IP);
        let final_host_ip = if policy.bind_loopback_only {
            normalize_loopback_bind_ip(raw_ip).ok_or_else(|| {
                CoreError::Container(format!(
                    "non-loopback container port binding '{raw_ip}' is rejected by bind_loopback_only policy"
                ))
            })?
        } else {
            raw_ip.to_string()
        };
        let key = format!("{}/tcp", binding.container_port);
        exposed_ports.insert(key.clone(), HashMap::new());
        port_bindings.insert(
            key,
            Some(vec![DockerPortBinding {
                host_ip: Some(final_host_ip),
                host_port: Some(binding.host_port.to_string()),
            }]),
        );
    }
    let mounts: Vec<Mount> = spec
        .named_volumes
        .iter()
        .map(|mount| Mount {
            target: Some(mount.container_path.clone()),
            source: Some(mount.name.clone()),
            typ: Some(MountTypeEnum::VOLUME),
            read_only: Some(mount.read_only),
            ..Default::default()
        })
        .collect();

    let mut security_opt = Vec::new();
    if policy.no_new_privileges {
        security_opt.push("no-new-privileges:true".to_string());
    }
    if let Some(profile) = &spec.seccomp_profile {
        security_opt.push(format!("seccomp={profile}"));
    }

    let cap_drop = (!policy.cap_drop.is_empty()).then(|| policy.cap_drop.clone());

    if let Some(mem) = spec.memory_bytes {
        if mem < 16 * 1024 * 1024 {
            return Err(CoreError::Container(
                "docker memory_bytes must be at least 16 MiB".into(),
            ));
        }
    }
    if let Some(cpus) = spec.nano_cpus {
        if cpus < 1_000_000 {
            return Err(CoreError::Container(
                "docker nano_cpus must be at least 1_000_000".into(),
            ));
        }
    }

    let network_mode = spec
        .network_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let network_disabled = network_mode
        .as_deref()
        .is_some_and(|m| m.eq_ignore_ascii_case("none"))
        .then_some(true);

    let mounts_tmp_directly = spec
        .named_volumes
        .iter()
        .any(|m| m.container_path.trim_end_matches('/') == "/tmp");
    let tmpfs = if spec.readonly_rootfs && !mounts_tmp_directly {
        Some(HashMap::from([(
            "/tmp".to_string(),
            "rw,nosuid,nodev,size=64m,mode=1777".to_string(),
        )]))
    } else {
        None
    };

    let host_config = Some(HostConfig {
        port_bindings: if port_bindings.is_empty() {
            None
        } else {
            Some(port_bindings)
        },
        mounts: if mounts.is_empty() {
            None
        } else {
            Some(mounts)
        },
        shm_size: spec.shm_size_bytes,
        network_mode,
        memory: spec.memory_bytes,
        memory_swap: spec.memory_bytes,
        nano_cpus: spec.nano_cpus,
        readonly_rootfs: Some(spec.readonly_rootfs),
        tmpfs,
        cap_drop,
        security_opt: if security_opt.is_empty() {
            None
        } else {
            Some(security_opt)
        },
        pids_limit: Some(policy.pids_limit),
        ..Default::default()
    });

    Ok(Config {
        image: Some(spec.image.clone()),
        cmd: spec.cmd.clone(),
        env: if env.is_empty() { None } else { Some(env) },
        labels: Some(labels),
        network_disabled,
        exposed_ports: if exposed_ports.is_empty() {
            None
        } else {
            Some(exposed_ports)
        },
        host_config,
        ..Default::default()
    })
}

#[async_trait]
impl ContainerRuntime for DockerContainerRuntime {
    async fn create(&self, spec: &ContainerSpec) -> CoreResult<String> {
        let config = build_container_config_with_policy(spec, &self.hardening)?;
        self.ensure_image(&spec.image).await?;
        for mount in &spec.named_volumes {
            self.ensure_named_volume(mount).await?;
        }

        let resp = self
            .docker
            .create_container(None::<CreateContainerOptions<String>>, config)
            .await
            .map_err(gerr)?;
        Ok(resp.id)
    }

    async fn start(&self, id: &str) -> CoreResult<()> {
        self.docker
            .start_container(id, None::<StartContainerOptions<String>>)
            .await
            .map_err(gerr)?;
        Ok(())
    }

    async fn status(&self, id: &str) -> CoreResult<Option<ContainerStatus>> {
        match self
            .docker
            .inspect_container(id, None::<InspectContainerOptions>)
            .await
        {
            Ok(info) => {
                let state = info.state;
                let running = state.as_ref().and_then(|s| s.running).unwrap_or(false);
                let status_enum = state.as_ref().and_then(|s| s.status);
                let exit_code = state.as_ref().and_then(|s| s.exit_code);
                let mut ports = Vec::new();
                if let Some(network) = info.network_settings {
                    if let Some(port_map) = network.ports {
                        for (key, bindings) in port_map {
                            let Some(container_port) = parse_port_key(&key) else {
                                continue;
                            };
                            let Some(bindings) = bindings else {
                                continue;
                            };
                            for binding in bindings {
                                let Some(host_port) = binding
                                    .host_port
                                    .as_deref()
                                    .and_then(|raw| raw.parse::<u16>().ok())
                                else {
                                    continue;
                                };
                                ports.push(PortBinding {
                                    container_port,
                                    host_port,
                                    host_ip: binding.host_ip,
                                });
                            }
                        }
                    }
                }
                ports.sort_by_key(|binding| (binding.container_port, binding.host_port));
                let mapped = match status_enum {
                    Some(ContainerStateStatusEnum::CREATED) => ContainerState::Created,
                    Some(ContainerStateStatusEnum::RUNNING) => ContainerState::Running,
                    Some(ContainerStateStatusEnum::EXITED) => ContainerState::Exited,
                    _ if running => ContainerState::Running,
                    _ => ContainerState::Unknown,
                };
                Ok(Some(ContainerStatus {
                    id: info.id.unwrap_or_else(|| id.to_string()),
                    state: mapped,
                    running,
                    exit_code,
                    ports,
                }))
            }
            Err(e) if is_status(&e, 404) => Ok(None),
            Err(e) => Err(gerr(e)),
        }
    }

    async fn stop(&self, id: &str) -> CoreResult<()> {
        match self
            .docker
            .stop_container(id, Some(StopContainerOptions { t: 5 }))
            .await
        {
            Ok(()) => Ok(()),
            // 304 = already stopped, 404 = gone — both a no-op success.
            Err(e) if is_status(&e, 304) || is_status(&e, 404) => Ok(()),
            Err(e) => Err(gerr(e)),
        }
    }

    async fn remove(&self, id: &str) -> CoreResult<()> {
        let opts = RemoveContainerOptions {
            force: true,
            ..Default::default()
        };
        match self.docker.remove_container(id, Some(opts)).await {
            Ok(()) => Ok(()),
            Err(e) if is_status(&e, 404) => Ok(()),
            Err(e) => Err(gerr(e)),
        }
    }

    async fn list(&self, label: Option<(&str, &str)>) -> CoreResult<Vec<String>> {
        let mut label_filters = vec![format!("{MANAGED_LABEL}={MANAGED_VALUE}")];
        if let Some((k, v)) = label {
            label_filters.push(format!("{k}={v}"));
        }
        let mut filters: HashMap<String, Vec<String>> = HashMap::new();
        filters.insert("label".to_string(), label_filters);

        let opts = ListContainersOptions::<String> {
            all: true,
            filters,
            ..Default::default()
        };
        let summaries = self
            .docker
            .list_containers(Some(opts))
            .await
            .map_err(gerr)?;
        let mut ids: Vec<String> = summaries.into_iter().filter_map(|c| c.id).collect();
        ids.sort();
        Ok(ids)
    }

    async fn remove_volume(
        &self,
        name: &str,
        required_labels: &[(String, String)],
    ) -> CoreResult<()> {
        let volume = match self.docker.inspect_volume(name).await {
            Ok(volume) => volume,
            Err(error) if is_status(&error, 404) => return Ok(()),
            Err(error) => return Err(gerr(error)),
        };
        let mount = NamedVolumeMount {
            name: name.to_string(),
            container_path: String::new(),
            read_only: false,
            labels: required_labels.to_vec(),
        };
        Self::validate_volume_labels(&volume, &mount)?;
        match self
            .docker
            .remove_volume(name, Some(RemoveVolumeOptions { force: false }))
            .await
        {
            Ok(()) => Ok(()),
            Err(error) if is_status(&error, 404) => Ok(()),
            Err(error) => Err(gerr(error)),
        }
    }
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
