//! Shared DSH Computer Use execution engine combining provider registry,
//! durable permission store, per-session handle/held-input state, and operation hooks.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use agistack_cua_contracts::{
    CuaApplicationStateDto, CuaOperationPrepareEventDto, CuaOperationSubmitEventDto, CuaStatusDto,
    CuaSystemInputConfigDto, CuaSystemPermission, CuaSystemPermissionStateDto,
};
use serde_json::{json, Value};

use crate::dsh_protocol::{
    api_reference_markdown, is_forbidden_app_target, method_requires_app_consent,
    validate_dsh_request, DshCuaError, DshCuaRequest, DshValidationPolicy,
    DEFAULT_MAX_CLICK_HOLD_MS,
};
use crate::permission_store::{
    CuaAccessOutcome, CuaAppDescriptor, CuaConsentChoice, CuaPermissionStore,
};
use crate::provider_registry::{CuaProvider, CuaProviderRegistry};
use crate::session_state::{CuaHeldInput, CuaSessionState};

/// Optional observer notified on `cua.operation.submit` and `cua.operation.prepare`.
pub trait CuaOperationObserver: Send + Sync {
    fn on_submit(&self, _event: CuaOperationSubmitEventDto) {}
    fn on_prepare(&self, _event: CuaOperationPrepareEventDto) {}
}

/// One tracker per raw call or entire QuickJS program. A dropped future cannot
/// erase a dispatch, and a later rejection cannot erase an earlier write.
#[derive(Default)]
pub struct CuaEffects {
    pending: AtomicUsize,
    wrote: AtomicBool,
}

impl CuaEffects {
    pub fn unconfirmed(&self) -> bool {
        self.pending.load(Ordering::Acquire) != 0
    }

    pub fn may_have_written(&self) -> bool {
        self.unconfirmed() || self.wrote.load(Ordering::Acquire)
    }
}

/// Unified DSH Computer Use engine shared by `agistack.cua` and `agistack-cua-mcp`.
pub struct DshCuaEngine {
    pub registry: Arc<CuaProviderRegistry>,
    pub permissions: Arc<CuaPermissionStore>,
    pub sessions: Arc<CuaSessionState>,
    helper_bin: String,
    max_click_hold_ms: u64,
    unattended_consent: bool,
    observer: Option<Arc<dyn CuaOperationObserver>>,
}

impl DshCuaEngine {
    pub fn new(
        registry: Arc<CuaProviderRegistry>,
        permissions: Arc<CuaPermissionStore>,
        helper_bin: impl Into<String>,
    ) -> Self {
        Self {
            registry,
            permissions,
            sessions: Arc::new(CuaSessionState::new()),
            helper_bin: helper_bin.into(),
            max_click_hold_ms: DEFAULT_MAX_CLICK_HOLD_MS,
            unattended_consent: false,
            observer: None,
        }
    }

    #[must_use]
    pub fn with_max_click_hold_ms(mut self, ms: u64) -> Self {
        self.max_click_hold_ms = ms;
        self
    }

    #[must_use]
    pub fn with_unattended_consent(mut self, enabled: bool) -> Self {
        self.unattended_consent = enabled;
        self
    }

    #[must_use]
    pub fn with_observer(mut self, observer: Arc<dyn CuaOperationObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    pub fn validation_policy(&self) -> DshValidationPolicy {
        DshValidationPolicy {
            system_input_blocked: self.permissions.system_input_blocked(),
            max_click_hold_ms: self.max_click_hold_ms,
        }
    }

    pub fn catalog_entries(&self, plugin_id: &str) -> Vec<Value> {
        crate::dsh_protocol::catalog_entries(plugin_id, self.validation_policy())
    }

    pub fn api_reference(&self) -> String {
        api_reference_markdown(
            self.permissions.system_input_blocked(),
            self.max_click_hold_ms,
        )
    }

    pub fn system_input_config(&self) -> CuaSystemInputConfigDto {
        self.permissions.system_input_config()
    }

    pub fn set_system_input_blocked(
        &self,
        blocked: bool,
    ) -> Result<CuaSystemInputConfigDto, DshCuaError> {
        let cfg = self
            .permissions
            .set_system_input_blocked(blocked)
            .map_err(|e| DshCuaError::new("POLICY_READ_ONLY", e))?;
        Ok(cfg)
    }

    pub fn applications(&self) -> CuaApplicationStateDto {
        self.permissions.application_state()
    }

    pub fn revoke(&self, app_id: &str) -> Result<bool, DshCuaError> {
        let removed = self
            .permissions
            .revoke(app_id)
            .map_err(|e| DshCuaError::new("PERMISSION_STORE_ERROR", e))?;
        if removed {
            self.sessions.invalidate_app(app_id);
        }
        Ok(removed)
    }

    pub fn retry_approval(&self, app_id: &str) -> Result<bool, DshCuaError> {
        self.permissions
            .retry_approval(app_id)
            .map_err(|e| DshCuaError::new("PERMISSION_STORE_ERROR", e))
    }

    pub async fn status(&self) -> CuaStatusDto {
        let (provider_name, platform, connected) = match self.registry.current() {
            Some((name, provider)) => {
                let sys = provider.system_status().await;
                (name, provider.platform().to_string(), sys.helper_available)
            }
            None => (
                "none".into(),
                crate::provider_registry::current_platform_tag().into(),
                false,
            ),
        };
        CuaStatusDto {
            mounted: true,
            connected,
            mode: "dsh_wasm_service".into(),
            provider_name,
            platform,
            helper_bin: if self.helper_bin.trim().is_empty() {
                "default".into()
            } else {
                self.helper_bin.clone()
            },
            system_input_blocked: self.permissions.system_input_blocked(),
            active_sessions: self.sessions.active_session_count(),
        }
    }

    pub async fn system_status(&self) -> Result<CuaSystemPermissionStateDto, DshCuaError> {
        let (_, provider) = self.require_provider()?;
        Ok(provider.system_status().await)
    }

    pub async fn request_permission(
        &self,
        permission: CuaSystemPermission,
        locale: &str,
    ) -> Result<CuaSystemPermissionStateDto, DshCuaError> {
        let (_, provider) = self.require_provider()?;
        provider.request_permission(permission, locale).await
    }

    pub async fn open_settings(
        &self,
        permission: CuaSystemPermission,
        locale: &str,
    ) -> Result<(), DshCuaError> {
        let (_, provider) = self.require_provider()?;
        provider.open_settings(permission, locale).await
    }

    pub async fn application_icons(&self) -> BTreeMap<String, String> {
        let Some((_, provider)) = self.registry.current() else {
            return BTreeMap::new();
        };
        let state = self.permissions.application_state();
        let targets: Vec<String> = state
            .grants
            .into_iter()
            .chain(state.refusals)
            .filter_map(|g| g.icon_target.or(g.executable_path))
            .collect();
        if targets.is_empty() {
            return BTreeMap::new();
        }
        provider.application_icons(&targets).await
    }

    /// Execute one DSH CUA operation with full validation, consent gating,
    /// event emission, and session handle/held-input bookkeeping.
    pub async fn execute(
        &self,
        session_id: &str,
        req: &DshCuaRequest,
    ) -> Result<Value, DshCuaError> {
        self.execute_tracked(session_id, req, &CuaEffects::default())
            .await
    }

    pub async fn execute_tracked(
        &self,
        session_id: &str,
        req: &DshCuaRequest,
        effects: &CuaEffects,
    ) -> Result<Value, DshCuaError> {
        let _operation = self.sessions.begin_operation(session_id).await;
        let policy = self.validation_policy();
        validate_dsh_request(req, policy)?;
        let (_, provider) = self.require_provider()?;

        // Consent check & target resolution.
        let (app_id, app_name) = if req.method == "getApp" {
            let selector = req
                .params
                .get("selector")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            self.enforce_consent(session_id, &selector, &selector)?;
            (Some(selector.clone()), Some(selector))
        } else if method_requires_app_consent(&req.method) {
            let handle_id = req
                .params
                .get("appHandle")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    DshCuaError::new(
                        "INVALID_PARAMS",
                        format!("{} requires appHandle", req.method),
                    )
                })?;
            let handle = self
                .sessions
                .lookup_handle(session_id, handle_id)
                .ok_or_else(|| {
                    DshCuaError::new(
                        "INVALID_APP_HANDLE",
                        format!("appHandle '{handle_id}' is not active in this session; call cua.getApp() first"),
                    )
                })?;
            self.enforce_consent(session_id, &handle.app_id, &handle.app_name)?;
            if req.params.get("elementId").is_some() || req.params.get("snapshotId").is_some() {
                let snapshot = req.params.get("snapshotId").and_then(Value::as_str);
                let window = req.params.get("windowId").and_then(Value::as_str);
                if snapshot.is_none()
                    || snapshot != handle.latest_snapshot_id.as_deref()
                    || window != handle.latest_window_id.as_deref()
                {
                    return Err(DshCuaError::new(
                        "STALE_SNAPSHOT",
                        if window != handle.latest_window_id.as_deref() {
                            "windowId mismatch. Include the exact windowId from the latest getState in every window operation. Only omit windowId for an app-level snapshot."
                        } else {
                            "use snapshotId and elementId together from the latest getState for this appHandle and windowId"
                        },
                    ));
                }
            }
            (Some(handle.app_id), Some(handle.app_name))
        } else {
            (None, None)
        };

        let window_id = req
            .params
            .get("windowId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let use_system_input = req.params.get("useSystemInput").and_then(Value::as_bool);

        if let Some(obs) = &self.observer {
            obs.on_submit(CuaOperationSubmitEventDto {
                session_id: session_id.to_string(),
                method: req.method.clone(),
                app_id: app_id.clone(),
                app_name: app_name.clone(),
                window_id: window_id.clone(),
                use_system_input,
            });
            obs.on_prepare(CuaOperationPrepareEventDto {
                session_id: session_id.to_string(),
                method: req.method.clone(),
                window_id: window_id.clone(),
                input_kind: input_kind_for_method(&req.method).map(str::to_string),
            });
        }

        if req.method == "getState" {
            if let Some(handle_id) = req.params.get("appHandle").and_then(Value::as_str) {
                self.sessions.invalidate_snapshot(session_id, handle_id);
            }
        }

        // getApp requires consent but only obtains a session-local handle.
        // Launching or activating the application are separate operations.
        let write = req.method != "getApp" && crate::method_is_mutating(&req.method);
        // The session lock serializes even concurrent QuickJS calls. Catching
        // an error must not allow another write after an uncertain dispatch.
        if write
            && effects
                .pending
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return Err(DshCuaError::new(
                "CUA_OUTCOME_UNKNOWN",
                "a previous write is unconfirmed. Recheck application state before continuing",
            ));
        }
        // Arm cleanup before awaiting the provider so cancellation cannot lose
        // the first down. A later receipt must not erase earlier uncertainty.
        let armed_down = matches!(req.method.as_str(), "sendKeyEvent" | "toggleMouse")
            && req.params["direction"] == "down"
            && self.sessions.begin_input_down(session_id);
        let mut output = provider
            .dispatch(session_id, req)
            .await
            .inspect_err(|err| {
                if write && err.rejected {
                    if armed_down {
                        self.sessions.resolve_input_down(session_id);
                    }
                    effects.pending.fetch_sub(1, Ordering::AcqRel);
                }
            })?;
        if write {
            // Keep the dispatch unconfirmed on a contradictory receipt. Do
            // not clear held inputs or let JS perform a second write.
            validate_write_receipt(&output)?;
        }

        // Merge policy-level `systemInput` into `getCapabilities` response.
        if req.method == "getCapabilities" {
            if let Some(obj) = output.as_object_mut() {
                let native_allows = obj
                    .get("systemInput")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                obj.insert(
                    "systemInput".into(),
                    json!(native_allows && !policy.system_input_blocked),
                );
            }
        }

        // Track handles, snapshots, and held inputs.
        match req.method.as_str() {
            "getApp" => {
                // An authenticated provider may evict stale handles in this session.
                if let Some(Value::Array(retired)) = output
                    .as_object_mut()
                    .and_then(|o| o.remove("retiredAppHandles"))
                {
                    self.sessions.retire_handles(session_id, &retired);
                }
                let handle = required_native_id(&output, "appHandle")?;
                let resolved_id = required_native_id(&output, "appId")?;
                let name = output
                    .get("appName")
                    .and_then(Value::as_str)
                    .unwrap_or(resolved_id);
                if is_forbidden_app_target(resolved_id) || is_forbidden_app_target(name) {
                    return Err(DshCuaError::new(
                        "APP_TARGET_FORBIDDEN",
                        "the resolved application is forbidden for computer use",
                    ));
                }
                if Some(resolved_id) != app_id.as_deref() {
                    return Err(DshCuaError::new("APP_TARGET_MISMATCH",
                        "the resolved application does not match the exact authorized application ID"));
                }
                // Permission may have been revoked while the provider was resolving the ID.
                self.enforce_consent(session_id, resolved_id, name)?;
                self.sessions.register_handle(
                    session_id,
                    handle.into(),
                    resolved_id.into(),
                    name.into(),
                );
            }
            "getState" => {
                let snapshot = required_native_id(&output, "snapshotId")?;
                // Older providers may omit these echoes. A null window ID
                // represents the app surface only when no window was requested.
                for field in ["appHandle", "windowId"] {
                    if output.get(field).is_some_and(|id| id != &req.params[field]) {
                        return Err(DshCuaError::new(
                            "INVALID_PROVIDER_RESPONSE",
                            format!("getState returned a conflicting {field}"),
                        ));
                    }
                }
                if let Some(handle) = req.params.get("appHandle").and_then(Value::as_str) {
                    self.sessions
                        .set_snapshot(session_id, handle, snapshot.into(), window_id);
                }
            }
            "toggleMouse" | "sendKeyEvent" => {
                let input = CuaHeldInput::from_request(req);
                if req.params["direction"] == "down" {
                    self.sessions.record_held_input(session_id, input);
                    if armed_down {
                        self.sessions.resolve_input_down(session_id);
                    }
                } else {
                    self.sessions.release_matching_input(session_id, &input);
                }
            }
            "releaseHeldInputs" => {
                self.confirm_release(session_id, &output)?;
                self.sessions.clear_held_inputs(session_id);
            }
            _ => {}
        }

        if write {
            effects.wrote.store(true, Ordering::Release);
            effects.pending.fetch_sub(1, Ordering::AcqRel);
        }
        Ok(output)
    }

    /// Reset session handles and release any held inputs while preserving durable app grants.
    pub async fn reset_session(&self, session_id: &str) -> Result<Value, DshCuaError> {
        let _operation = self.sessions.begin_operation(session_id).await;
        self.sessions.invalidate_handles(session_id);
        self.permissions.clear_session(session_id);
        let (_, provider) = self.require_provider()?;
        let release = provider.reset_session(session_id).await?;
        validate_write_receipt(&release)?;
        let released = self.confirm_release(session_id, &release)?;
        self.sessions.reset_session(session_id);
        Ok(json!({
            "reset": true,
            "session_id": session_id,
            "released_held_inputs": released,
        }))
    }

    fn confirm_release(&self, session_id: &str, release: &Value) -> Result<u64, DshCuaError> {
        let released = release
            .get("released")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                DshCuaError::new(
                    "INVALID_PROVIDER_RESPONSE",
                    "missing native released input count",
                )
            })?;
        if released < self.sessions.held_inputs(session_id).len() as u64 {
            return Err(DshCuaError::new(
                "INPUT_RELEASE_UNCONFIRMED",
                "native provider did not confirm release of all held inputs",
            ));
        }
        Ok(released)
    }

    fn require_provider(&self) -> Result<(String, Arc<dyn CuaProvider>), DshCuaError> {
        self.registry.current().ok_or_else(|| {
            DshCuaError::new(
                "PROVIDER_UNAVAILABLE",
                "no computer-use provider is currently registered",
            )
        })
    }

    fn enforce_consent(
        &self,
        session_id: &str,
        app_id: &str,
        app_name: &str,
    ) -> Result<(), DshCuaError> {
        match self
            .permissions
            .check_access(session_id, app_id, &BTreeMap::new())
        {
            CuaAccessOutcome::Allowed => Ok(()),
            CuaAccessOutcome::Denied => Err(DshCuaError::new(
                "APP_ACCESS_DENIED",
                format!("access to application '{app_name}' ({app_id}) was denied"),
            )),
            CuaAccessOutcome::NeedsConsent => {
                if self.unattended_consent {
                    let desc = CuaAppDescriptor {
                        id: app_id.to_string(),
                        app_name: app_name.to_string(),
                        executable_path: None,
                        icon_target: None,
                        attributes: BTreeMap::new(),
                    };
                    self.permissions
                        .record_decision(session_id, &desc, CuaConsentChoice::SessionOnly)
                        .map_err(|e| DshCuaError::new("PERMISSION_STORE_ERROR", e))?;
                    Ok(())
                } else {
                    Err(DshCuaError::new(
                        "APP_CONSENT_REQUIRED",
                        format!(
                            "application '{app_name}' ({app_id}) requires user consent before computer use. Ask an administrator to approve this exact application ID in Computer Use settings."
                        ),
                    ))
                }
            }
        }
    }
}

/// Providers can return method-specific JSON. Where a dispatch flag is
/// present, only a boolean true confirms it. A negative result is not a
/// guarantee that the native action had no effect.
fn validate_write_receipt(output: &Value) -> Result<(), DshCuaError> {
    if matches!(output, Value::Null | Value::Bool(false))
        || output
            .get("dispatched")
            .is_some_and(|flag| flag.as_bool() != Some(true))
    {
        return Err(DshCuaError::new(
            "INVALID_PROVIDER_RESPONSE",
            "native write was not confirmed. Recheck application state before continuing",
        ));
    }
    Ok(())
}

fn required_native_id<'a>(output: &'a Value, field: &str) -> Result<&'a str, DshCuaError> {
    output
        .get(field)
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            DshCuaError::new(
                "INVALID_PROVIDER_RESPONSE",
                format!("missing or invalid native {field}"),
            )
        })
}

fn input_kind_for_method(method: &str) -> Option<&'static str> {
    match method {
        "mouseMove" | "toggleMouse" | "click" | "drag" | "scroll" | "setValue"
        | "performAction" | "invoke" => Some("pointer"),
        "pressKey" | "sendKeyEvent" => Some("key"),
        "typeText" | "paste" => Some("text"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_registry::MockCuaProvider;

    #[tokio::test]
    async fn engine_enforces_consent_tracks_handles_and_releases_held_inputs_on_reset() {
        let reg = Arc::new(CuaProviderRegistry::new());
        let mock = Arc::new(MockCuaProvider::default());
        reg.register("cua-mock", mock.clone()).unwrap();
        let perms = Arc::new(CuaPermissionStore::in_memory());
        let engine = DshCuaEngine::new(reg, perms.clone(), "");

        // Unapproved app fails with APP_CONSENT_REQUIRED.
        let err = engine
            .execute(
                "sess-1",
                &DshCuaRequest {
                    method: "getApp".into(),
                    params: json!({ "selector": "com.demo.Notes" }),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "APP_CONSENT_REQUIRED");

        // Grant session access and run full observe -> hold -> reset flow.
        perms
            .record_decision(
                "sess-1",
                &CuaAppDescriptor {
                    id: "com.demo.Notes".into(),
                    app_name: "Notes".into(),
                    executable_path: None,
                    icon_target: None,
                    attributes: BTreeMap::new(),
                },
                CuaConsentChoice::SessionOnly,
            )
            .unwrap();

        let app = engine
            .execute(
                "sess-1",
                &DshCuaRequest {
                    method: "getApp".into(),
                    params: json!({ "selector": "com.demo.Notes" }),
                },
            )
            .await
            .unwrap();
        let handle = app["appHandle"].as_str().unwrap().to_string();

        engine
            .execute(
                "sess-1",
                &DshCuaRequest {
                    method: "toggleMouse".into(),
                    params: json!({
                        "appHandle": handle,
                        "windowId": "win-1",
                        "mouseButton": "left",
                        "direction": "down"
                    }),
                },
            )
            .await
            .unwrap();
        assert_eq!(engine.sessions.held_inputs("sess-1").len(), 1);

        let reset = engine.reset_session("sess-1").await.unwrap();
        assert_eq!(reset["reset"], json!(true));
        assert_eq!(reset["released_held_inputs"], json!(1));
        assert!(engine.sessions.held_inputs("sess-1").is_empty());
        assert!(mock
            .dispatched_methods()
            .contains(&"releaseHeldInputs".to_string()));
    }
}
