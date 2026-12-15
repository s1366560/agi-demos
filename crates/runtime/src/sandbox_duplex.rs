//! Duplex I/O handles for operator-provisioned endpoints. Only the native host
//! owns process images, CLI arguments, credentials, working directories and pipes.
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{
    EffectHandle, EffectState, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
};

pub const DUPLEX_CAPABILITY: &str = "sandbox:duplex";
pub const MAX_FRAME: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceAccess {
    #[default]
    None,
    Read,
    Changes,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotFile {
    pub path: String,
    pub content: String,
    pub version: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct SandboxEndpoint {
    pub name: String,
    pub transport: String,
    pub workspace: WorkspaceAccess,
    pub allow_network: bool,
    pub binding: String,
    pub available: bool,
    pub timeout_ms: u64,
}

pub struct SandboxOpen {
    pub name: String,
    pub binding: String,
    pub workspace: WorkspaceAccess,
    pub allow_network: bool,
    pub files: Vec<SnapshotFile>,
    pub timeout_ms: u64,
}

/// A single native process, represented by a capability rather than a caller-selected ID.
#[async_trait]
pub trait SandboxSession: Send {
    fn cwd(&self) -> &str;
    fn interrupt(&self) -> Arc<dyn Fn() + Send + Sync>;
    async fn send(&mut self, data: &[u8]) -> RuntimeResult<()>;
    async fn receive(&mut self) -> RuntimeResult<Option<Vec<u8>>>;
    async fn close(&mut self, collect: bool) -> RuntimeResult<Vec<SnapshotFile>>;
}

pub struct ScopedSandboxHandle {
    host: ScopedHostApi,
    principal: PrincipalContext,
    inner: Box<dyn SandboxSession>,
    disposer: EffectHandle,
    closed: bool,
}

fn unavailable() -> RuntimeError {
    RuntimeError::Other("sandbox session unavailable".into())
}

impl ScopedHostApi {
    fn verify_duplex(&self, p: &PrincipalContext) -> RuntimeResult<()> {
        if self.effects.state() != EffectState::Active {
            return Err(unavailable());
        }
        self.require_capability(&p.tenant_id, DUPLEX_CAPABILITY)?;
        self.verify_identity(p)
    }

    pub async fn sandbox_endpoints(
        &self,
        principal: &PrincipalContext,
    ) -> RuntimeResult<Vec<SandboxEndpoint>> {
        self.verify_duplex(principal)?;
        let port = self.kernel.sandbox_port().ok_or_else(unavailable)?;
        let endpoints = port.endpoints(self, principal).await?;
        self.verify_duplex(principal)?;
        Ok(endpoints)
    }

    pub async fn sandbox_open(
        &self,
        principal: &PrincipalContext,
        request: SandboxOpen,
    ) -> RuntimeResult<ScopedSandboxHandle> {
        self.verify_duplex(principal)?;
        let port = self.kernel.sandbox_port().ok_or_else(unavailable)?;
        let inner = port.open(self, principal, request).await?;
        let interrupt = inner.interrupt();
        let disposer = self.effects.push_sync(move || interrupt());
        let handle = ScopedSandboxHandle {
            host: self.clone(),
            principal: principal.clone(),
            inner,
            disposer,
            closed: false,
        };
        handle.verify()?;
        Ok(handle)
    }
}

impl ScopedSandboxHandle {
    pub fn cwd(&self) -> &str {
        self.inner.cwd()
    }

    pub fn verify(&self) -> RuntimeResult<()> {
        if self.closed || !self.disposer.is_active() {
            return Err(unavailable());
        }
        self.host.verify_duplex(&self.principal)
    }

    pub async fn send(&mut self, data: &[u8]) -> RuntimeResult<()> {
        self.verify()?;
        if data.len() > MAX_FRAME {
            return Err(RuntimeError::Other("sandbox frame exceeds limit".into()));
        }
        self.inner.send(data).await
    }

    pub async fn receive(&mut self) -> RuntimeResult<Option<Vec<u8>>> {
        self.verify()?;
        let result = self.inner.receive().await?;
        self.verify()?;
        if result.as_ref().is_some_and(|data| data.len() > MAX_FRAME) {
            return Err(RuntimeError::Other("sandbox frame exceeds limit".into()));
        }
        Ok(result)
    }

    pub fn cancel(&self) {
        (self.inner.interrupt())()
    }

    pub async fn close(mut self, collect: bool) -> RuntimeResult<Vec<SnapshotFile>> {
        if collect {
            self.verify()?;
        }
        let result = self.inner.close(collect).await;
        if collect {
            self.verify()?;
        }
        self.closed = true;
        self.disposer.unlink();
        result
    }
}

impl Drop for ScopedSandboxHandle {
    fn drop(&mut self) {
        if !self.closed {
            self.cancel();
            self.disposer.unlink();
        }
    }
}
