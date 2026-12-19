//! Persistent settings and profile-level optimistic transactions.
pub(crate) mod commit;
mod partial;
pub(crate) mod patch;
mod policy_change;
mod row_removal;
mod secret;
pub(crate) mod settings;
pub(crate) mod transaction;
