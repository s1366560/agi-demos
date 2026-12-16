//! Persistent settings and profile-level optimistic transactions.
pub(crate) mod commit;
mod partial;
pub(crate) mod patch;
mod row_removal;
pub(crate) mod settings;
pub(crate) mod transaction;
