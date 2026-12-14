//! Operator-owned endpoint registry. Requests only select an endpoint by name.
//! Command lines, images, limits, directories and secret keys come from this registry.
mod local;

use std::{collections::BTreeMap, path::PathBuf, sync::Arc, time::Duration};

use agistack_runtime::{
    sandbox_duplex::{SandboxEndpoint, SandboxOpen, SandboxSession, SnapshotFile, WorkspaceAccess},
    PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};
use agistack_sandbox_docker::{
    duplex::{DockerDuplex, DuplexSpec, TextFiles},
    DockerContainerRuntime, DockerHardeningPolicy, DEFAULT_EPHEMERAL_MEMORY_BYTES,
    DEFAULT_EPHEMERAL_NANO_CPUS, DEFAULT_EPHEMERAL_PIDS_LIMIT,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

fn unavailable() -> RuntimeError {
    RuntimeError::Other("sandbox endpoint unavailable, changed or denied".into())
}

#[derive(Clone, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Transport {
    #[default]
    LocalStdio,
    DockerStdio,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    name: String,
    tenant_id: String,
    user_id: String,
    #[serde(default)]
    transport: Transport,
    command: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    cwd: Option<PathBuf>,
    home: Option<PathBuf>,
    image: Option<String>,
    #[serde(default)]
    workspace: WorkspaceAccess,
    #[serde(default)]
    allow_network: bool,
    #[serde(default)]
    secrets: BTreeMap<String, String>,
    timeout_ms: Option<u64>,
    pids_limit: Option<i64>,
    memory_bytes: Option<i64>,
    nano_cpus: Option<i64>,
}

fn valid_env(name: &str, key: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && !name.starts_with("LD_")
        && !name.starts_with("DYLD_")
        && !name.starts_with("AGISTACK_")
        && !matches!(name, "PATH" | "HOME" | "USER" | "SHELL" | "DOCKER_HOST")
        && !key.is_empty()
        && key.len() <= 256
}

impl Endpoint {
    fn validate(&mut self) -> Option<()> {
        if self.tenant_id.is_empty()
            || self.user_id.is_empty()
            || self.name.is_empty()
            || self.name.len() > 80
            || !self
                .name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
            || self.command.as_os_str().is_empty()
            || self
                .timeout_ms
                .is_some_and(|v| !(1..=86_400_000).contains(&v))
            || self.secrets.len() > 16
            || self.secrets.iter().any(|(name, key)| !valid_env(name, key))
        {
            return None;
        }
        match self.transport {
            Transport::LocalStdio => {
                let cwd = self.cwd.as_ref()?;
                if !self.command.is_absolute()
                    || !self.command.is_file()
                    || !cwd.is_absolute()
                    || !cwd.is_dir()
                    || self
                        .home
                        .as_ref()
                        .is_some_and(|p| !p.is_absolute() || !p.is_dir())
                    || self.image.is_some()
                    || self.workspace != WorkspaceAccess::None
                    || self.allow_network
                {
                    return None;
                }
                self.command = self.command.canonicalize().ok()?;
                self.cwd = Some(cwd.canonicalize().ok()?);
                self.home = self
                    .home
                    .take()
                    .map(|p| p.canonicalize())
                    .transpose()
                    .ok()?;
            }
            Transport::DockerStdio => {
                if self.cwd.is_some()
                    || self.home.is_some()
                    || self.image.as_ref()?.trim().is_empty()
                    || self.pids_limit.is_some_and(|v| !(16..=65536).contains(&v))
                    || self.memory_bytes.is_some_and(|v| v < 16 * 1024 * 1024)
                    || self.nano_cpus.is_some_and(|v| v < 1_000_000)
                {
                    return None;
                }
            }
        }
        Some(())
    }

    fn permitted(&self, host: &ScopedHostApi, p: &PrincipalContext, forbid_local: bool) -> bool {
        p.tenant_id == self.tenant_id
            && p.user_id == self.user_id
            && (self.transport == Transport::DockerStdio
                || (!forbid_local && host.runtime_profile().eq_ignore_ascii_case("desktop")))
    }

    async fn describe(
        &self,
        docker: Option<&DockerContainerRuntime>,
        network: bool,
    ) -> (SandboxEndpoint, Option<String>) {
        let id = match (self.image.as_deref(), docker) {
            (Some(image), Some(d)) => d.duplex_image_id(image).await.ok(),
            _ => None,
        };
        let local = self.transport == Transport::LocalStdio;
        let allow_network = self.allow_network && network;
        let scope = serde_json::to_vec(&(self, allow_network, &id)).unwrap_or_default();
        let binding = format!("{:x}", Sha256::digest(scope));
        (
            SandboxEndpoint {
                name: self.name.clone(),
                transport: if local { "local_stdio" } else { "docker_stdio" }.into(),
                workspace: self.workspace,
                allow_network,
                binding,
                available: local || id.is_some(),
                timeout_ms: self.timeout_ms.unwrap_or(300_000),
            },
            id,
        )
    }

    async fn credentials(&self, host: &ScopedHostApi) -> RuntimeResult<BTreeMap<String, String>> {
        let mut env = BTreeMap::new();
        for (name, key) in &self.secrets {
            let value = host
                .secret_get(&self.tenant_id, key)
                .await?
                .ok_or_else(unavailable)?;
            if value.is_empty() || value.len() > 32 * 1024 || value.contains('\0') {
                return Err(unavailable());
            }
            env.insert(name.clone(), value);
        }
        Ok(env)
    }
}

fn endpoints(config: &str) -> Vec<Endpoint> {
    if config.trim().is_empty() {
        return vec![];
    }
    let Ok(entries) = serde_json::from_str::<Vec<Endpoint>>(config) else {
        tracing::warn!("ignoring invalid sandbox endpoint configuration");
        return vec![];
    };
    let mut valid = BTreeMap::new();
    for mut entry in entries {
        if entry.validate().is_none() {
            tracing::warn!("invalid sandbox endpoint ignored");
            continue;
        }
        let key = (
            entry.tenant_id.clone(),
            entry.user_id.clone(),
            entry.name.clone(),
        );
        if valid.insert(key, entry).is_some() {
            tracing::warn!("duplicate sandbox endpoint names");
            return vec![];
        }
    }
    valid.into_values().collect()
}

pub(super) struct Catalog {
    configured: BTreeMap<String, Vec<Endpoint>>,
    network: bool,
    // Dropping the catalog ends the periodic sweep.
    _reaper: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Catalog {
    pub(super) fn from_env() -> Self {
        let mut configured = BTreeMap::new();
        for &(plugin, source) in super::super::DUPLEX_ENDPOINT_SOURCES {
            if let Ok(raw) = std::env::var(source) {
                configured.insert(plugin.to_string(), endpoints(&raw));
            }
        }
        let network = matches!(
            std::env::var("AGISTACK_SANDBOX_DUPLEX_NETWORK").as_deref(),
            Ok("true" | "1")
        );
        let has_docker = configured
            .values()
            .flatten()
            .any(|ep| ep.transport == Transport::DockerStdio);
        let reaper = if has_docker {
            Self::start_reaper()
        } else {
            None
        };
        Self {
            configured,
            network,
            _reaper: reaper,
        }
    }

    fn start_reaper() -> Option<tokio::sync::oneshot::Sender<()>> {
        // A host can restart before a previous session's hard lease expires.
        // Revisit only our expired labels after the initial startup pass.
        let rt = tokio::runtime::Handle::try_current().ok()?;
        let (stop, mut stopped) = tokio::sync::oneshot::channel();
        rt.spawn(async move {
            loop {
                if let Some(docker) = Self::connect().await {
                    if let Err(err) = docker.reap_expired_duplex().await {
                        tracing::warn!(%err,"could not reap expired duplex containers");
                    }
                }
                tokio::select! {
                    _=&mut stopped=>break,
                    _=tokio::time::sleep(Duration::from_secs(60))=>(),
                }
            }
        });
        Some(stop)
    }

    #[cfg(test)]
    pub(super) fn fixture(plugin: &str, raw: &str) -> Self {
        Self {
            configured: BTreeMap::from([(plugin.to_string(), endpoints(raw))]),
            network: false,
            _reaper: None,
        }
    }

    async fn connect() -> Option<DockerContainerRuntime> {
        tokio::time::timeout(Duration::from_secs(2), DockerContainerRuntime::connect())
            .await
            .ok()?
            .ok()
    }

    pub(super) async fn list(
        &self,
        host: &ScopedHostApi,
        p: &PrincipalContext,
        forbid_local: bool,
    ) -> RuntimeResult<Vec<SandboxEndpoint>> {
        let permitted: Vec<_> = self
            .configured
            .get(host.plugin_id())
            .into_iter()
            .flatten()
            .filter(|e| e.permitted(host, p, forbid_local))
            .collect();
        let docker = if permitted
            .iter()
            .any(|e| e.transport == Transport::DockerStdio)
        {
            Self::connect().await
        } else {
            None
        };
        let mut list = Vec::new();
        for e in permitted {
            list.push(e.describe(docker.as_ref(), self.network).await.0);
        }
        Ok(list)
    }

    pub(super) async fn open(
        &self,
        host: &ScopedHostApi,
        p: &PrincipalContext,
        req: SandboxOpen,
        forbid_local: bool,
        hardening: &DockerHardeningPolicy,
    ) -> RuntimeResult<Box<dyn SandboxSession>> {
        let ep = self
            .configured
            .get(host.plugin_id())
            .into_iter()
            .flatten()
            .find(|e| e.name == req.name && e.permitted(host, p, forbid_local))
            .ok_or_else(unavailable)?;
        let timeout_ms = req.timeout_ms.min(ep.timeout_ms.unwrap_or(300_000));
        if timeout_ms == 0
            || req.workspace > ep.workspace
            || (!req.files.is_empty() && req.workspace == WorkspaceAccess::None)
            || (req.allow_network && !(self.network && ep.allow_network))
        {
            return Err(unavailable());
        }
        let secrets = ep.credentials(host).await?;
        host.verify_identity(p)?;
        if ep.transport == Transport::LocalStdio {
            if !req.binding.is_empty()
                && ep.describe(None, self.network).await.0.binding != req.binding
            {
                return Err(unavailable());
            }
            return local::spawn(ep, secrets, timeout_ms);
        }
        let docker = Self::connect()
            .await
            .ok_or_else(unavailable)?
            .with_hardening(hardening.clone());
        let (desc, id) = ep.describe(Some(&docker), self.network).await;
        if req.binding != desc.binding {
            return Err(unavailable());
        }
        let mut files = TextFiles::new();
        let mut versions = BTreeMap::new();
        for file in req.files {
            let version = file
                .version
                .filter(|v| !v.is_empty() && v.len() <= 1024)
                .ok_or_else(unavailable)?;
            if versions.insert(file.path.clone(), version).is_some() {
                return Err(unavailable());
            }
            files.insert(file.path, file.content);
        }
        let writable = req.workspace == WorkspaceAccess::Changes;
        let mut env = vec![
            "HOME=/tmp".to_string(),
            "AGISTACK_MODELS_DEV_OFFLINE=1".to_string(),
        ];
        env.extend(secrets.into_iter().map(|(k, v)| format!("{k}={v}")));
        let spec = DuplexSpec {
            image_id: id.ok_or_else(unavailable)?,
            command: ep.command.to_string_lossy().into_owned(),
            args: ep.args.clone(),
            env,
            network: req.allow_network,
            writable,
            files: files.clone(),
            timeout_ms,
            pids_limit: ep.pids_limit.unwrap_or(DEFAULT_EPHEMERAL_PIDS_LIMIT),
            memory_bytes: ep.memory_bytes.unwrap_or(DEFAULT_EPHEMERAL_MEMORY_BYTES),
            nano_cpus: ep.nano_cpus.unwrap_or(DEFAULT_EPHEMERAL_NANO_CPUS),
        };
        host.verify_identity(p)?;
        let io = docker.open_duplex(spec).await.map_err(|_| unavailable())?;
        Ok(Box::new(Container {
            io,
            files,
            versions,
            writable,
        }))
    }
}

struct Container {
    io: DockerDuplex,
    files: TextFiles,
    versions: BTreeMap<String, String>,
    writable: bool,
}

#[async_trait]
impl SandboxSession for Container {
    fn cwd(&self) -> &str {
        "/workspace"
    }
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync> {
        self.io.interrupt()
    }
    async fn send(&mut self, data: &[u8]) -> RuntimeResult<()> {
        self.io.send(data).await.map_err(|_| unavailable())
    }
    async fn receive(&mut self) -> RuntimeResult<Option<Vec<u8>>> {
        self.io.receive().await.map_err(|_| unavailable())
    }
    async fn close(&mut self, collect: bool) -> RuntimeResult<Vec<SnapshotFile>> {
        let collect = collect && self.writable;
        let current = self.io.close(collect).await.map_err(|_| unavailable())?;
        if !collect {
            return Ok(vec![]);
        }
        if self.files.keys().any(|k| !current.contains_key(k)) {
            return Err(RuntimeError::Other(
                "workspace deletions are not supported".into(),
            ));
        }
        Ok(current
            .into_iter()
            .filter(|(k, v)| self.files.get(k) != Some(v))
            .map(|(path, content)| SnapshotFile {
                version: self.versions.remove(&path),
                path,
                content,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use uuid::Uuid;
    #[test]
    fn reject_ambiguous_and_relative_commands() {
        assert!(endpoints("invalid").is_empty());
        let e = json!({"name":"qa","command":"python3","cwd":"/tmp","tenant_id":"a","user_id":"b"});
        assert!(endpoints(&json!([e]).to_string()).is_empty());
        let e =
            json!({"name":"qa","command":"/bin/echo","cwd":"/tmp","tenant_id":"a","user_id":"b"});
        assert!(endpoints(&json!([e, e]).to_string()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn endpoint_home_must_be_an_existing_absolute_directory() {
        let missing = std::env::temp_dir().join(Uuid::new_v4().to_string());
        for home in [json!(""), json!("."), json!("/bin/echo"), json!(missing)] {
            let endpoint = json!({
                "name":"qa","command":"/bin/echo","cwd":"/tmp","home":home,
                "tenant_id":"a","user_id":"b"
            });
            assert!(endpoints(&json!([endpoint]).to_string()).is_empty());
        }
    }
}
