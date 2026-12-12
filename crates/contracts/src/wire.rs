//! Canonical 3-frame WebSocket wire contracts and terminal WS frame DTOs.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::session::SessionSnapshotDto;
use crate::session_events::SessionEventDto;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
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
#[ts(export, export_to = "../../../apps/web/src/generated/")]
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
        message: String,
    },
}

/// Canonical WebSocket client-to-server commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientWireCommand {
    Subscribe {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number | null")]
        after_seq: Option<u64>,
    },
    SendMessage {
        session_id: String,
        message: String,
        #[serde(default)]
        preset_id: Option<String>,
        #[serde(default)]
        attachment_ids: Vec<String>,
    },
    Steer {
        session_id: String,
        message: String,
    },
    Cancel {
        session_id: String,
    },
    ResolveApproval {
        session_id: String,
        call_id: String,
        decision: String,
        #[serde(default)]
        text: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalClientFrame {
    Input { data: String },
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../../../apps/web/src/generated/")]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalServerFrame {
    Output { data: String },
    Exit { message: String },
}
