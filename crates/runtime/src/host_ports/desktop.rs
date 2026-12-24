//! Wasm32-clean Desktop & Realtime Host Port contracts (`crates/runtime`).
//!
//! Zero `tokio` and zero `std::time` dependencies: all concrete native desktop
//! drivers, audio streams, and realtime model clients live outside `agistack-runtime`
//! behind [`ScopedDesktopPort`], [`DesktopAudioStream`], and [`HostRealtimeModelBinding`].

use std::any::Any;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::{RuntimeError, RuntimeResult};
use crate::security::PrincipalContext;

/// Generation-tagged lease scope stamped by [`crate::ScopedHostApi`] on every
/// desktop port invocation so leases can be revoked cleanly per plugin activation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopLeaseScope {
    pub plugin_id: String,
    pub generation: u64,
    pub lease_id: String,
}

/// Global hotkey binding descriptor submitted through [`DesktopSurfaceRequest::BindHotkeys`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopHotkeyBinding {
    pub id: String,
    pub accelerator: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Desktop surface & chrome control request (`desktop:surface`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopSurfaceRequest {
    BindHotkeys {
        bindings: Vec<DesktopHotkeyBinding>,
    },
    UnbindHotkeys {
        #[serde(default)]
        ids: Vec<String>,
    },
    OpenFloatingBar {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        route: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        payload: Option<Value>,
    },
    CloseFloatingBar,
    ResizeFloatingBar {
        width: u32,
        height: u32,
    },
    OverlayMark {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark_id: Option<String>,
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    OverlayClear {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mark_id: Option<String>,
    },
    SetTrayStatus {
        status: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tooltip: Option<String>,
    },
    SetLoginItem {
        enabled: bool,
    },
    QueryState,
}

impl DesktopSurfaceRequest {
    /// Returns `true` strictly for non-mutating surface queries allowed during
    /// parallel candidate preparation.
    pub fn is_read_only(&self) -> bool {
        matches!(self, Self::QueryState)
    }
}

/// Structured response returned by [`ScopedDesktopPort::surface_call`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopSurfaceResponse {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DesktopSurfaceResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            error: Some(error.into()),
        }
    }
}

/// Host-rendered user consent proposal (`desktop:consent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConsentProposal {
    pub title: String,
    pub summary: String,
    pub action_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_image_base64: Option<String>,
    pub request_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub requires_scroll: bool,
}

/// Outcome returned by the Host consent prompt.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopConsentVerdict {
    pub approved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Mouse button selector for [`DesktopInputRequest`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopMouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

const fn default_click_count() -> u8 {
    1
}

/// Synthesized pointer and keyboard input request (`desktop:input`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopInputRequest {
    Move {
        x: f64,
        y: f64,
    },
    Click {
        x: f64,
        y: f64,
        #[serde(default)]
        button: DesktopMouseButton,
        #[serde(default = "default_click_count")]
        clicks: u8,
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        takeover_threshold_px: Option<f64>,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default)]
        button: DesktopMouseButton,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
    },
    Scroll {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        takeover_threshold_px: Option<f64>,
    },
    TypeText {
        text: String,
    },
    KeyPress {
        key: String,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    KeyCombo {
        keys: Vec<String>,
    },
    ReleaseAll,
}

/// Structured response returned by [`ScopedDesktopPort::input_call`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopInputResponse {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DesktopInputResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            error: Some(error.into()),
        }
    }
}

/// Desktop observation, capture, accessibility, and recording request (`desktop:inspect`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopInspectRequest {
    Capabilities,
    Displays,
    Windows {
        #[serde(default)]
        include_minimized: bool,
    },
    ActiveControls {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_depth: Option<u32>,
    },
    BackgroundControls {
        window_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_depth: Option<u32>,
    },
    ForegroundIdentity,
    CaptureFrame {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    CaptureCrop {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    DirectInvoke {
        control_id: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
    },
    WindowLock {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default)]
        release: bool,
    },
    RecordStart {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        recording_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fps: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_duration_ms: Option<u64>,
    },
    RecordStop {
        recording_id: String,
    },
    Diagnostics,
}

impl DesktopInspectRequest {
    /// Returns `true` for inspect variants that mutate desktop/OS state.
    pub fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::DirectInvoke { .. }
                | Self::WindowLock { .. }
                | Self::RecordStart { .. }
                | Self::RecordStop { .. }
        )
    }

    /// Returns `true` strictly for read-only capability/topology probes permitted
    /// during parallel candidate preparation.
    pub fn is_preparation_probe(&self) -> bool {
        matches!(
            self,
            Self::Capabilities | Self::Displays | Self::Diagnostics
        )
    }
}

/// Structured response returned by [`ScopedDesktopPort::inspect_call`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopInspectResponse {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DesktopInspectResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            error: Some(error.into()),
        }
    }
}

/// Isolated browser automation request (`desktop:browser_isolated`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopBrowserRequest {
    Open {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Locate {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
    },
    Preview {
        session_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        control_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        action: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<Value>,
    },
    Commit {
        session_id: String,
        control_id: String,
        action: String,
        request_hash: String,
        consent_token: String,
    },
    Close {
        session_id: String,
    },
}

/// Structured response returned by [`ScopedDesktopPort::browser_call`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopBrowserResponse {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DesktopBrowserResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            error: Some(error.into()),
        }
    }
}

/// Discrete desktop audio control request (`desktop:audio`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopAudioRequest {
    QueryDevices,
    QueryMuteState,
    SetMuted {
        muted: bool,
    },
    PlayPcm {
        sample_rate_hz: u32,
        channels: u8,
        pcm_le_base64: String,
    },
    StopPlayback,
}

/// Structured response returned by [`ScopedDesktopPort::audio_call`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DesktopAudioResponse {
    pub ok: bool,
    #[serde(default)]
    pub data: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl DesktopAudioResponse {
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    pub fn err(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            error: Some(error.into()),
        }
    }
}

/// Parameters for opening a host-managed PCM16 audio capture stream (`desktop:audio`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DesktopAudioOpenRequest {
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub frame_ms: u16,
}

/// Single PCM16 little-endian audio frame emitted by [`DesktopAudioStream`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DesktopAudioFrame {
    pub sample_rate_hz: u32,
    pub pcm_le: Vec<u8>,
    pub rms: f32,
}

/// Wasm32-clean streaming audio capture handle decoupled from `tokio`.
#[async_trait]
pub trait DesktopAudioStream: Send + Sync {
    async fn next_frame(&mut self) -> Option<DesktopAudioFrame>;
    async fn close(&mut self) -> RuntimeResult<()>;
}

/// Host-owned desktop primitive port attached only on Desktop runtime profiles.
///
/// Cloud and Headless hosts leave this port unattached so every `desktop_*` call
/// on [`crate::ScopedHostApi`] fails closed.
#[async_trait]
pub trait ScopedDesktopPort: Send + Sync {
    async fn surface_call(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _request: DesktopSurfaceRequest,
    ) -> RuntimeResult<DesktopSurfaceResponse> {
        Err(RuntimeError::Other(
            "desktop surface port unavailable".into(),
        ))
    }

    async fn consent_request(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _proposal: DesktopConsentProposal,
    ) -> RuntimeResult<DesktopConsentVerdict> {
        Err(RuntimeError::Other(
            "desktop consent port unavailable".into(),
        ))
    }

    async fn input_call(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _request: DesktopInputRequest,
    ) -> RuntimeResult<DesktopInputResponse> {
        Err(RuntimeError::Other("desktop input port unavailable".into()))
    }

    async fn inspect_call(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _request: DesktopInspectRequest,
    ) -> RuntimeResult<DesktopInspectResponse> {
        Err(RuntimeError::Other(
            "desktop inspect port unavailable".into(),
        ))
    }

    async fn browser_call(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _request: DesktopBrowserRequest,
    ) -> RuntimeResult<DesktopBrowserResponse> {
        Err(RuntimeError::Other(
            "desktop isolated browser port unavailable".into(),
        ))
    }

    async fn audio_call(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _request: DesktopAudioRequest,
    ) -> RuntimeResult<DesktopAudioResponse> {
        Err(RuntimeError::Other("desktop audio port unavailable".into()))
    }

    async fn open_audio_stream(
        &self,
        _principal: &PrincipalContext,
        _scope: DesktopLeaseScope,
        _request: DesktopAudioOpenRequest,
    ) -> RuntimeResult<Box<dyn DesktopAudioStream>> {
        Err(RuntimeError::Other(
            "desktop audio stream port unavailable".into(),
        ))
    }

    async fn release_plugin_generation(
        &self,
        plugin_id: &str,
        generation: u64,
    ) -> RuntimeResult<()>;

    async fn revoke_plugin(&self, plugin_id: &str) -> RuntimeResult<()>;
}

/// Serializable metadata describing the currently bound active realtime model handle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRealtimeModelMetadata {
    pub owner_plugin: String,
    pub provider: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
}

/// Zero-copy capability-gated active realtime model binding stored inside [`crate::HostKernel`].
///
/// Mirrors [`crate::HostModelBinding`]: concrete runtime types stay erased behind
/// `Arc<dyn Any + Send + Sync>` so `agistack-runtime` stays 100% `wasm32-unknown-unknown` clean.
#[derive(Clone)]
pub struct HostRealtimeModelBinding {
    pub metadata: HostRealtimeModelMetadata,
    owner_generation: u64,
    handle: Arc<dyn Any + Send + Sync>,
}

impl std::fmt::Debug for HostRealtimeModelBinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostRealtimeModelBinding")
            .field("metadata", &self.metadata)
            .field("owner_generation", &self.owner_generation)
            .finish()
    }
}

impl HostRealtimeModelBinding {
    pub fn new<T: Send + Sync + 'static>(
        owner_plugin: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
        base_url: Option<String>,
        handle: Arc<T>,
    ) -> Self {
        Self {
            metadata: HostRealtimeModelMetadata {
                owner_plugin: owner_plugin.into(),
                provider: provider.into(),
                model: model.into(),
                base_url,
            },
            owner_generation: 0,
            handle,
        }
    }

    pub fn with_owner_generation(mut self, generation: u64) -> Self {
        self.owner_generation = generation;
        self
    }

    pub fn owner_generation(&self) -> u64 {
        self.owner_generation
    }

    pub fn downcast<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        Arc::clone(&self.handle).downcast::<T>().ok()
    }
}
