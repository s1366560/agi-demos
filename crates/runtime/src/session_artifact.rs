//! Durable session references are resolved by the storage authority. Neither
//! an HTTP parameter nor guest JSON can choose the executing artifact.
use crate::{
    HostKernel, PluginManifestV2, PluginRuntimeKind, PrincipalContext, RuntimeError, RuntimeResult,
    ScopedHostApi,
};
use async_trait::async_trait;
use std::{
    cell::RefCell,
    future::{poll_fn, Future},
    sync::Arc,
};

pub const SESSION_DOCUMENT: &str = "host.session.document";

pub fn session_module(manifest: &PluginManifestV2) -> bool {
    manifest.runtime.parallel
        && manifest.runtime.kind == PluginRuntimeKind::WasmModule
        && manifest
            .permissions
            .required
            .iter()
            .any(|p| p == "event:request:host.session.document")
}

#[async_trait]
pub trait SessionArtifactPort: Send + Sync {
    /// Return an opaque session incarnation and the retained artifact, if any.
    async fn pinned(
        &self,
        plugin: &str,
        principal: &PrincipalContext,
        session_id: &str,
    ) -> RuntimeResult<(String, Option<String>)>;
    async fn in_use(&self, plugin: &str, artifact: &str) -> RuntimeResult<bool>;
}

impl HostKernel {
    pub fn set_session_artifacts(&self, port: Arc<dyn SessionArtifactPort>) -> RuntimeResult<()> {
        self.session_artifacts
            .set(port)
            .map_err(|_| RuntimeError::Other("session authority already installed".into()))
    }
    pub fn session_artifacts(&self) -> RuntimeResult<&dyn SessionArtifactPort> {
        self.session_artifacts
            .get()
            .map(AsRef::as_ref)
            .ok_or_else(|| RuntimeError::Other("session authority unavailable".into()))
    }
}

/// Retain the authenticated sender for the final check after acquiring the
/// actor. Session identifiers and creation timestamps can both be reused.
#[derive(Clone)]
pub struct SessionSender {
    host: ScopedHostApi,
    principal: PrincipalContext,
    invocation: SessionInvocation,
}

impl SessionSender {
    pub fn key(&self) -> String {
        format!("{}:{}", self.invocation.plugin, self.invocation.incarnation)
    }

    /// Only the receiver's reserved operation can attest to a nested tool
    /// call. A model, caller JSON or an unrelated session cannot supply it.
    pub async fn run_operation<F: Future>(&self, id: &str, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let resume = Arc::new((self.invocation.clone(), id.to_owned()));
        poll_fn(|cx| {
            let _restore = RestoreResume(RESUMING.replace(Some(resume.clone())));
            future.as_mut().poll(cx)
        })
        .await
    }

    pub async fn verify(&self, sid: &str) -> RuntimeResult<()> {
        let sender = &self.invocation;
        if sender.session_id != sid {
            return Err(RuntimeError::Other("session mismatch".into()));
        }
        let (incarnation, _) = self
            .host
            .kernel
            .session_artifacts()?
            .pinned(&sender.plugin, &self.principal, sid)
            .await?;
        if incarnation != sender.incarnation {
            return Err(RuntimeError::Other("session replaced".into()));
        }
        Ok(())
    }
}

impl ScopedHostApi {
    /// The sender and session are filled in by the host. Accepting an
    /// operation ID in a client-controlled payload alone is insufficient.
    pub fn session_sender(
        &self,
        env: &crate::EventEnvelope,
        sid: &str,
    ) -> RuntimeResult<(SessionSender, crate::ExecutionBinding)> {
        let active = current_session_invocation()
            .filter(|s| s.plugin == env.source_plugin && s.session_id == sid)
            .ok_or_else(|| RuntimeError::Other("invalid session operation".into()))?;
        let binding = self
            .kernel
            .events()
            .bind_execution(self.scope(), &env.to_principal())?;
        Ok((
            SessionSender {
                host: self.clone(),
                principal: env.to_principal(),
                invocation: active,
            },
            binding,
        ))
    }

    pub async fn session_binding(
        &self,
        principal: &PrincipalContext,
        sid: &str,
    ) -> RuntimeResult<(String, Option<String>)> {
        self.require_capability(&principal.tenant_id, "event:request:host.session.document")?;
        self.kernel
            .session_artifacts()?
            .pinned(self.plugin_id(), principal, sid)
            .await
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInvocation {
    pub plugin: String,
    pub session_id: String,
    pub incarnation: String,
    pub artifact: String,
}

type Resume = Arc<(SessionInvocation, String)>;
struct RestoreResume(Option<Resume>);
impl Drop for RestoreResume {
    fn drop(&mut self) {
        RESUMING.replace(self.0.take());
    }
}

pub fn resume_operation_id() -> Option<String> {
    let invocation = current_session_invocation()?;
    RESUMING.with_borrow(|scope| {
        let (origin, id) = scope.as_deref()?;
        (origin.plugin == invocation.plugin
            && origin.session_id == invocation.session_id
            && origin.incarnation == invocation.incarnation)
            .then(|| id.clone())
    })
}

thread_local! {
    static RESUMING: RefCell<Option<Resume>> = const { RefCell::new(None) };
    static CURRENT: RefCell<Option<SessionInvocation>> = const { RefCell::new(None) };
}

pub fn current_session_invocation() -> Option<SessionInvocation> {
    CURRENT.with_borrow(Clone::clone)
}
pub fn current_session_artifact() -> Option<String> {
    CURRENT.with_borrow(|value| value.as_ref().map(|v| v.artifact.clone()))
}

struct Restore(Option<SessionInvocation>);
impl Drop for Restore {
    fn drop(&mut self) {
        CURRENT.replace(self.0.take());
    }
}

impl SessionInvocation {
    /// Select authenticated metadata only during polls of this invocation.
    pub async fn run<F: Future>(&self, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        poll_fn(|cx| {
            let _restore = Restore(CURRENT.replace(Some(self.clone())));
            future.as_mut().poll(cx)
        })
        .await
    }
}

/// Full material from the verified installation, never selected by the guest.
pub struct SessionModule {
    pub artifact: String,
    pub manifest: PluginManifestV2,
    pub bytes: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_dispatch_restores_parent_on_nested_return_and_cancellation() {
        futures::executor::block_on(async {
            let parent = SessionInvocation {
                plugin: "example".into(),
                session_id: "a".into(),
                incarnation: "one".into(),
                artifact: "old".into(),
            };
            let next = SessionInvocation {
                artifact: "new".into(),
                ..parent.clone()
            };
            parent
                .run(async {
                    assert_eq!(current_session_artifact().as_deref(), Some("old"));
                    let child = next.run(async {
                        assert_eq!(current_session_artifact().as_deref(), Some("new"));
                        std::future::pending::<()>().await
                    });
                    let mut child = std::pin::pin!(child);
                    assert!(futures::poll!(&mut child).is_pending());
                    assert_eq!(current_session_invocation().as_ref(), Some(&parent));
                })
                .await;
            assert!(current_session_invocation().is_none());
        });
    }
}
