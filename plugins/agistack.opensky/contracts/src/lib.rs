//! Public `agistack.opensky` contracts, identifiers, and UI/API DTOs.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const OPENSKY_PLUGIN_ID: &str = "agistack.opensky";
pub const CAPABILITY_DESKTOP_ASSISTANT: &str = "capability:desktop-assistant";
pub const TOOL_DESKTOP: &str = "desktop";

/// Risk classification for a desktop action or control target.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum RiskCostDto {
    #[default]
    None,
    Pay,
    Delete,
    Run,
    Send,
    Record,
    Move,
    Agree,
    Unknown,
}

/// Closed-set desktop action item submitted to `validate_desktop_batch` and `tools.invoke.desktop`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct DesktopActionDto {
    pub action: String,
    pub effect: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub to_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub to_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub w: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub h: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub dx: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub dy: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
    #[serde(default, alias = "ref", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub control_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_ms: Option<u64>,
}

/// One numbered badge projected over a desktop control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyBadgeDto {
    pub number: u32,
    pub control_ref: String,
    pub label: String,
    pub role: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub target_x: f64,
    pub target_y: f64,
}

/// Runtime status returned by `GET /api/v1/p/agistack.opensky/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyStatusDto {
    pub mounted: bool,
    pub active: bool,
    pub mode: String,
    pub locale: String,
    pub model_bound: bool,
    pub realtime_bound: bool,
    pub active_model: Option<String>,
    pub active_realtime_model: Option<String>,
    pub window_locked: bool,
    pub locked_window_title: Option<String>,
    pub selected_display_id: Option<String>,
    pub voice_active: bool,
    pub recording_active: bool,
    pub active_workflow_id: Option<String>,
    pub learning_workflow_name: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_at_ms: u64,
}

/// Request payload for `POST /api/v1/p/agistack.opensky/command`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyCommandRequest {
    pub text: String,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub display_id: Option<String>,
    #[serde(default)]
    pub window_only: Option<bool>,
}

/// Response payload for `POST /api/v1/p/agistack.opensky/command`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyCommandResponse {
    pub command_id: String,
    pub handled_locally: bool,
    pub status: String,
    pub message: String,
    #[serde(default)]
    pub risk_cost: Option<RiskCostDto>,
    #[serde(default)]
    pub needs_hand: bool,
    #[serde(default)]
    pub actions: Vec<DesktopActionDto>,
}

/// Live SSE event emitted by `GET /api/v1/p/agistack.opensky/stream`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum OpenskyStreamEvent {
    Status {
        status: OpenskyStatusDto,
    },
    Note {
        text: String,
        #[cfg_attr(test, ts(type = "number"))]
        timestamp_ms: u64,
    },
    Transcript {
        text: String,
        is_final: bool,
        locale: String,
    },
    VoiceLevel {
        rms: f32,
        active: bool,
        muted: bool,
        #[cfg_attr(test, ts(type = "number"))]
        timestamp_ms: u64,
    },
    ActionProposed {
        command_id: String,
        action: DesktopActionDto,
        risk_cost: RiskCostDto,
        needs_hand: bool,
        proposal: String,
    },
    ActionCompleted {
        command_id: String,
        action: String,
        ok: bool,
        detail: Option<String>,
    },
    ConsentRequired {
        request_id: String,
        title: String,
        summary: String,
        risk_cost: RiskCostDto,
        needs_hand: bool,
    },
    ConsentResolved {
        request_id: String,
        approved: bool,
        reason: Option<String>,
    },
    BadgesUpdated {
        badges: Vec<OpenskyBadgeDto>,
    },
    WorkflowProgress {
        workflow_id: String,
        run_id: String,
        step_index: usize,
        total_steps: usize,
        status: String,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Request payload for `POST /api/v1/p/agistack.opensky/voice`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyVoiceActionRequest {
    /// `"start" | "stop" | "interrupt"`
    pub action: String,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub display_id: Option<String>,
    #[serde(default)]
    pub window_only: Option<bool>,
}

/// Live voice session state and setup guidance returned by `GET/POST /voice`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyVoiceStatusDto {
    pub active: bool,
    pub state: String,
    pub realtime_bound: bool,
    pub needs_realtime_model: bool,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub sample_rate_hz: Option<u32>,
    pub muted: bool,
    pub rms: f32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub setup_hint: Option<String>,
}

/// One compiled step inside a saved Opensky workflow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyWorkflowStepDto {
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub dy: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub raw_line: String,
}

/// Saved replayable desktop workflow definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyWorkflowDto {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub version: u32,
    pub steps: Vec<OpenskyWorkflowStepDto>,
    #[serde(default)]
    pub variables: Vec<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub created_at_ms: u64,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_at_ms: u64,
}

/// Request payload for `POST /api/v1/p/agistack.opensky/workflows/{id}/run`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyWorkflowRunRequest {
    #[serde(default)]
    pub variables: BTreeMap<String, String>,
    #[serde(default)]
    pub display_id: Option<String>,
    #[serde(default)]
    pub window_only: Option<bool>,
}

/// Active workflow learning lesson draft state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyLessonDto {
    pub active: bool,
    pub name: Option<String>,
    pub steps: Vec<String>,
    pub max_steps: usize,
    pub failed: bool,
    pub draft_command: Option<String>,
}

/// Single diagnostic check row returned inside [`OpenskyDiagnosticsDto`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyDiagnosticItemDto {
    pub name: String,
    pub ok: bool,
    pub skipped: bool,
    pub detail: String,
}

/// Non-destructive desktop diagnostics payload returned by `GET /diagnostics`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyDiagnosticsDto {
    pub platform: String,
    pub all_ok: bool,
    pub items: Vec<OpenskyDiagnosticItemDto>,
    #[cfg_attr(test, ts(type = "number"))]
    pub checked_at_ms: u64,
}

/// Tenant-scoped Opensky settings persisted through Host settings storage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskySettingsDto {
    pub locale: String,
    pub hotkey: String,
    pub window_only: bool,
    pub voice_enabled: bool,
    pub selected_display_id: Option<String>,
    pub show_overlay_marks: bool,
    pub max_recording_seconds: u8,
    pub require_hand_for_risky: bool,
}

impl Default for OpenskySettingsDto {
    fn default() -> Self {
        Self {
            locale: "auto".to_string(),
            hotkey: "CommandOrControl+Shift+Space".to_string(),
            window_only: false,
            voice_enabled: false,
            selected_display_id: None,
            show_overlay_marks: true,
            max_recording_seconds: 15,
            require_hand_for_risky: true,
        }
    }
}

/// Short screen recording metadata returned by `/recordings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyRecordingDto {
    pub id: String,
    pub status: String,
    pub duration_seconds: u8,
    pub display_id: Option<String>,
    pub window_id: Option<String>,
    pub output_path: Option<String>,
    #[cfg_attr(test, ts(type = "number"))]
    pub started_at_ms: u64,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub completed_at_ms: Option<u64>,
}

/// Connected display topology entry returned by `/displays`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct OpenskyDisplayDto {
    pub id: String,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
    pub rotation: u16,
    pub is_primary: bool,
    pub is_selected: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contracts_roundtrip_serde() {
        let settings = OpenskySettingsDto::default();
        let json = serde_json::to_string(&settings).expect("serialize settings");
        let parsed: OpenskySettingsDto = serde_json::from_str(&json).expect("deserialize settings");
        assert_eq!(parsed, settings);

        let action = DesktopActionDto {
            action: "click".into(),
            effect: "none".into(),
            x: Some(500.0),
            y: Some(250.0),
            to_x: None,
            to_y: None,
            w: None,
            h: None,
            dx: None,
            dy: None,
            text: None,
            control_ref: None,
            duration_ms: None,
        };
        let action_json = serde_json::to_string(&action).expect("serialize action");
        let parsed_action: DesktopActionDto =
            serde_json::from_str(&action_json).expect("deserialize action");
        assert_eq!(parsed_action, action);
    }
}
