//! Structured session cards with authorized access to workspace review.
pub use agistack_deliverables_contracts::{
    DeliverableDto as DeliverableItem, DELIVERABLES_PLUGIN_ID, PRESENT_DELIVERABLE_TOOL,
};

#[cfg(feature = "in-host")]
mod native;
#[cfg(feature = "in-host")]
mod review;
#[cfg(feature = "in-host")]
mod service;
#[cfg(feature = "in-host")]
pub use native::{DeliverablesFactory, DeliverablesPlugin};
#[cfg(feature = "in-host")]
pub use review::FixedWorkspaceReview;
#[cfg(feature = "in-host")]
pub use service::{DeliverableStore, DeliverablesService, DeliverablesTools};

#[cfg(all(target_arch = "wasm32", not(feature = "in-host")))]
mod guest;
