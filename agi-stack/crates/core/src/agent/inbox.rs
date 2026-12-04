//! Run-input ordering and fencing rules for a host-bound Agent inbox.
//! This reference state machine is not durable by itself. A storage adapter
//! must bind the exact authorized run and commit a transition atomically with
//! its own compare-and-set. Do not acknowledge before persisting application.

use std::num::NonZeroU64;

use crate::{CoreError, CoreResult};

const MAX_ID_BYTES: usize = 128;
const MAX_BODY_BYTES: usize = 16 * 1024;
const MAX_ENTRIES: usize = 256;

/// Routing intent, not a message role or permission. In particular, Inject
/// must never grant plugin privileges or promote input to a system message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxLane {
    FollowUp,
    Steer,
    Inject,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxScope {
    tenant: String,
    project: String,
    account: String,
    session: String,
    run: String,
}

fn valid_id(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= MAX_ID_BYTES && !value.chars().any(char::is_control)
}

impl InboxScope {
    /// The trusted host supplies these IDs only after existing authorization.
    /// Constructing a scope does not establish authorization.
    pub fn from_authorized_run(
        tenant: &str,
        project: &str,
        account: &str,
        session: &str,
        run: &str,
    ) -> CoreResult<Self> {
        if ![tenant, project, account, session, run]
            .into_iter()
            .all(valid_id)
        {
            return Err(invalid("invalid scope identity"));
        }
        Ok(Self {
            tenant: tenant.into(),
            project: project.into(),
            account: account.into(),
            session: session.into(),
            run: run.into(),
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxInput {
    sequence: u64,
    request_id: String,
    lane: InboxLane,
    body: String,
}

impl InboxInput {
    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn lane(&self) -> InboxLane {
        self.lane
    }

    pub fn body(&self) -> &str {
        &self.body
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InboxClaim {
    scope: InboxScope,
    epoch: NonZeroU64,
    input: InboxInput,
}

impl InboxClaim {
    pub fn input(&self) -> &InboxInput {
        &self.input
    }

    pub fn epoch(&self) -> NonZeroU64 {
        self.epoch
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxDisposition {
    Applied,
    Rejected,
}

#[derive(Debug)]
struct Entry {
    input: InboxInput,
    claimed_epoch: Option<NonZeroU64>,
    disposition: Option<InboxDisposition>,
}

/// Reference transition model, local to one exact scope. No wall clock, I/O,
/// provider, process context or authority is exposed to input content.
pub struct AgentInbox {
    scope: InboxScope,
    active_epoch: Option<NonZeroU64>,
    entries: Vec<Entry>,
}

fn invalid(reason: &str) -> CoreError {
    CoreError::Plan(format!("agent inbox: {reason}"))
}

impl AgentInbox {
    pub fn new_for_authorized_run(scope: InboxScope) -> Self {
        Self {
            scope,
            active_epoch: None,
            entries: vec![],
        }
    }

    /// Host-obtained execution fence. A storage adapter must verify the
    /// allocator/generation; inputs never choose this value.
    pub fn activate_epoch(&mut self, epoch: NonZeroU64) -> CoreResult<()> {
        if self.active_epoch.is_some_and(|previous| epoch < previous) {
            return Err(invalid("execution fence moved backwards"));
        }
        self.active_epoch = Some(epoch);
        Ok(())
    }

    pub fn enqueue(
        &mut self,
        request_id: &str,
        lane: InboxLane,
        body: &str,
    ) -> CoreResult<InboxInput> {
        if !valid_id(request_id) || body.trim().is_empty() || body.len() > MAX_BODY_BYTES {
            return Err(invalid("invalid input identity or body"));
        }
        if let Some(found) = self
            .entries
            .iter()
            .find(|entry| entry.input.request_id == request_id)
        {
            if found.input.lane == lane && found.input.body == body {
                return Ok(found.input.clone());
            }
            return Err(invalid("request already recorded with different content"));
        }
        // Retain settled records for deduplication throughout this run; no
        // automatic eviction may make a completed request executable again.
        if self.entries.len() == MAX_ENTRIES {
            return Err(invalid("run input limit reached"));
        }
        let input = InboxInput {
            sequence: self.entries.len() as u64 + 1,
            request_id: request_id.into(),
            lane,
            body: body.into(),
        };
        self.entries.push(Entry {
            input: input.clone(),
            claimed_epoch: None,
            disposition: None,
        });
        Ok(input)
    }

    /// Host chooses the lane at a checkpoint or new turn; FIFO within a lane.
    /// Repeated polls return the same unfinished head. A new active epoch can
    /// recover it without authorizing the previous one to settle it.
    pub fn claim_next(
        &mut self,
        lane: InboxLane,
        epoch: NonZeroU64,
    ) -> CoreResult<Option<InboxClaim>> {
        self.require_current(epoch)?;
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.input.lane == lane && entry.disposition.is_none())
        else {
            return Ok(None);
        };
        entry.claimed_epoch = Some(epoch);
        Ok(Some(InboxClaim {
            scope: self.scope.clone(),
            epoch,
            input: entry.input.clone(),
        }))
    }

    /// Acknowledge only the same scoped lease and exact input identity after
    /// its result is durable. Same-epoch retries are idempotent, never mutable.
    pub fn settle(&mut self, claim: &InboxClaim, disposition: InboxDisposition) -> CoreResult<()> {
        self.require_current(claim.epoch)?;
        if claim.scope != self.scope {
            return Err(invalid("claim belongs to a different run scope"));
        }
        let Some(entry) = self
            .entries
            .iter_mut()
            .find(|entry| entry.claimed_epoch == Some(claim.epoch) && entry.input == claim.input)
        else {
            return Err(invalid("claim is not current"));
        };
        if entry
            .disposition
            .is_some_and(|before| before != disposition)
        {
            return Err(invalid("claim already settled differently"));
        }
        entry.disposition = Some(disposition);
        Ok(())
    }

    fn require_current(&self, epoch: NonZeroU64) -> CoreResult<()> {
        if self.active_epoch == Some(epoch) {
            Ok(())
        } else {
            Err(invalid("inactive execution fence"))
        }
    }
}
