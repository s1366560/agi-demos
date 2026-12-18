//! Project-wide scheduler ownership. Hosts running the same published code
//! join one epoch. Moving to different code requires a witness for the exact
//! previous epoch in this factory. A cold or stale peer cannot promote itself.
use super::ledger::{ScheduleLedger, State};
use super::*;
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Writer {
    code: String,
    epoch: String,
}

#[derive(Clone, Default)]
pub(crate) struct History(Arc<Mutex<Option<Writer>>>);

#[derive(Clone, Default)]
pub(crate) struct Authority {
    history: History,
    lease: Arc<OnceLock<Writer>>,
}

pub(super) fn conflict() -> RuntimeError {
    RuntimeError::Other("schedule writer changed".into())
}

impl Authority {
    pub(crate) fn new(history: History) -> Self {
        Self {
            history,
            ..Self::default()
        }
    }
    pub(super) fn verify(&self, writer: &Option<Writer>) -> RuntimeResult<()> {
        match (self.lease.get(), writer) {
            (Some(current), Some(remote)) if current == remote => Ok(()),
            _ => Err(conflict()),
        }
    }
    pub(super) async fn enter(
        &self,
        ledger: &dyn ScheduleLedger,
        host: &ScopedHostApi,
    ) -> RuntimeResult<()> {
        if !ledger.shared() || self.lease.get().is_some() {
            return Ok(());
        }
        let code = host
            .policy_artifact()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("native:{}", host.manifest().version));
        let mut previous = self.history.0.lock().await;
        for _ in 0..8 {
            if !host.is_current() {
                return Err(conflict());
            }
            let (revision, mut state) = match ledger.load().await? {
                Some((n, raw)) => (n, State::decode(&raw)?),
                None => (0, State::default()),
            };
            let writer = if let Some(remote) = state.writer.as_ref().filter(|w| w.code == code) {
                remote.clone()
            } else {
                if state.writer != *previous {
                    return Err(conflict());
                }
                let writer = Writer {
                    code: code.clone(),
                    epoch: uuid::Uuid::new_v4().to_string(),
                };
                state.writer = Some(writer.clone());
                if !ledger
                    .commit(
                        revision,
                        state.encode()?,
                        None,
                        super::ledger::granted(
                            host,
                            super::ledger::system_scope(host),
                            super::ledger::system_scope(host),
                        ),
                    )
                    .await?
                {
                    continue;
                }
                writer
            };
            if !host.is_current() {
                return Err(conflict());
            }
            *previous = Some(writer.clone());
            self.lease.set(writer).map_err(|_| conflict())?;
            return Ok(());
        }
        Err(conflict())
    }
}
