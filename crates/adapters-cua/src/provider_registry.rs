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
            name,
            platform,
            helper_bin,
            client,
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
        let use_sys = req
            .params
            .get("useSystemInput")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ctx = self.call_context(session_id, use_sys);
        self.client
            .request_in_session(&ctx, &req.method, req.params.clone())
            .await
            .map_err(|err| DshCuaError::new("NATIVE_HELPER_ERROR", err.to_string()))
    }

    async fn system_status(&self) -> CuaSystemPermissionStateDto {
        let helper_configured = self
            .helper_bin
            .as_deref()
            .is_some_and(|p| !p.trim().is_empty());
        let proc_info = CuaPermissionProcessDto {
            name: self.name.clone(),
            path: self.helper_bin.clone(),
            bundle_id: None,
            pid: Some(std::process::id()),
            parent_pid: None,
        };
        if !helper_configured {
            return CuaSystemPermissionStateDto {
                platform: self.platform.clone(),
                accessibility: CuaPermissionStatus::Unknown,
                screen_recording: CuaPermissionStatus::Unknown,
                desktop_locked: (self.platform == "windows").then_some(false),
                capture_available: (self.platform == "windows").then_some(false),
                elevated: (self.platform == "windows").then_some(false),
                helper_available: false,
                helper_error: Some("No native CUA helper binary configured (`helper_bin`).".into()),
                recovery_guidance: Some(
                    "Configure a platform helper binary in plugin settings or launch with --helper-bin."
                        .into(),
                ),
                responsible_process: Some(proc_info),
            };
        }
        let ctx = self.call_context("system-status", false);
        match self
            .client
            .request_in_session(&ctx, "getCapabilities", json!({}))
            .await
        {
            Ok(caps) => CuaSystemPermissionStateDto {
                platform: self.platform.clone(),
                accessibility: parse_perm_status(caps.get("accessibility")),
                screen_recording: parse_perm_status(caps.get("screenRecording")),
                desktop_locked: caps.get("desktopLocked").and_then(Value::as_bool),
                capture_available: caps.get("captureAvailable").and_then(Value::as_bool),
                elevated: caps.get("elevated").and_then(Value::as_bool),
                helper_available: true,
                helper_error: None,
                recovery_guidance: None,
                responsible_process: Some(proc_info),
            },
            Err(err) => CuaSystemPermissionStateDto {
                platform: self.platform.clone(),
                accessibility: CuaPermissionStatus::Unknown,
                screen_recording: CuaPermissionStatus::Unknown,
                desktop_locked: None,
                capture_available: None,
                elevated: None,
                helper_available: false,
                helper_error: Some(err.to_string()),
                recovery_guidance: Some(
                    "Verify the configured helper binary is executable and retry.".into(),
                ),
                responsible_process: Some(proc_info),
            },
        }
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

/// Deterministic in-process mock CUA provider for unit, integration, and QuickJS PTC tests.
pub struct MockCuaProvider {
    platform: String,
    seq: AtomicU64,
    held_inputs: Mutex<BTreeMap<String, Vec<Value>>>,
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
                let dir = req
                    .params
                    .get("direction")
                    .and_then(Value::as_str)
                    .unwrap_or("up");
                let mut held = self.held_inputs.lock().expect("mock held lock");
                let list = held.entry(session_id.to_string()).or_default();
                if dir == "down" {
                    list.push(req.params.clone());
                } else {
                    list.clear();
                }
                Ok(json!({ "dispatched": true }))
            }
            "getHeldInputs" => {
                let held = self.held_inputs.lock().expect("mock held lock");
                Ok(json!({
                    "held": held.get(session_id).cloned().unwrap_or_default()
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
