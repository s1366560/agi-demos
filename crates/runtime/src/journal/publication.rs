//! A publication is shared across workers in one plugin namespace. Its
//! revision fences new claims, never completions of already admitted work.
use super::*;

#[derive(Clone, PartialEq, Eq)]
pub struct JournalPublication {
    namespace: String,
    revision: i64,
    code: String,
}

impl JournalPublication {
    fn local_code(&self) -> Option<(&str, &str)> {
        self.code
            .split_once(':')
            .filter(|(owner, _)| matches!(*owner, "desktop" | "cloud"))
    }

    pub fn namespace(&self) -> &str {
        &self.namespace
    }
    pub fn revision(&self) -> i64 {
        self.revision
    }
    pub fn code(&self) -> &str {
        &self.code
    }
}

type Current = Arc<dyn Fn() -> bool + Send + Sync>;

impl ScopedJournal {
    fn publication_namespace(&self) -> String {
        format!("{}:publication", self.plugin)
    }

    fn publication_check(&self, current: Current) -> RuntimeResult<Current> {
        match &self.policy {
            Policy::Owned => Ok(current),
            Policy::Host {
                host,
                principal: None,
                ..
            } => {
                let h = host.clone();
                Ok(Arc::new(move || {
                    current()
                        && h.is_current()
                        && h.require_capability(h.mount_tenant(), JOURNAL_CAPABILITY)
                            .is_ok()
                }))
            }
            _ => Err(denied()),
        }
    }

    // These two profiles hold an exclusive lock for their own installation
    // directory. They may share the SQLite file, so a competing profile's
    // cold start cannot replace the owner unless it knows the previous ticket.
    fn local_profile(&self, code: &str) -> RuntimeResult<Option<&str>> {
        let Policy::Host {
            host,
            principal: None,
            ..
        } = &self.policy
        else {
            return Ok(None);
        };
        let Some(artifact) = host.policy_artifact() else {
            return Ok(None);
        };
        // Even joining an existing shared publication must identify this
        // mount, not simply echo the code currently stored by another node.
        if artifact != code {
            return Err(denied());
        }
        if self.shared_scheduling() || !host.has_stream_policy() {
            return Ok(None);
        }
        Ok(match host.runtime_profile() {
            profile @ ("desktop" | "cloud") => Some(profile),
            _ => None,
        })
    }

    /// A shared scheduler can join matching code or present the exact previous
    /// ticket. A local verified mount can also recover a publication interrupted
    /// after the durable package switch but before the scheduler started.
    pub async fn publish_worker(
        &self,
        code: &str,
        previous: Option<&JournalPublication>,
        current: Current,
    ) -> RuntimeResult<JournalPublication> {
        if code.is_empty() || code.len() > 256 {
            return Err(denied());
        }
        let local = self.local_profile(code)?;
        let stored = local.map_or_else(|| code.to_owned(), |profile| format!("{profile}:{code}"));
        let scope = JournalScope {
            plugin: self.publication_namespace(),
            tenant: String::new(),
            user: String::new(),
            check: self.publication_check(current)?,
        };
        for _ in 0..8 {
            if !(scope.check)() {
                return Err(denied());
            }
            let published = self
                .port
                .load(scope.clone())
                .await?
                .map(|(revision, code)| JournalPublication {
                    namespace: scope.plugin.clone(),
                    revision,
                    code,
                });
            if !(scope.check)() {
                return Err(denied());
            }
            let tagged = published.as_ref().and_then(JournalPublication::local_code);
            if let Some(active) = published.as_ref().filter(|active| {
                active.code == stored
                    || local.is_some() && tagged.is_some_and(|(_, digest)| digest == code)
            }) {
                return Ok(active.clone());
            }
            // Earlier single-node rows contained only the digest. The first
            // verified mount adopts one with the same conditional write.
            let recover = previous.is_none()
                && local.is_some_and(|profile| tagged.is_none_or(|(owner, _)| owner == profile));
            if published.as_ref() != previous && !recover {
                return Err(denied());
            }
            let expected_revision = published.as_ref().map_or(0, |p| p.revision);
            let batch = JournalBatch {
                expected_revision,
                body: stored.clone(),
                ..Default::default()
            };
            if self.port.compare_and_append(scope.clone(), batch).await? {
                return Ok(JournalPublication {
                    namespace: scope.plugin,
                    revision: expected_revision + 1,
                    code: stored,
                });
            }
        }
        Err(denied())
    }

    /// Storage locks the publication row until the account transaction
    /// commits. The local activation is independently rechecked under lock.
    pub async fn commit_claim(
        &self,
        tenant: &str,
        user: &str,
        mut batch: JournalBatch,
        publication: &JournalPublication,
        current: Current,
    ) -> RuntimeResult<bool> {
        if publication.namespace != self.publication_namespace() {
            return Err(denied());
        }
        let mut scope = self.scope(tenant, user)?;
        let grant = scope.check;
        scope.check = Arc::new(move || current() && grant());
        batch.publication = Some(publication.clone());
        self.port.compare_and_append(scope, batch).await
    }
}
