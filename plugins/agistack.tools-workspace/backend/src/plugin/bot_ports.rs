//! The workspace provider owns filesystem reads and subprocess dispatch.
mod changes;
mod folders;
mod inventory;
mod providers;
mod selection;
use agistack_bot_contracts::ports::{
    authorize, enabled, error, principal, text, FILE_GRANT, PUBLIC_HTTPS, REFERENCE,
    REFERENCE_GRANT, ROOT, WORKSPACE,
};
pub(crate) use providers::{register_reference, register_workspace};
