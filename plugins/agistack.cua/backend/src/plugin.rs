//! Zero-privilege `agistack.cua` plugin: DSH-aligned Computer Use with QuickJS-NG
//! `cua_run_code`, durable per-app consent, OS permission APIs, and event-bus hooks.
use std::path::PathBuf;
use std::sync::Arc;

use agistack_adapters_cua::{
    cua_bridge::{build_cua_request, cua_run_failure, cua_run_output},
    dsh_engine::CuaEffects,
    CuaClient, CuaOperationObserver, CuaPermissionStore, CuaProvider, CuaProviderRegistry,
    DshCuaEngine, DshCuaRequest, HelperCuaProvider, DEFAULT_MAX_CLICK_HOLD_MS,
};
use agistack_agent_runtime_contracts::{
    tool_invoke_topic, validate_session_id, AGENT_RUNTIME_PLUGIN_ID, TOPIC_AGENT_SESSION_DELETED,
    TOPIC_TOOLS_CATALOG,
};
use agistack_core::agent::ptc::{PtcToolCallRecord, PtcToolInvoker};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_cua_contracts::{
    CuaOperationPrepareEventDto, CuaOperationSubmitEventDto, CUA_PLUGIN_ID, TOOL_CUA,
    TOOL_CUA_GET_API_REFERENCE, TOOL_CUA_RESET, TOOL_CUA_RUN_CODE, TOPIC_CUA_OPERATION_PREPARE,
    TOPIC_CUA_OPERATION_SUBMIT,
};
use agistack_plugin_sdk::native::{
    EventEnvelope, PluginFactory, PluginManifestV2, PrincipalContext, RuntimeError, RuntimeResult,
    ScopedHostApi, ZeroPrivilegePlugin,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use async_trait::async_trait;
use serde_json::{json, Value};

/// Save-only host port for a screenshot captured in the bound desktop session.
pub type CuaImageStore = Arc<dyn Fn(&str, &str, &[u8]) -> CoreResult<String> + Send + Sync>;

#[path = "desktop.rs"]
mod desktop;
#[path = "listing.rs"]
mod listing;
use listing::Listing;

#[path = "routes.rs"]
mod routes;
#[path = "screenshots.rs"]
mod screenshots;
#[path = "skill.rs"]
mod skill;

pub use agistack_cua_contracts::CUA_PLUGIN_ID as PLUGIN_ID;

struct HostBusObserver {
    host: ScopedHostApi,
}

impl CuaOperationObserver for HostBusObserver {
    fn on_submit(&self, event: CuaOperationSubmitEventDto) {
        let host = self.host.clone();
        if let Ok(payload) = serde_json::to_value(&event) {
            tokio::spawn(async move {
                let _ = host
                    .events_publish(
                        &PrincipalContext::system(),
                        TOPIC_CUA_OPERATION_SUBMIT,
                        payload,
                    )
                    .await;
            });
        }
    }

    fn on_prepare(&self, event: CuaOperationPrepareEventDto) {
        let host = self.host.clone();
        if let Ok(payload) = serde_json::to_value(&event) {
            tokio::spawn(async move {
                let _ = host
                    .events_publish(
                        &PrincipalContext::system(),
                        TOPIC_CUA_OPERATION_PREPARE,
                        payload,
                    )
                    .await;
            });
        }
    }
}

/// Internal `PtcToolInvoker` routing `tools.cua(...)` inside `cua_run_code` directly
/// through `DshCuaEngine` (enforcing validation, consent, and event emission).
struct EnginePtcInvoker {
    listing: Listing,
    engine: Arc<DshCuaEngine>,
    session_id: String,
    effects: CuaEffects,
}

fn operation_error(env: &EventEnvelope, effects: &CuaEffects, message: String) -> RuntimeError {
    if effects.may_have_written() {
        RuntimeError::Other(message)
    } else {
        env.reject_tool(message)
    }
}

#[async_trait]
impl PtcToolInvoker for EnginePtcInvoker {
    async fn invoke_tool(
        &self,
        call_id: &str,
        tool: &str,
        arguments: Value,
    ) -> CoreResult<PtcToolCallRecord> {
        if tool != TOOL_CUA {
            return Err(CoreError::Tool(format!(
                "CUA_PTC_TOOL_DENIED: cua_run_code may only call '{TOOL_CUA}', not '{tool}'"
            )));
        }
        let req: DshCuaRequest = serde_json::from_value(arguments.clone())
            .map_err(|e| CoreError::Tool(format!("INVALID_PARAMS: malformed cua request: {e}")))?;
        match self
            .engine
            .execute_tracked(&self.session_id, &req, &self.effects)
            .await
        {
            Ok(result) => {
                let result = self.listing.apply(&req.method, result);
                let preview = result.to_string();
                Ok(PtcToolCallRecord {
                    call_id: call_id.to_string(),
                    tool: tool.to_string(),
                    arguments,
                    output: result,
                    is_error: false,
                    result_preview: preview.chars().take(200).collect(),
                })
            }
            Err(err) => {
                let msg = err.to_string();
                Ok(PtcToolCallRecord {
                    call_id: call_id.to_string(),
                    tool: tool.to_string(),
                    arguments,
                    output: json!({ "error": msg }),
                    is_error: true,
                    result_preview: msg.chars().take(200).collect(),
                })
            }
        }
    }
}

pub struct CuaPlugin {
    desktop: desktop::Desktop,
    permissions_path: Option<PathBuf>,
    ptc_runtime: Arc<WasmtimePtcRuntime>,
    override_provider: Option<Arc<dyn CuaProvider>>,
    image_store: Option<CuaImageStore>,
    hardware_arbiter: Option<Arc<agistack_adapters_cua::DesktopHardwareArbiter>>,
}

impl CuaPlugin {
    pub fn new(permissions_path: PathBuf, ptc_runtime: Arc<WasmtimePtcRuntime>) -> Self {
        Self {
            desktop: desktop::Desktop::default(),
            permissions_path: Some(permissions_path),
            ptc_runtime,
            override_provider: None,
            image_store: None,
            hardware_arbiter: None,
        }
    }

    #[must_use]
    pub fn with_hardware_arbiter(
        mut self,
        arbiter: Option<Arc<agistack_adapters_cua::DesktopHardwareArbiter>>,
    ) -> Self {
        self.hardware_arbiter = arbiter;
        self
    }

    pub async fn active_cua_client(&self) -> Option<Arc<CuaClient>> {
        self.desktop.active_client().await
    }

    pub fn with_provider_for_tests(
        ptc_runtime: Arc<WasmtimePtcRuntime>,
        provider: Arc<dyn CuaProvider>,
    ) -> Self {
        Self {
            desktop: desktop::Desktop::default(),
            permissions_path: None,
            ptc_runtime,
            override_provider: Some(provider),
            image_store: None,
            hardware_arbiter: None,
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        let mut manifest = crate::manifest();
        manifest.runtime.parallel = false;
        manifest
    }
}

fn bound_session(env: &EventEnvelope) -> RuntimeResult<String> {
    let requested = env
        .payload
        .get("session_id")
        .or_else(|| env.payload.get("conversation_id"));
    let id = match requested {
        None if env.caller_superadmin => "default",
        _ => requested.and_then(Value::as_str).unwrap_or_default(),
    };
    if validate_session_id(id).is_ok()
        && (env.caller_superadmin
            || (env.source_plugin == AGENT_RUNTIME_PLUGIN_ID
                && env.caller_auth_method == "session_tool"
                && env.tenant_id == "default"
                && env.user_id.strip_prefix("session:") == Some(id)))
    {
        return Ok(id.to_owned());
    }
    let denied = RuntimeError::PermissionDenied {
        plugin: CUA_PLUGIN_ID.into(),
        capability: env.topic.clone(),
        reason: "Computer Use requires a bound desktop session".into(),
    };
    // Preserve the authorization error for callers outside the tool pipeline.
    Err(match env.reject_tool(denied.to_string()) {
        rejection @ RuntimeError::ToolRejected(_) => rejection,
        _ => denied,
    })
}

fn helper_path(settings: &Value, fallback: Option<&str>) -> RuntimeResult<String> {
    let path = settings
        .get("helper_bin")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| fallback.map(str::trim))
        .unwrap_or_default();
    if !path.is_empty() && !std::path::Path::new(path).is_absolute() {
        return Err(RuntimeError::Other(
            "Computer Use requires an absolute native helper path".into(),
        ));
    }
    Ok(path.to_string())
}

#[async_trait]
impl ZeroPrivilegePlugin for CuaPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        // The helper and data directory belong to the local desktop user. A
        // remote profile must not read those grants, spawn processes or publish tools.
        if host.runtime_profile() != "desktop" {
            let engine = DshCuaEngine::new(
                Arc::new(CuaProviderRegistry::new()),
                Arc::new(CuaPermissionStore::in_memory().with_system_input_locked(true)),
                "",
            );
            return routes::register_routes(host, Arc::new(engine));
        }
        let settings = host.settings_get();
        let helper_bin = helper_path(
            &settings,
            std::env::var("AGISTACK_CUA_HELPER_BIN").ok().as_deref(),
        )?;
        let max_click_hold_ms = settings
            .get("max_click_hold_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MAX_CLICK_HOLD_MS);

        let engine = Arc::new(
            self.desktop
                .acquire(self, host, helper_bin, &settings)
                .await?
                .with_max_click_hold_ms(max_click_hold_ms)
                .with_observer(Arc::new(HostBusObserver { host: host.clone() })),
        );

        // 1. Register HTTP routes for Settings & Permission UI.
        routes::register_routes(host, Arc::clone(&engine))?;

        // HarnessRuntime publishes deletion as the authenticated session tool.
        // Neither privileged tool-call fallback nor a conversation alias is valid here.
        let retiring = Arc::clone(&engine);
        host.events_subscribe(
            TOPIC_AGENT_SESSION_DELETED,
            "default",
            Arc::new(move |env| {
                let engine = Arc::clone(&retiring);
                Box::pin(async move {
                    if env.caller_superadmin
                        || env.caller_role != "member"
                        || env.payload["tenant_id"] != env.tenant_id
                        || !env.payload["session_id"].is_string()
                    {
                        return;
                    }
                    if let Ok(session_id) = bound_session(&env) {
                        // The provider skips unbound sessions without launching a helper.
                        let _ = engine.reset_session(&session_id).await;
                    }
                })
            }),
        )?;

        // 1b. Register `computer-use` runtime skill and re-register if `agistack.skills-rules` mounts later.
        if host
            .manifest()
            .events
            .subscribes
            .iter()
            .any(|event| event.topic == "host.plugin.activated")
        {
            skill::register_computer_use_skill(host).await;
            let api = host.clone();
            host.events_subscribe(
                "host.plugin.activated",
                "*",
                Arc::new(move |env| {
                    let api = api.clone();
                    Box::pin(async move {
                        let activated = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if activated == "agistack.skills-rules" {
                            skill::register_computer_use_skill(&api).await;
                        }
                    })
                }),
            )?;
        }

        // 2. Intercept tools.catalog to advertise DSH CUA tools dynamically.
        let require_skill_activation = settings
            .get("require_skill_activation")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        {
            let eng = Arc::clone(&engine);
            host.events_intercept(
                TOPIC_TOOLS_CATALOG,
                26,
                Arc::new(move |mut env, next| {
                    let eng = Arc::clone(&eng);
                    Box::pin(async move {
                        let skill_unlocked = !require_skill_activation
                            || env
                                .payload
                                .get("activated_skills")
                                .and_then(Value::as_array)
                                .is_some_and(|arr| {
                                    arr.iter()
                                        .any(|v| v.as_str() == Some(skill::COMPUTER_USE_SKILL_NAME))
                                });
                        if skill_unlocked {
                            let mut tools = env
                                .payload
                                .get("tools")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            let entries = eng.catalog_entries(CUA_PLUGIN_ID);
                            for entry in entries {
                                let name = entry.get("name").and_then(Value::as_str);
                                if let Some(name) = name {
                                    if !tools.iter().any(|t| {
                                        t.get("name").and_then(Value::as_str) == Some(name)
                                    }) {
                                        tools.push(entry);
                                    }
                                }
                            }
                            env.payload["tools"] = Value::Array(tools);
                        }
                        next(env).await
                    })
                }),
            )?;
        }

        // 3. Handle `tools.invoke.cua` (raw structured operation).
        {
            let eng = Arc::clone(&engine);
            let store = self.image_store.clone();
            let api = host.clone();
            host.events_handle(
                tool_invoke_topic(TOOL_CUA),
                Arc::new(move |env| {
                    let api = api.clone();
                    let eng = Arc::clone(&eng);
                    let store = store.clone();
                    Box::pin(async move {
                        let session_id = bound_session(&env)?;
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let req: DshCuaRequest = serde_json::from_value(args)
                            .map_err(|e| env.reject_tool(format!("INVALID_PARAMS: {e}")))?;
                        let listing = if req.method == "listApps" {
                            Listing::select(&api, &env.to_principal()).await?
                        } else {
                            Listing::Provider
                        };
                        let effects = CuaEffects::default();
                        let result = eng
                            .execute_tracked(&session_id, &req, &effects)
                            .await
                            .map_err(|e| operation_error(&env, &effects, e.to_string()))?;
                        let mut response = json!({});
                        response["output"] = listing.apply(&req.method, result);
                        if req.method == "screenshot" {
                            let captured = response["output"].clone();
                            return screenshots::attach(
                                response,
                                vec![captured],
                                store,
                                session_id,
                            )
                            .await
                            .map_err(|e| env.reject_tool(e.to_string()));
                        }
                        Ok(response)
                    })
                }),
            )?;
        }

        // 4. Handle `tools.invoke.cua_run_code` (QuickJS-NG with preinstalled `cua` global).
        {
            let eng = Arc::clone(&engine);
            let ptc = Arc::clone(&self.ptc_runtime);
            let store = self.image_store.clone();
            let api = host.clone();
            host.events_handle(
                tool_invoke_topic(TOOL_CUA_RUN_CODE),
                Arc::new(move |env| {
                    let api = api.clone();
                    let eng = Arc::clone(&eng);
                    let ptc = Arc::clone(&ptc);
                    let store = store.clone();
                    Box::pin(async move {
                        let session_id = bound_session(&env)?;
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let req =
                            build_cua_request(format!("cua-ptc-{}", uuid::Uuid::new_v4()), &args)
                                .map_err(|e| env.reject_tool(e.to_string()))?;
                        let invoker = Arc::new(EnginePtcInvoker {
                            listing: Listing::select(&api, &env.to_principal()).await?,
                            engine: Arc::clone(&eng),
                            session_id: session_id.clone(),
                            effects: CuaEffects::default(),
                        });
                        let result = ptc.execute_with_arc_invoker(&req, invoker.clone()).await;
                        // A script can catch a helper error or exit while a write
                        // is pending. Its own success cannot confirm that write.
                        let result = match result {
                            Ok(_) if invoker.effects.unconfirmed() => Err(CoreError::Tool(
                                "CUA_OUTCOME_UNKNOWN: recheck application state before continuing"
                                    .into(),
                            )),
                            result => result,
                        };
                        match result {
                            Ok(mut outcome) => {
                                let captures = screenshots::native_captures(&mut outcome);
                                let response =
                                    cua_run_output(outcome, eng.sessions.held_inputs(&session_id));
                                screenshots::attach(response, captures, store, session_id)
                                    .await
                                    .map_err(|e| {
                                        operation_error(&env, &invoker.effects, e.to_string())
                                    })
                            }
                            Err(err) => {
                                let cleanup = eng.sessions.needs_input_cleanup(&session_id);
                                let message = cua_run_failure(&eng, &session_id, err).await;
                                if cleanup {
                                    Err(RuntimeError::Other(message))
                                } else {
                                    Err(operation_error(&env, &invoker.effects, message))
                                }
                            }
                        }
                    })
                }),
            )?;
        }

        // 5. Handle `tools.invoke.cua_reset`.
        {
            let eng = Arc::clone(&engine);
            host.events_handle(
                tool_invoke_topic(TOOL_CUA_RESET),
                Arc::new(move |env| {
                    let eng = Arc::clone(&eng);
                    Box::pin(async move {
                        let session_id = bound_session(&env)?;
                        let res = eng
                            .reset_session(&session_id)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": res }))
                    })
                }),
            )?;
        }

        // 6. Handle `tools.invoke.cua_get_api_reference`.
        {
            let eng = Arc::clone(&engine);
            host.events_handle(
                tool_invoke_topic(TOOL_CUA_GET_API_REFERENCE),
                Arc::new(move |_env| {
                    let eng = Arc::clone(&eng);
                    Box::pin(async move {
                        Ok(json!({ "output": { "reference": eng.api_reference() } }))
                    })
                }),
            )?;
        }

        Ok(())
    }
}

pub struct CuaFactory {
    desktop: desktop::Desktop,
    permissions_path: PathBuf,
    ptc_runtime: Arc<WasmtimePtcRuntime>,
    image_store: Option<CuaImageStore>,
    hardware_arbiter: Option<Arc<agistack_adapters_cua::DesktopHardwareArbiter>>,
}

impl CuaFactory {
    pub fn new(permissions_path: PathBuf, ptc_runtime: Arc<WasmtimePtcRuntime>) -> Self {
        Self {
            desktop: desktop::Desktop::default(),
            permissions_path,
            ptc_runtime,
            image_store: None,
            hardware_arbiter: None,
        }
    }

    #[must_use]
    pub fn with_image_store(mut self, store: Option<CuaImageStore>) -> Self {
        self.image_store = store;
        self
    }

    #[must_use]
    pub fn with_hardware_arbiter(
        mut self,
        arbiter: Option<Arc<agistack_adapters_cua::DesktopHardwareArbiter>>,
    ) -> Self {
        self.hardware_arbiter = arbiter;
        self
    }

    pub async fn active_cua_client(&self) -> Option<Arc<CuaClient>> {
        self.desktop.active_client().await
    }
}

impl PluginFactory for CuaFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn legacy_guest_contract(&self, _profile: &str, version: &str) -> Option<PluginManifestV2> {
        // These parallel releases predate runtime skills. The kernel compares
        // the entire authorization surface and mounts the original grants.
        if !matches!(version, "0.3.2" | "0.3.3" | "0.3.4") {
            return None;
        }
        let mut previous = self.guest_contract();
        previous.version = version.into();
        previous
            .dependencies
            .retain(|d| d.target != "capability:skills" || !d.optional);
        previous
            .events
            .subscribes
            .retain(|s| s.topic != "host.plugin.activated");
        previous.permissions.required.retain(|cap| {
            !matches!(
                cap.as_str(),
                "event:subscribe:host.plugin.activated"
                    | "event:request:skills.register_runtime"
                    | "event:request:skills.unregister_runtime"
            )
        });
        Some(previous)
    }

    fn manifest(&self) -> PluginManifestV2 {
        CuaPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        let mut plugin =
            CuaPlugin::new(self.permissions_path.clone(), Arc::clone(&self.ptc_runtime));
        plugin.desktop = self.desktop.clone();
        plugin.image_store = self.image_store.clone();
        plugin.hardware_arbiter = self.hardware_arbiter.clone();
        Arc::new(plugin)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_adapters_cua::{
        cua_bridge::wrap_cua_program, CuaAppDescriptor, CuaConsentChoice, MockCuaProvider,
    };
    use agistack_core::agent::ptc::{PtcQuota, PtcRequest};
    use std::collections::BTreeMap;

    #[test]
    fn absolute_helper_setting_takes_precedence_over_environment_fallback() {
        let dir = std::env::temp_dir();
        let configured = dir.join("configured");
        let fallback = dir.join("fallback");
        assert_eq!(
            helper_path(&json!({"helper_bin": configured}), fallback.to_str()).unwrap(),
            configured.to_str().unwrap()
        );
        assert_eq!(
            helper_path(&json!({"helper_bin": "  "}), fallback.to_str()).unwrap(),
            fallback.to_str().unwrap()
        );
        assert!(helper_path(&json!({"helper_bin":"relative"}), fallback.to_str()).is_err());
        assert!(helper_path(&json!({}), Some("relative")).is_err());
    }
    #[tokio::test]
    async fn cua_run_code_executes_dsh_object_api_inside_quickjs_wasm() {
        let reg = Arc::new(CuaProviderRegistry::new());
        let mock = Arc::new(MockCuaProvider::default());
        reg.register("cua-mock", mock.clone()).unwrap();
        let perms = Arc::new(CuaPermissionStore::in_memory());
        perms
            .record_decision(
                "sess-ptc",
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
        let engine = Arc::new(DshCuaEngine::new(reg, perms, ""));
        let ptc = WasmtimePtcRuntime::new();

        let code = r#"
            const app = await cua.getApp("com.demo.Notes");
            const wins = await app.getWindows();
            const win = await app.getWindow(wins[0].windowId);
            const tree = await win.getAccessibilityTree({ maxDepth: 4 });
            const clickRes = await win.click("el-1");
            const shot = await win.getScreenshot();
            inspect("tree", tree, shot);
            return { windowId: win.windowId, clicked: clickRes.dispatched };
        "#;

        let req = PtcRequest {
            program_id: "test-cua-ptc".into(),
            source: wrap_cua_program(code),
            input: Value::Null,
            allowed_tools: vec![TOOL_CUA.to_string()],
            quota: PtcQuota::default(),
        };
        let invoker = Arc::new(EnginePtcInvoker {
            listing: Listing::Provider,
            engine: Arc::clone(&engine),
            session_id: "sess-ptc".into(),
            effects: CuaEffects::default(),
        });
        let outcome = ptc.execute_with_arc_invoker(&req, invoker).await.unwrap();

        assert_eq!(outcome.output["result"]["windowId"], json!("win-1"));
        assert_eq!(outcome.output["result"]["clicked"], json!(true));
        let inspected = outcome.output["inspected"].as_array().unwrap();
        assert_eq!(inspected.len(), 3);
        assert_eq!(inspected[0], json!("tree"));
        assert!(inspected[1].as_str().unwrap().contains("Button \"Submit\""));
        assert_eq!(inspected[2]["width"], json!(1280));
        assert!(mock.dispatched_methods().contains(&"click".to_string()));
        assert!(mock
            .dispatched_methods()
            .contains(&"screenshot".to_string()));
    }
}
