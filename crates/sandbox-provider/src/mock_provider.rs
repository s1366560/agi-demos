//! Deterministic in-memory/tempdir [`CloudSandboxProvider`] for tests and CI.

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use agistack_runtime::{
    SandboxExecRequest, SandboxExecResult, SandboxFsEntry, SandboxFsOp, SandboxFsRequest,
    SandboxFsResult,
};
use async_trait::async_trait;
use base64::Engine;
use uuid::Uuid;

use crate::provider::{
    now_ms, CloudSandboxProvider, ProviderHealth, SandboxCreateSpec, SandboxInstance,
    SandboxProviderCapabilities, SandboxProviderError, SandboxProviderResult, SandboxState,
};

struct MockSandboxEntry {
    instance: SandboxInstance,
    root_dir: PathBuf,
}

/// Deterministic mock provider with isolated per-sandbox directories on disk.
#[derive(Clone)]
pub struct MockCloudSandboxProvider {
    provider_id: String,
    display_name: String,
    base_dir: PathBuf,
    entries: Arc<RwLock<BTreeMap<String, MockSandboxEntry>>>,
    healthy: Arc<RwLock<bool>>,
}

impl MockCloudSandboxProvider {
    pub fn new(base_dir: PathBuf) -> Self {
        Self::with_id("mock", "Mock Cloud Sandbox", base_dir)
    }

    pub fn with_id(
        provider_id: impl Into<String>,
        display_name: impl Into<String>,
        base_dir: PathBuf,
    ) -> Self {
        let _ = std::fs::create_dir_all(&base_dir);
        Self {
            provider_id: provider_id.into(),
            display_name: display_name.into(),
            base_dir,
            entries: Arc::new(RwLock::new(BTreeMap::new())),
            healthy: Arc::new(RwLock::new(true)),
        }
    }

    pub fn set_healthy(&self, healthy: bool) {
        if let Ok(mut guard) = self.healthy.write() {
            *guard = healthy;
        }
    }

    fn resolve_confined_path(root: &Path, raw: &str) -> SandboxProviderResult<PathBuf> {
        let trimmed = raw.trim();
        let rel = trimmed
            .strip_prefix("/workspace")
            .unwrap_or(trimmed)
            .trim_start_matches('/');
        let mut out = root.to_path_buf();
        for comp in Path::new(rel).components() {
            match comp {
                Component::Normal(seg) => out.push(seg),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(SandboxProviderError::Execution(format!(
                        "path traversal outside sandbox workspace rejected: {raw}"
                    )));
                }
            }
        }
        Ok(out)
    }

    fn get_running_root(&self, sandbox_id: &str) -> SandboxProviderResult<PathBuf> {
        let guard = self
            .entries
            .read()
            .map_err(|_| SandboxProviderError::Execution("mock sandbox lock poisoned".into()))?;
        let entry = guard
            .get(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        if entry.instance.state != SandboxState::Running {
            return Err(SandboxProviderError::Execution(format!(
                "sandbox '{sandbox_id}' is not running (state={:?})",
                entry.instance.state
            )));
        }
        Ok(entry.root_dir.clone())
    }
}

#[async_trait]
impl CloudSandboxProvider for MockCloudSandboxProvider {
    fn provider_id(&self) -> &str {
        &self.provider_id
    }

    fn display_name(&self) -> &str {
        &self.display_name
    }

    fn capabilities(&self) -> SandboxProviderCapabilities {
        SandboxProviderCapabilities {
            hardware_isolated: false,
            supports_pause_resume: true,
            supports_snapshots: true,
            supports_remote_fs: true,
            supports_egress_policy: false,
            supports_persistent_session: true,
            ..Default::default()
        }
    }

    async fn health_check(&self) -> SandboxProviderResult<ProviderHealth> {
        let ok = self.healthy.read().map(|g| *g).unwrap_or(false);
        Ok(ProviderHealth {
            provider_id: self.provider_id.clone(),
            healthy: ok,
            latency_ms: 1,
            message: if ok {
                "mock sandbox provider ready".into()
            } else {
                "mock sandbox provider unhealthy".into()
            },
        })
    }

    async fn create_sandbox(
        &self,
        spec: SandboxCreateSpec,
    ) -> SandboxProviderResult<SandboxInstance> {
        if spec.require_durable_volume {
            return Err(SandboxProviderError::DurabilityViolation(format!(
                "mock provider '{}' is local tempdir only and does not support durable cross-node workspaces",
                self.provider_id
            )));
        }
        if !self.healthy.read().map(|g| *g).unwrap_or(false) {
            return Err(SandboxProviderError::Unavailable(
                self.provider_id.clone(),
                "provider marked unhealthy".into(),
            ));
        }
        let id = format!("sbx-mock-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let root_dir = self.base_dir.join(&id);
        std::fs::create_dir_all(&root_dir)
            .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
        let now = now_ms();
        let instance = SandboxInstance {
            sandbox_id: id.clone(),
            provider_id: self.provider_id.clone(),
            tenant_id: spec.tenant_id,
            session_id: spec.session_id,
            template_id: spec.template_id.unwrap_or_else(|| "mock-default".into()),
            state: SandboxState::Running,
            workdir: spec.workdir.unwrap_or_else(|| "/workspace".into()),
            access_token: Some("mock-token".into()),
            endpoint: Some(format!("mock://{id}")),
            created_at_ms: now,
            last_used_at_ms: now,
            volume_mounts: spec.volume_mounts,
            backend: None,
            pause_snapshot_id: None,
            pause_remote_status: None,
            metadata: spec.metadata,
        };
        let mut guard = self
            .entries
            .write()
            .map_err(|_| SandboxProviderError::Execution("mock sandbox lock poisoned".into()))?;
        guard.insert(
            id,
            MockSandboxEntry {
                instance: instance.clone(),
                root_dir,
            },
        );
        Ok(instance)
    }

    async fn get_sandbox(
        &self,
        sandbox_id: &str,
    ) -> SandboxProviderResult<Option<SandboxInstance>> {
        let guard = self
            .entries
            .read()
            .map_err(|_| SandboxProviderError::Execution("mock sandbox lock poisoned".into()))?;
        Ok(guard.get(sandbox_id).map(|e| e.instance.clone()))
    }

    async fn pause_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        let mut guard = self
            .entries
            .write()
            .map_err(|_| SandboxProviderError::Execution("mock sandbox lock poisoned".into()))?;
        let entry = guard
            .get_mut(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        entry.instance.state = SandboxState::Paused;
        Ok(())
    }

    async fn resume_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<SandboxInstance> {
        let mut guard = self
            .entries
            .write()
            .map_err(|_| SandboxProviderError::Execution("mock sandbox lock poisoned".into()))?;
        let entry = guard
            .get_mut(sandbox_id)
            .ok_or_else(|| SandboxProviderError::NotFound(sandbox_id.to_string()))?;
        entry.instance.state = SandboxState::Running;
        entry.instance.last_used_at_ms = now_ms();
        Ok(entry.instance.clone())
    }

    async fn destroy_sandbox(&self, sandbox_id: &str) -> SandboxProviderResult<()> {
        let removed = {
            let mut guard = self.entries.write().map_err(|_| {
                SandboxProviderError::Execution("mock sandbox lock poisoned".into())
            })?;
            guard.remove(sandbox_id)
        };
        if let Some(entry) = removed {
            let _ = std::fs::remove_dir_all(&entry.root_dir);
            Ok(())
        } else {
            Err(SandboxProviderError::NotFound(sandbox_id.to_string()))
        }
    }

    async fn list_sandboxes(
        &self,
        tenant_id: Option<&str>,
    ) -> SandboxProviderResult<Vec<SandboxInstance>> {
        let guard = self
            .entries
            .read()
            .map_err(|_| SandboxProviderError::Execution("mock sandbox lock poisoned".into()))?;
        Ok(guard
            .values()
            .filter(|e| tenant_id.is_none_or(|t| e.instance.tenant_id == t))
            .map(|e| e.instance.clone())
            .collect())
    }

    async fn exec(
        &self,
        sandbox_id: &str,
        req: SandboxExecRequest,
    ) -> SandboxProviderResult<SandboxExecResult> {
        let root_dir = self.get_running_root(sandbox_id)?;
        let cwd = match req.cwd.as_deref() {
            Some(c) if !c.trim().is_empty() => Self::resolve_confined_path(&root_dir, c)?,
            _ => root_dir.clone(),
        };
        let started = now_ms();
        let output = tokio::process::Command::new(&req.command)
            .args(&req.args)
            .current_dir(&cwd)
            .envs(&req.extra_env)
            .output()
            .await
            .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
        let duration_ms = now_ms().saturating_sub(started);
        Ok(SandboxExecResult {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            timed_out: false,
            stdout_truncated: false,
            stderr_truncated: false,
            cancelled: false,
            duration_ms,
            backend: Some(self.provider_id.clone()),
            denial: None,
        })
    }

    async fn fs_op(
        &self,
        sandbox_id: &str,
        req: SandboxFsRequest,
    ) -> SandboxProviderResult<SandboxFsResult> {
        let root_dir = self.get_running_root(sandbox_id)?;
        let target = Self::resolve_confined_path(&root_dir, &req.path)?;
        match req.op {
            SandboxFsOp::Exists => Ok(SandboxFsResult {
                ok: true,
                exists: target.exists(),
                is_dir: target.is_dir(),
                ..Default::default()
            }),
            SandboxFsOp::Stat => match std::fs::metadata(&target) {
                Ok(meta) => Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: meta.is_dir(),
                    size_bytes: meta.len(),
                    modified_ms: meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0),
                    ..Default::default()
                }),
                Err(_) => Ok(SandboxFsResult {
                    ok: true,
                    exists: false,
                    ..Default::default()
                }),
            },
            SandboxFsOp::ReadFile => {
                let bytes = std::fs::read(&target)
                    .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: bytes.len() as u64,
                    content_base64: Some(encoded),
                    ..Default::default()
                })
            }
            SandboxFsOp::WriteFile => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                }
                let raw = req.content_base64.as_deref().unwrap_or("");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                std::fs::write(&target, &bytes)
                    .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: false,
                    size_bytes: bytes.len() as u64,
                    ..Default::default()
                })
            }
            SandboxFsOp::Mkdir => {
                if req.recursive {
                    std::fs::create_dir_all(&target)
                } else {
                    std::fs::create_dir(&target)
                }
                .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: true,
                    ..Default::default()
                })
            }
            SandboxFsOp::Delete => {
                if target.is_dir() {
                    if req.recursive {
                        std::fs::remove_dir_all(&target)
                    } else {
                        std::fs::remove_dir(&target)
                    }
                } else if target.exists() {
                    std::fs::remove_file(&target)
                } else {
                    Ok(())
                }
                .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                Ok(SandboxFsResult {
                    ok: true,
                    exists: false,
                    ..Default::default()
                })
            }
            SandboxFsOp::ListDir => {
                let mut entries = Vec::new();
                for entry in std::fs::read_dir(&target)
                    .map_err(|e| SandboxProviderError::Execution(e.to_string()))?
                {
                    let entry =
                        entry.map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                    let meta = entry
                        .metadata()
                        .map_err(|e| SandboxProviderError::Execution(e.to_string()))?;
                    let rel_path = entry
                        .path()
                        .strip_prefix(&root_dir)
                        .unwrap_or(&entry.path())
                        .to_string_lossy()
                        .replace('\\', "/");
                    entries.push(SandboxFsEntry {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        path: format!("/workspace/{}", rel_path.trim_start_matches('/')),
                        is_dir: meta.is_dir(),
                        size_bytes: meta.len(),
                        modified_ms: meta
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as u64)
                            .unwrap_or(0),
                    });
                }
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(SandboxFsResult {
                    ok: true,
                    exists: true,
                    is_dir: true,
                    entries,
                    ..Default::default()
                })
            }
        }
    }
}
