//! Exclusive single-provider CUA registry (mirroring DSH `ctx.computerUse`) plus
//! pluggable `--helper-bin` and in-process mock providers.
use std::collections::BTreeMap;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

use agistack_cua_contracts::{
    CuaPermissionProcessDto, CuaPermissionStatus, CuaSystemPermission, CuaSystemPermissionStateDto,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::client::{CuaCallContext, CuaClient};
use crate::dsh_protocol::{DshCuaError, DshCuaRequest, DSH_CUA_METHODS};
use crate::session_state::CuaHeldInput;

/// Native or mock desktop provider backing `agistack.cua`.
#[async_trait]
pub trait CuaProvider: Send + Sync {
    fn provider_name(&self) -> &str;
    fn platform(&self) -> &str;

    /// Dispatch a validated DSH operation for `session_id`.
    async fn dispatch(&self, session_id: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError>;

    /// Observe OS-level system permissions independently of saved app grants.
    async fn system_status(&self) -> CuaSystemPermissionStateDto;

    /// Trigger OS permission prompt (macOS) or return current observation.
    async fn request_permission(
        &self,
        _permission: CuaSystemPermission,
        _locale: &str,
    ) -> Result<CuaSystemPermissionStateDto, DshCuaError> {
        Ok(self.system_status().await)
    }

    /// Open OS privacy settings pane when supported by the platform helper.
    async fn open_settings(
        &self,
        _permission: CuaSystemPermission,
        _locale: &str,
    ) -> Result<(), DshCuaError> {
        Ok(())
    }

    /// Optional PNG data URL icons keyed by icon target / executable path.
    async fn application_icons(&self, _targets: &[String]) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    /// Release inputs and retire native handles when resetting a session.
    async fn reset_session(&self, session_id: &str) -> Result<Value, DshCuaError> {
        self.release_held_inputs(session_id).await
    }

    /// Release any held keys or mouse buttons owned by `session_id`.
    async fn release_held_inputs(&self, session_id: &str) -> Result<Value, DshCuaError> {
        self.dispatch(
            session_id,
            &DshCuaRequest {
                method: "releaseHeldInputs".into(),
                params: json!({}),
            },
        )
        .await
    }
}

struct RegisteredSlot {
    name: String,
    provider: Arc<dyn CuaProvider>,
}

/// Exclusive single-provider registry matching DSH `ctx.computerUse`.
/// A second registration fails even when repeating the same provider name.
#[derive(Default)]
pub struct CuaProviderRegistry {
    slot: Mutex<Option<RegisteredSlot>>,
}

impl CuaProviderRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &self,
        name: impl Into<String>,
        provider: Arc<dyn CuaProvider>,
    ) -> Result<(), DshCuaError> {
        let name = name.into();
        let mut guard = self.slot.lock().expect("provider registry lock");
        if let Some(existing) = guard.as_ref() {
            return Err(DshCuaError::new(
                "PROVIDER_ALREADY_REGISTERED",
                format!(
                    "computer-use provider '{}' is already registered; cannot register '{}'",
                    existing.name, name
                ),
            ));
        }
        *guard = Some(RegisteredSlot { name, provider });
        Ok(())
    }

    pub fn unregister(&self, name: &str) -> bool {
        let mut guard = self.slot.lock().expect("provider registry lock");
        if guard.as_ref().is_some_and(|s| s.name == name) {
            *guard = None;
            return true;
        }
        false
    }

    pub fn current(&self) -> Option<(String, Arc<dyn CuaProvider>)> {
        let guard = self.slot.lock().expect("provider registry lock");
        guard
            .as_ref()
            .map(|slot| (slot.name.clone(), Arc::clone(&slot.provider)))
    }
}

/// Native `--helper-bin` stdio JSON-RPC provider bridging `CuaClient` to the DSH protocol.
pub struct HelperCuaProvider {
    input: tokio::sync::Mutex<()>,
    name: String,
    platform: String,
    helper_bin: Option<String>,
    client: Arc<CuaClient>,
}

impl HelperCuaProvider {
    pub fn new(client: Arc<CuaClient>, helper_bin: Option<String>) -> Self {
        let platform = current_platform_tag().to_string();
        let name = match platform.as_str() {
            "darwin" => "cua-macos",
            "windows" => "cua-windows",
            "linux" => "cua-linux",
            _ => "cua-helper",
        }
        .to_string();
        Self {
            input: tokio::sync::Mutex::new(()),
            name,
            platform,
            helper_bin,
            client,
        }
    }

    async fn system_request(&self, method: &str, params: Value) -> Result<Value, DshCuaError> {
        let ctx = self.call_context("system-status", false);
        self.client
            .request_in_session(&ctx, method, params)
            .await
            .map_err(native_error)
    }

    fn unavailable(&self, reason: String, guidance: &str) -> CuaSystemPermissionStateDto {
        CuaSystemPermissionStateDto {
            platform: self.platform.clone(),
            accessibility: CuaPermissionStatus::Unknown,
            screen_recording: CuaPermissionStatus::Unknown,
            desktop_locked: None,
            capture_available: None,
            elevated: None,
            supports_system_input: None,
            helper_available: false,
            helper_error: Some(reason),
            recovery_guidance: Some(guidance.into()),
            responsible_process: None,
        }
    }

    fn permission_state(&self, caps: &Value) -> CuaSystemPermissionStateDto {
        let responsible_process = caps.get("responsibleProcess").and_then(|process| {
            let pid = |name: &str| u32::try_from(process.get(name)?.as_u64()?).ok();
            Some(CuaPermissionProcessDto {
                name: process.get("name")?.as_str()?.to_owned(),
                path: process
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                bundle_id: process
                    .get("bundleId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                pid: pid("pid"),
                parent_pid: pid("parentPid"),
            })
        });
        CuaSystemPermissionStateDto {
            platform: self.platform.clone(),
            accessibility: parse_perm_status(caps.get("accessibility")),
            screen_recording: parse_perm_status(caps.get("screenRecording")),
            desktop_locked: caps.get("desktopLocked").and_then(Value::as_bool),
            capture_available: caps.get("captureAvailable").and_then(Value::as_bool),
            elevated: caps.get("elevated").and_then(Value::as_bool),
            supports_system_input: caps.get("systemInput").and_then(Value::as_bool),
            helper_available: true,
            helper_error: None,
            recovery_guidance: caps
                .get("recoveryGuidance")
                .and_then(Value::as_str)
                .map(str::to_owned),
            responsible_process,
        }
    }

    fn call_context(&self, session_id: &str, use_system_input: bool) -> CuaCallContext {
        CuaCallContext {
            user_id: "local".into(),
            tenant_id: "default".into(),
            project_id: "default".into(),
            device_id: "local-device".into(),
            conversation_id: session_id.to_string(),
            run_id: format!("cua-{session_id}"),
            session_id: session_id.to_string(),
            input_mode: if use_system_input {
                crate::CuaInputMode::Foreground
            } else {
                crate::CuaInputMode::Background
            },
        }
    }
}

pub fn current_platform_tag() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unsupported"
    }
}

#[async_trait]
impl CuaProvider for HelperCuaProvider {
    fn provider_name(&self) -> &str {
        &self.name
    }

    fn platform(&self) -> &str {
        &self.platform
    }

    async fn dispatch(&self, session_id: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError> {
        // Different sessions and plugin revisions can share one device.
        // Keep independent reads concurrent while serializing physical input.
        let _device = if crate::method_is_mutating(&req.method) {
            let guard = self.input.lock().await;
            self.client.wait_for_retired_helper().await;
            Some(guard)
        } else {
            None
        };
        let use_sys = req
            .params
            .get("useSystemInput")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if use_sys {
            let caps = self
                .system_request("getCapabilities", json!({}))
                .await
                .map_err(DshCuaError::rejected)?;
            if caps.get("systemInput").and_then(Value::as_bool) != Some(true) {
                return Err(DshCuaError::new(
                    "UNSUPPORTED_OPERATION",
                    "the native provider does not support system mouse or keyboard input",
                )
                .rejected());
            }
        }
        let ctx = self.call_context(session_id, use_sys);
        self.client
            .request_in_session(&ctx, &req.method, req.params.clone())
            .await
            .map_err(native_error)
    }

    async fn reset_session(&self, session_id: &str) -> Result<Value, DshCuaError> {
        // A reset must never launch a new helper merely to release a past binding.
        if self.client.current_input_generation(session_id).is_none() {
            return Ok(json!({"released": 0}));
        }
        let released = self.release_held_inputs(session_id).await;
        self.client
            .end_session(session_id)
            .await
            .map_err(native_error)?;
        released
    }

    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        if self
            .helper_bin
            .as_deref()
            .is_none_or(|p| p.trim().is_empty())
        {
            return self.unavailable(
                "No native CUA helper binary configured (`helper_bin`).".into(),
                "Set helper_bin or AGISTACK_CUA_HELPER_BIN to the absolute path of the native helper.",
            );
        }
        match self.system_request("getCapabilities", json!({})).await {
            Ok(caps) if caps.is_object() => self.permission_state(&caps),
            Ok(_) => self.unavailable(
                "Invalid native capabilities response.".into(),
                "Check that the configured helper supports the Computer Use protocol.",
            ),
            Err(err) => self.unavailable(
                err.to_string(),
                "Verify the configured helper binary is executable and retry.",
            ),
        }
    }

    async fn request_permission(
        &self,
        permission: CuaSystemPermission,
        locale: &str,
    ) -> Result<CuaSystemPermissionStateDto, DshCuaError> {
        let caps = self
            .system_request(
                "requestPermission",
                json!({"permission": permission, "locale": locale}),
            )
            .await?;
        let field = match permission {
            CuaSystemPermission::Accessibility => "accessibility",
            CuaSystemPermission::ScreenRecording => "screenRecording",
        };
        if caps.get(field).is_none() {
            return Err(DshCuaError::new(
                "INVALID_PROVIDER_RESPONSE",
                "native permission response is missing the requested status",
            ));
        }
        Ok(self.permission_state(&caps))
    }

    async fn open_settings(
        &self,
        permission: CuaSystemPermission,
        locale: &str,
    ) -> Result<(), DshCuaError> {
        let response = self
            .system_request(
                "openSettings",
                json!({"permission": permission, "locale": locale}),
            )
            .await?;
        if response.get("opened").and_then(Value::as_bool) != Some(true) {
            return Err(DshCuaError::new(
                "NATIVE_HELPER_ERROR",
                "native helper could not open privacy settings",
            ));
        }
        Ok(())
    }
}

fn native_error(err: crate::CuaError) -> DshCuaError {
    let error = DshCuaError::new("NATIVE_HELPER_ERROR", err.to_string());
    match err {
        crate::CuaError::HelperSpawnFailed(_) => error.rejected(),
        // Native preconditions fail before invoking an OS action. Never infer
        // this from the message or include post-action AX failures here.
        crate::CuaError::Request { kind, .. }
            if matches!(
                kind.as_str(),
                "invalid_context"
                    | "session_owner_mismatch"
                    | "invalid_session"
                    | "invalid_selector"
                    | "app_unavailable"
                    | "invalid_app_handle"
                    | "permission_required"
                    | "unsupported"
                    | "ax_unavailable"
                    | "invalid_window"
                    | "stale_window"
                    | "screenshot_required"
                    | "invalid_point"
                    | "out_of_bounds"
                    | "ambiguous_hit"
                    | "no_focus"
                    | "invalid_element"
                    | "stale_element"
                    | "not_pressable"
                    | "invalid_value"
                    | "missing_text"
                    | "invalid_selection"
            ) =>
        {
            error.rejected()
        }
        _ => error,
    }
}

fn parse_perm_status(v: Option<&Value>) -> CuaPermissionStatus {
    match v {
        Some(Value::Bool(true)) => CuaPermissionStatus::Granted,
        Some(Value::Bool(false)) => CuaPermissionStatus::Denied,
        Some(Value::String(s)) => match s.to_ascii_lowercase().as_str() {
            "granted" | "allowed" => CuaPermissionStatus::Granted,
            "denied" => CuaPermissionStatus::Denied,
            "not_determined" => CuaPermissionStatus::NotDetermined,
            _ => CuaPermissionStatus::Unknown,
        },
        _ => CuaPermissionStatus::Unknown,
    }
}

type MockHeldInputs = BTreeMap<String, Vec<(CuaHeldInput, Value)>>;

/// Deterministic in-process mock CUA provider for unit, integration, and QuickJS PTC tests.
pub struct MockCuaProvider {
    platform: String,
    seq: AtomicU64,
    held_inputs: Mutex<MockHeldInputs>,
    dispatched_log: Mutex<Vec<(String, String, Value)>>,
}

impl Default for MockCuaProvider {
    fn default() -> Self {
        Self::new("darwin")
    }
}

impl MockCuaProvider {
    pub fn new(platform: impl Into<String>) -> Self {
        Self {
            platform: platform.into(),
            seq: AtomicU64::new(1),
            held_inputs: Mutex::new(BTreeMap::new()),
            dispatched_log: Mutex::new(Vec::new()),
        }
    }

    pub fn dispatched_methods(&self) -> Vec<String> {
        self.dispatched_log
            .lock()
            .expect("mock log lock")
            .iter()
            .map(|(_, m, _)| m.clone())
            .collect()
    }
}

#[async_trait]
impl CuaProvider for MockCuaProvider {
    fn provider_name(&self) -> &str {
        "cua-mock"
    }

    fn platform(&self) -> &str {
        &self.platform
    }

    async fn dispatch(&self, session_id: &str, req: &DshCuaRequest) -> Result<Value, DshCuaError> {
        self.dispatched_log.lock().expect("mock log lock").push((
            session_id.to_string(),
            req.method.clone(),
            req.params.clone(),
        ));

        let next = self.seq.fetch_add(1, Ordering::Relaxed);
        match req.method.as_str() {
            "getCapabilities" => Ok(json!({
                "platform": self.platform,
                "methods": DSH_CUA_METHODS,
                "appLevelAccessibility": true,
                "keyboard": ["app", "window"],
                "systemInput": true,
                "coordinateSpace": "screenshot",
                "accessibility": "granted",
                "screenRecording": "granted"
            })),
            "listApps" | "findApps" => Ok(json!([
                {
                    "id": "com.demo.Notes",
                    "name": "Notes",
                    "bundleId": "com.demo.Notes",
                    "pid": 4242,
                    "isRunning": true,
                    "identity": "com.demo.Notes"
                },
                {
                    "id": "com.demo.Calculator",
                    "name": "Calculator",
                    "bundleId": "com.demo.Calculator",
                    "pid": 4243,
                    "isRunning": true,
                    "identity": "com.demo.Calculator"
                }
            ])),
            "getApp" => {
                let selector = req
                    .params
                    .get("selector")
                    .and_then(Value::as_str)
                    .unwrap_or("com.demo.Notes");
                Ok(json!({
                    "appHandle": format!("handle-{next}"),
                    "appId": selector,
                    "appName": selector
                }))
            }
            "listWindows" => Ok(json!([
                {
                    "windowId": "win-1",
                    "title": "Main Window",
                    "bounds": { "x": 0, "y": 0, "width": 1280, "height": 800 },
                    "isMinimized": false
                }
            ])),
            "getState" => Ok(json!({
                "appHandle": req.params.get("appHandle").cloned().unwrap_or(json!("handle-1")),
                "windowId": req.params.get("windowId").cloned().unwrap_or(Value::Null),
                "snapshotId": format!("snap-{next}"),
                "tree": "[el-1] Button \"Submit\" (x=120, y=48)\n[el-2] TextField \"Title\" value=\"\"",
                "truncated": false
            })),
            "screenshot" => Ok(json!({
                "attachmentId": format!("att-{next}"),
                "path": format!("/tmp/mock-screenshot-{next}.png"),
                "width": 1280,
                "height": 800,
                "mimeType": "image/png"
            })),
            "show" => Ok(json!({
                "dispatched": true,
                "windowId": req.params.get("windowId").cloned().unwrap_or(json!("win-1")),
                "foregroundChanged": false
            })),
            "mouseMove" => Ok(json!({
                "dispatched": true,
                "hoverRoute": "window",
                "systemPointerMoved": req.params.get("useSystemInput").and_then(Value::as_bool).unwrap_or(false)
            })),
            "toggleMouse" | "sendKeyEvent" => {
                let input = CuaHeldInput::from_request(req);
                let mut held = self.held_inputs.lock().expect("mock held lock");
                let list = held.entry(session_id.to_string()).or_default();
                list.retain(|(existing, _)| existing != &input);
                if req.params["direction"] == "down" {
                    list.push((input, req.params.clone()));
                }
                Ok(json!({ "dispatched": true }))
            }
            "getHeldInputs" => {
                let held = self.held_inputs.lock().expect("mock held lock");
                Ok(json!({
                    "held": held.get(session_id).into_iter().flatten().map(|(_, params)|params).collect::<Vec<_>>()
                }))
            }
            "releaseHeldInputs" => {
                let mut held = self.held_inputs.lock().expect("mock held lock");
                let released = held.remove(session_id).unwrap_or_default();
                Ok(json!({ "released": released.len() }))
            }
            "listActions" => Ok(json!(["press", "showMenu"])),
            "getActionSchema" => Ok(json!({ "type": "object", "properties": {} })),
            _ => Ok(json!({ "dispatched": true })),
        }
    }

    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        CuaSystemPermissionStateDto {
            platform: self.platform.clone(),
            accessibility: CuaPermissionStatus::Granted,
            screen_recording: CuaPermissionStatus::Granted,
            desktop_locked: (self.platform == "windows").then_some(false),
            capture_available: (self.platform == "windows").then_some(true),
            elevated: (self.platform == "windows").then_some(false),
            supports_system_input: Some(true),
            helper_available: true,
            helper_error: None,
            recovery_guidance: None,
            responsible_process: Some(CuaPermissionProcessDto {
                name: "cua-mock".into(),
                path: Some("/usr/local/bin/cua-mock".into()),
                bundle_id: Some("ai.agistack.cua.mock".into()),
                pid: Some(std::process::id()),
                parent_pid: None,
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_rejects_second_provider_even_with_same_name() {
        let reg = CuaProviderRegistry::new();
        let p1: Arc<dyn CuaProvider> = Arc::new(MockCuaProvider::default());
        let p2: Arc<dyn CuaProvider> = Arc::new(MockCuaProvider::default());
        assert!(reg.register("cua-mock", p1).is_ok());
        let err = reg.register("cua-mock", p2).unwrap_err();
        assert_eq!(err.code, "PROVIDER_ALREADY_REGISTERED");
        assert!(reg.unregister("cua-mock"));
        assert!(reg.current().is_none());
    }
}
