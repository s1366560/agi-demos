//! Canonical 3-frame WebSocket wire contracts and terminal WS frame DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::session::SessionSnapshotDto;
use crate::session_events::SessionEventDto;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "frame", rename_all = "snake_case")]
pub enum StreamFrameDto {
    Start {
        turn: u32,
        step: u32,
    },
    TextDelta {
        turn: u32,
        step: u32,
        text: String,
    },
    ThinkingDelta {
        turn: u32,
        step: u32,
        text: String,
    },
    ToolCallDelta {
        turn: u32,
        step: u32,
        call_id: String,
        #[serde(default)]
        #[ts(optional)]
        name: Option<String>,
        delta: String,
    },
    End {
        turn: u32,
        step: u32,
        interrupted: bool,
    },
}

/// The 3 canonical WebSocket server-to-client wire frames (plus terminal error).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "wire", rename_all = "snake_case")]
pub enum ServerWireFrame {
    SessionEvent {
        session_id: String,
        event: SessionEventDto,
    },
    StreamFrame {
        session_id: String,
        frame: StreamFrameDto,
    },
    Projection {
        session_id: String,
        snapshot: SessionSnapshotDto,
    },
    Error {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        operation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        failure: Option<crate::recovery::FailureInfo>,
        message: String,
    },
}

/// Canonical WebSocket client-to-server commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientWireCommand {
    Subscribe {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number | null")]
        after_seq: Option<u64>,
    },
    SendMessage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        operation_id: Option<String>,
        session_id: String,
        message: String,
        #[serde(default)]
        preset_id: Option<String>,
        #[serde(default)]
        attachment_ids: Vec<String>,
    },
    Steer {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        operation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_turn: Option<u32>,
        session_id: String,
        message: String,
    },
    Cancel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        operation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_turn: Option<u32>,
        session_id: String,
    },
    ResolveApproval {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        operation_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_turn: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        expected_approval_ms: Option<i64>,
        session_id: String,
        call_id: String,
        decision: String,
        #[serde(default)]
        text: Option<String>,
    },
}

impl ClientWireCommand {
    pub fn operation_id(&self) -> Option<&str> {
        match self {
            Self::Subscribe { .. } => None,
            Self::SendMessage { operation_id, .. }
            | Self::Steer { operation_id, .. }
            | Self::Cancel { operation_id, .. }
            | Self::ResolveApproval { operation_id, .. } => operation_id.as_deref(),
        }
    }

    pub fn session_id(&self) -> &str {
        match self {
            Self::Subscribe { session_id, .. }
            | Self::SendMessage { session_id, .. }
            | Self::Steer { session_id, .. }
            | Self::Cancel { session_id, .. }
            | Self::ResolveApproval { session_id, .. } => session_id,
        }
    }
}

/// IDs are opaque and URL-safe. A malformed ID must never fall back to a
/// legacy non-idempotent command.
pub fn valid_operation_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(
    export,
    export_to = "../../../packages/plugin-contracts/src/generated/"
)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalServerFrame {
    Output { data: String },
    Exit { message: String },
}
