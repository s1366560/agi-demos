//! Public `agistack.cua` contracts, topics, and UI/API DTOs.
use serde::{Deserialize, Serialize};

pub const CUA_PLUGIN_ID: &str = "agistack.cua";

pub const TOOL_CUA: &str = "cua";
pub const TOOL_CUA_RUN_CODE: &str = "cua_run_code";
pub const TOOL_CUA_RESET: &str = "cua_reset";
pub const TOOL_CUA_GET_API_REFERENCE: &str = "cua_get_api_reference";

pub const TOPIC_CUA_OPERATION_SUBMIT: &str = "cua.operation.submit";
pub const TOPIC_CUA_OPERATION_PREPARE: &str = "cua.operation.prepare";

/// OS-level system permissions managed through the Computer Use settings view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum CuaSystemPermission {
    Accessibility,
    ScreenRecording,
}

/// Observed grant status for an OS-level system permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum CuaPermissionStatus {
    Granted,
    Denied,
    NotDetermined,
    Unknown,
}

/// Persisted per-application decision displayed in Saved Application Permissions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub enum CuaApplicationDecision {
    AlwaysAllow,
    AlwaysDeny,
}

/// Responsible process metadata for OS permission attribution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaPermissionProcessDto {
    pub name: String,
    pub path: Option<String>,
    pub bundle_id: Option<String>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub pid: Option<u32>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub parent_pid: Option<u32>,
}

/// Platform-tagged OS permission observation (mirroring DSH `CuaSystemPermissionState`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaSystemPermissionStateDto {
    /// `"darwin" | "windows" | "linux" | "unsupported"`
    pub platform: String,
    pub accessibility: CuaPermissionStatus,
    pub screen_recording: CuaPermissionStatus,
    pub desktop_locked: Option<bool>,
    pub capture_available: Option<bool>,
    pub elevated: Option<bool>,
    pub helper_available: bool,
    // Native support, independent of the user's system input policy.
    #[serde(default)]
    pub supports_system_input: Option<bool>,
    pub helper_error: Option<String>,
    pub recovery_guidance: Option<String>,
    pub responsible_process: Option<CuaPermissionProcessDto>,
}

/// One saved application permission row (Always allow or Always deny).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaApplicationGrantDto {
    pub id: String,
    pub app_name: String,
    pub executable_path: Option<String>,
    pub icon_target: Option<String>,
    pub decision: CuaApplicationDecision,
    #[cfg_attr(test, ts(type = "number"))]
    pub updated_at_ms: u64,
}

/// Saved application grants and refusals (session-only grants stay internal).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaApplicationStateDto {
    pub grants: Vec<CuaApplicationGrantDto>,
    pub refusals: Vec<CuaApplicationGrantDto>,
    pub persistence_available: bool,
}

/// System mouse/keyboard input policy configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaSystemInputConfigDto {
    pub blocked: bool,
    pub writable: bool,
    pub supported: bool,
}

/// Plugin runtime status payload returned by `GET /api/v1/p/agistack.cua/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaStatusDto {
    pub mounted: bool,
    pub connected: bool,
    pub mode: String,
    pub provider_name: String,
    pub platform: String,
    pub helper_bin: String,
    pub system_input_blocked: bool,
    pub active_sessions: usize,
}

/// Request payload for `POST /access/system-input`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct SetSystemInputBlockedRequest {
    pub blocked: bool,
}

/// Request payload for `POST /access/request-permission` and `POST /access/open-settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaPermissionActionRequest {
    pub permission: CuaSystemPermission,
    #[serde(default)]
    pub locale: Option<String>,
}

/// Request payload for `POST /access/revoke` and `POST /access/retry-approval`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaApplicationIdRequest {
    pub id: String,
}

/// Explicit desktop permission decision for one exact application ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaApplicationDecisionRequest {
    pub id: String,
    pub decision: CuaApplicationDecision,
}

/// Event payload published on `cua.operation.submit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaOperationSubmitEventDto {
    pub session_id: String,
    pub method: String,
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    pub window_id: Option<String>,
    pub use_system_input: Option<bool>,
}

/// Event payload published on `cua.operation.prepare`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../src/generated/"))]
pub struct CuaOperationPrepareEventDto {
    pub session_id: String,
    pub method: String,
    pub window_id: Option<String>,
    pub input_kind: Option<String>,
}
