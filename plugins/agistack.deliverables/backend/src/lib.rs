//! Structured session cards with authorized access to workspace review.
mod service;
pub use agistack_deliverables_contracts::{
    DeliverableDto as DeliverableItem, DELIVERABLES_PLUGIN_ID, PRESENT_DELIVERABLE_TOOL,
};
pub use service::{DeliverableStore, DeliverablesService, DeliverablesTools};

#[cfg(feature = "in-host")]
mod native;
#[cfg(feature = "in-host")]
mod review;
#[cfg(feature = "in-host")]
pub use native::{DeliverablesFactory, DeliverablesPlugin};
#[cfg(feature = "in-host")]
pub use review::FixedWorkspaceReview;
