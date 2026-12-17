//! Public contracts for agistack.deliverables.
use serde::{Deserialize, Serialize};

pub const DELIVERABLES_PLUGIN_ID: &str = "agistack.deliverables";
pub const PRESENT_DELIVERABLE_TOOL: &str = "present_deliverable";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct DeliverableDto {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub kind: String,
    pub content: String,
    pub path: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct DeliverablePage {
    pub items: Vec<DeliverableDto>,
    pub next_cursor: Option<usize>,
}
