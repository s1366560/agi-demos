//! Wire DTOs for Phase 5 dynamic extensions (Section 3.6):
//! - Bidirectional `runtime_inspect(scope: "client_slots")` reply payload.
//! - Session-scoped dual-plane dynamic plugin lifecycle & render error feedback.
//! - Agent-First plugin recommendation ActionCard confirmation.

use agistack_plugins::client_slots::{
    ClientSlotEntry, ClientSlotErrorSummary, ClientSlotNode, ClientSlotsSnapshot,
};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ClientSlotEntryDto {
    pub id: String,
    pub plugin_id: String,
    pub rev: Option<String>,
    pub scope: String,
    pub order: i32,
    pub match_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ClientSlotNodeDto {
    pub name: String,
    pub mode: String,
    pub entries: Vec<ClientSlotEntryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ClientSlotErrorSummaryDto {
    pub slot: String,
    pub entry_id: String,
    pub plugin_id: String,
    pub rev: Option<String>,
    pub session_id: Option<String>,
    pub error_name: String,
    pub message: String,
    #[ts(type = "number")]
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct ClientSlotsReplyRequest {
    pub request_id: String,
    pub session_id: Option<String>,
    pub slots: Vec<ClientSlotNodeDto>,
    pub errors: Vec<ClientSlotErrorSummaryDto>,
}

impl From<ClientSlotsReplyRequest> for ClientSlotsSnapshot {
    fn from(req: ClientSlotsReplyRequest) -> Self {
        Self {
            session_id: req.session_id,
            slots: req
                .slots
                .into_iter()
                .map(|slot| ClientSlotNode {
                    name: slot.name,
                    mode: slot.mode,
                    entries: slot
                        .entries
                        .into_iter()
                        .map(|e| ClientSlotEntry {
                            id: e.id,
                            plugin_id: e.plugin_id,
                            rev: e.rev,
                            scope: e.scope,
                            order: e.order,
                            match_key: e.match_key,
                        })
                        .collect(),
                })
                .collect(),
            errors: req
                .errors
                .into_iter()
                .map(|e| ClientSlotErrorSummary {
                    slot: e.slot,
                    entry_id: e.entry_id,
                    plugin_id: e.plugin_id,
                    rev: e.rev,
                    session_id: e.session_id,
                    error_name: e.error_name,
                    message: e.message,
                    timestamp_ms: e.timestamp_ms,
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionPluginDecisionRequest {
    pub plugin_id: String,
    pub rev: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
pub struct SessionPluginRenderErrorRequest {
    pub error: ClientSlotErrorSummaryDto,
}
