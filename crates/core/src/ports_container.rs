//! Runtime-neutral container provisioning port types and trait.

use async_trait::async_trait;

use crate::ports::CoreResult;

/// Desired configuration for a sandbox container, the input to
/// [`ContainerRuntime::create`]. A minimal, runtime-neutral subset of the Python
/// `MCPSandboxAdapter` container spec: the `image` to run, an optional `cmd`
/// override, `env` pairs, `labels` used to tag ownership (e.g. `project_id`) so
/// a fleet can be reconciled/listed by selector, and optional TCP port bindings
/// for sandbox services (MCP, noVNC, ttyd). It deliberately stores plain port
/// numbers, not Docker/bollard types.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContainerSpec {
    pub image: String,
    pub cmd: Option<Vec<String>>,
    pub env: Vec<(String, String)>,
    pub labels: Vec<(String, String)>,
    pub ports: Vec<PortBinding>,
    /// Size of the container's `/dev/shm` tmpfs in bytes.
    pub shm_size_bytes: Option<i64>,
    /// Inline OCI seccomp profile JSON. Docker applies it before the entrypoint
    /// starts; non-Linux test runtimes may retain it as inert configuration.
    pub seccomp_profile: Option<String>,
    /// Persistent named volumes whose ownership labels are runtime-validated.
    pub named_volumes: Vec<NamedVolumeMount>,
    /// Explicit Docker network mode (e.g. `"none"` when network disabled, `"bridge"` when enabled).
    pub network_mode: Option<String>,
    /// Hard memory limit in bytes.
    pub memory_bytes: Option<i64>,
    /// CPU quota in nanocpus (`1_000_000_000` = 1 vCPU).
    pub nano_cpus: Option<i64>,
    /// Mount the container root filesystem read-only.
    pub readonly_rootfs: bool,
}

/// Runtime-neutral persistent Docker-style named volume mount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedVolumeMount {
    pub name: String,
    pub container_path: String,
    pub read_only: bool,
    /// Required ownership labels. Existing resources with a different label
    /// set must be rejected rather than mounted or removed.
    pub labels: Vec<(String, String)>,
}

/// Runtime-neutral TCP port binding for a sandbox container. `container_port` is
/// the port inside the container; `host_port` is the selected host port. A
/// `host_port` of `0` asks runtimes that support it to auto-assign a free port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortBinding {
    pub container_port: u16,
    pub host_port: u16,
    pub host_ip: Option<String>,
}

/// Normalized lifecycle state of a container, collapsing the various
/// runtime-specific state strings into the handful the sandbox layer reacts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerState {
    /// Created but not yet started.
    Created,
    /// Currently running.
    Running,
    /// Ran and exited (see [`ContainerStatus::exit_code`]).
    Exited,
    /// Any other/unknown runtime state.
    Unknown,
}

/// Observed status of a container, returned by [`ContainerRuntime::status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerStatus {
    pub id: String,
    pub state: ContainerState,
    pub running: bool,
    pub exit_code: Option<i64>,
    pub ports: Vec<PortBinding>,
}

/// Hexagonal port for **provisioning sandbox containers** -- the lifecycle layer
/// *beneath* [`crate::ports::ToolHost`]: it creates/starts/stops the isolated
/// environment that a remote [`crate::ports::ToolHost`] (e.g. the
/// MCP-over-WebSocket adapter) then talks to.
///
/// The server adapter drives a real Docker daemon (`bollard`, server-only); an
/// in-memory adapter models the identical lifecycle state machine for offline
/// tests and as a device/test double. Both sit behind this one port, so the
/// portable core never learns whether a real container or a fake is underneath.
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    /// Create a container from `spec` without starting it, returning its id.
    async fn create(&self, spec: &ContainerSpec) -> CoreResult<String>;

    /// Start a previously created container.
    async fn start(&self, id: &str) -> CoreResult<()>;

    /// Inspect `id`, or `None` if no such container exists (e.g. after remove).
    async fn status(&self, id: &str) -> CoreResult<Option<ContainerStatus>>;

    /// Stop a running container (no-op if already stopped).
    async fn stop(&self, id: &str) -> CoreResult<()>;

    /// Remove `id`. Removing an absent container is a no-op success.
    async fn remove(&self, id: &str) -> CoreResult<()>;

    /// List ids of containers matching an optional `(label_key, label_value)`
    /// selector (`None` = all managed containers), sorted ascending.
    async fn list(&self, label: Option<(&str, &str)>) -> CoreResult<Vec<String>>;

    /// Remove a persistent named volume only when all `required_labels` match.
    /// A missing volume is an idempotent success.
    async fn remove_volume(
        &self,
        name: &str,
        required_labels: &[(String, String)],
    ) -> CoreResult<()>;
}
