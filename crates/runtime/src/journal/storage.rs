//! Host-side journal attachment and storage contracts.
use super::*;

impl HostKernel {
    pub(crate) async fn shared_policy_in_use(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        artifact: &str,
    ) -> RuntimeResult<bool> {
        let port = self.journal.storage.read().map_err(|_| denied())?.clone();
        match port {
            Some(port) if port.shared_scheduling() => {
                port.policy_in_use(plugin, spec, artifact).await
            }
            _ if spec.project.is_some() => Err(denied()),
            _ => Ok(false),
        }
    }

    pub(crate) async fn transition_shared_policies(
        &self,
        plugin: &str,
        spec: &JournalRetention,
        retire: &[String],
        install: Option<&str>,
    ) -> RuntimeResult<bool> {
        let port = self.journal.storage.read().map_err(|_| denied())?.clone();
        match port {
            Some(port) if port.shared_scheduling() => {
                port.transition_policies(plugin, spec, retire, install)
                    .await
            }
            _ if spec.project.is_some() => Err(denied()),
            _ => Ok(true),
        }
    }

    pub fn attach_journal_port(&self, port: Arc<dyn ScopedJournalPort>) {
        if let Ok(mut slot) = self.journal.storage.write() {
            *slot = Some(port);
        }
    }

    pub fn attach_identity_port(&self, identity: Arc<dyn ScopedIdentityPort>) {
        if let Ok(mut slot) = self.journal.identity.write() {
            *slot = Some(identity);
        }
    }
}

/// Host-only retention query for versioned journal runs. The adapter returns
/// a boolean for one digest, never private records or owner identifiers.
pub struct JournalRetention {
    pub category: &'static str,
    pub project: Option<String>,
    pub active: &'static [&'static str],
    pub terminal: &'static [&'static str],
}

#[async_trait]
pub trait ScopedJournalPort: Send + Sync {
    /// Whether independent Host processes can compete for the same due work.
    fn shared_scheduling(&self) -> bool {
        false
    }

    /// Atomically recheck all references and close admission for evicted
    /// digests. Only an explicit install can reopen an identical artifact.
    async fn transition_policies(
        &self,
        _plugin: &str,
        _spec: &JournalRetention,
        _retire: &[String],
        _install: Option<&str>,
    ) -> RuntimeResult<bool> {
        Err(denied())
    }

    async fn policy_in_use(
        &self,
        _plugin: &str,
        _spec: &JournalRetention,
        _artifact: &str,
    ) -> RuntimeResult<bool> {
        Err(denied())
    }

    async fn load(&self, scope: JournalScope) -> RuntimeResult<Option<(i64, String)>>;
    async fn page(
        &self,
        scope: JournalScope,
        filter: JournalQuery,
    ) -> RuntimeResult<Vec<JournalEntry>>;
    async fn due(
        &self,
        plugin: &str,
        now: i64,
        after: Option<DueKey>,
    ) -> RuntimeResult<Vec<DueKey>>;
    async fn compare_and_append(
        &self,
        scope: JournalScope,
        batch: JournalBatch,
    ) -> RuntimeResult<bool>;
}
