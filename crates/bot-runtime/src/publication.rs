//! A factory witnesses its previous successful publication. Cold fleet nodes
//! can only join matching code. The Host can recover a verified single-node
//! installation. Re-activating A after B never revives the earlier A ticket.
use super::*;
use agistack_runtime::journal::JournalPublication;
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct Publication {
    last: Arc<Mutex<Option<JournalPublication>>>,
    instance: String,
}

impl Default for Publication {
    fn default() -> Self {
        Self {
            last: Default::default(),
            instance: id(),
        }
    }
}

#[derive(Clone)]
pub(super) struct Release {
    previous: Publication,
    code: String,
    ticket: Arc<std::sync::OnceLock<JournalPublication>>,
}
impl Release {
    pub(super) fn new(previous: &Publication, code: &str) -> Self {
        Self {
            previous: previous.clone(),
            code: code.to_string(),
            ticket: Default::default(),
        }
    }
}

impl Runtime {
    /// This activation obtained a ticket at least once. The storage
    /// transaction still verifies it against the fleet on each new claim.
    pub fn published(&self) -> bool {
        self.release.ticket.get().is_some()
    }

    pub fn with_publication(mut self, previous: &Publication, code: &str) -> Self {
        self.release = Release::new(previous, code);
        self
    }

    pub async fn publish(&self) -> Result<()> {
        if !self.ports.is_current() {
            return Err("inactive worker".into());
        }
        let mut previous = self.release.previous.last.lock().await;
        if self.published() {
            return Ok(());
        }
        let ports = self.ports.clone();
        let ticket = self
            .store
            .publish(
                &self.release.code,
                previous.as_ref(),
                Arc::new(move || ports.is_current()),
            )
            .await?;
        *previous = Some(ticket.clone());
        self.release
            .ticket
            .set(ticket)
            .map_err(|_| "duplicate publication".into())
    }

    pub(super) fn worker_instance(&self) -> Option<String> {
        // A bridge handle belongs to this process, not to one code version.
        self.store
            .shared_scheduling()
            .then(|| self.release.previous.instance.clone())
    }

    pub(super) fn claim_store(&self) -> Result<Store> {
        let ticket = self.release.ticket.get().ok_or("inactive worker")?;
        Ok(self.store.claiming(ticket.clone(), self.ports.clone()))
    }
}
