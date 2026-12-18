//! Zero-privilege `agistack.cua` plugin: DSH-aligned Computer Use with QuickJS-NG
//! `cua_run_code`, durable per-app consent, OS permission APIs, and event-bus hooks.
use std::path::PathBuf;
use std::sync::Arc;

use agistack_adapters_cua::{
    cua_bridge::wrap_cua_program, dsh_catalog_entries, CuaClient, CuaOperationObserver,
    CuaPermissionStore, CuaProvider, CuaProviderRegistry, DshCuaEngine, DshCuaRequest,
    HelperCuaProvider, DEFAULT_MAX_CLICK_HOLD_MS,
};
use agistack_agent_runtime_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_core::agent::ptc::{PtcQuota, PtcRequest, PtcToolCallRecord, PtcToolInvoker};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_cua_contracts::{
    CuaOperationPrepareEventDto, CuaOperationSubmitEventDto, CUA_PLUGIN_ID, TOOL_CUA,
    TOOL_CUA_GET_API_REFERENCE, TOOL_CUA_RESET, TOOL_CUA_RUN_CODE, TOPIC_CUA_OPERATION_PREPARE,
    TOPIC_CUA_OPERATION_SUBMIT,
};
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, PrincipalContext, RuntimeError, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use async_trait::async_trait;
use serde_json::{json, Value};

#[path = "routes.rs"]
mod routes;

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
    engine: Arc<DshCuaEngine>,
    session_id: String,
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
        match self.engine.execute(&self.session_id, &req).await {
            Ok(result) => {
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
    permissions_path: Option<PathBuf>,
    ptc_runtime: Arc<WasmtimePtcRuntime>,
    override_provider: Option<Arc<dyn CuaProvider>>,
}

impl CuaPlugin {
    pub fn new(permissions_path: PathBuf, ptc_runtime: Arc<WasmtimePtcRuntime>) -> Self {
        Self {
            permissions_path: Some(permissions_path),
            ptc_runtime,
            override_provider: None,
        }
    }

    pub fn with_provider_for_tests(
        ptc_runtime: Arc<WasmtimePtcRuntime>,
        provider: Arc<dyn CuaProvider>,
    ) -> Self {
        Self {
            permissions_path: None,
            ptc_runtime,
            override_provider: Some(provider),
        }
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
    }
}

fn extract_session_id(payload: &Value) -> String {
    payload
        .get("session_id")
        .or_else(|| payload.get("conversation_id"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("default")
        .to_string()
}

#[async_trait]
impl ZeroPrivilegePlugin for CuaPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let settings = host.settings_get();
        let helper_bin = settings
            .get("helper_bin")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let max_click_hold_ms = settings
            .get("max_click_hold_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_MAX_CLICK_HOLD_MS);

        let permissions = match &self.permissions_path {
            Some(path) => Arc::new(CuaPermissionStore::open(path)),
            None => Arc::new(CuaPermissionStore::in_memory()),
        };
        if let Some(blocked) = settings
            .get("system_input_blocked")
            .and_then(Value::as_bool)
        {
            let _ = permissions.set_system_input_blocked(blocked);
        }

        let registry = Arc::new(CuaProviderRegistry::new());
        let provider: Arc<dyn CuaProvider> = if let Some(p) = &self.override_provider {
            Arc::clone(p)
        } else {
            let mut builder = CuaClient::builder();
            if !helper_bin.is_empty() {
                builder = builder.helper_path(PathBuf::from(&helper_bin));
            }
            let client = Arc::new(builder.build());
            Arc::new(HelperCuaProvider::new(
                client,
                (!helper_bin.is_empty()).then(|| helper_bin.clone()),
            ))
        };
        let provider_name = provider.provider_name().to_string();
        registry
            .register(provider_name, provider)
            .map_err(|e| RuntimeError::Other(e.to_string()))?;

        let engine = Arc::new(
            DshCuaEngine::new(registry, permissions, helper_bin)
                .with_max_click_hold_ms(max_click_hold_ms)
                .with_observer(Arc::new(HostBusObserver { host: host.clone() })),
        );

        // 1. Register HTTP routes for Settings & Permission UI.
        routes::register_routes(host, Arc::clone(&engine))?;

        // 2. Intercept tools.catalog to advertise DSH CUA tools dynamically.
        {
            let eng = Arc::clone(&engine);
            host.events_intercept(
                TOPIC_TOOLS_CATALOG,
                26,
                Arc::new(move |mut env, next| {
                    let eng = Arc::clone(&eng);
                    Box::pin(async move {
                        let mut tools = env
                            .payload
                            .get("tools")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        let entries = dsh_catalog_entries(
                            CUA_PLUGIN_ID,
                            eng.permissions.system_input_blocked(),
                        );
                        for entry in entries {
                            let name = entry.get("name").and_then(Value::as_str);
                            if let Some(name) = name {
                                if !tools
                                    .iter()
                                    .any(|t| t.get("name").and_then(Value::as_str) == Some(name))
                                {
                                    tools.push(entry);
                                }
                            }
                        }
                        env.payload["tools"] = Value::Array(tools);
                        next(env).await
                    })
                }),
            )?;
        }

        // 3. Handle `tools.invoke.cua` (raw structured operation).
        {
            let eng = Arc::clone(&engine);
            host.events_handle(
                tool_invoke_topic(TOOL_CUA),
                Arc::new(move |env| {
                    let eng = Arc::clone(&eng);
                    Box::pin(async move {
                        let session_id = extract_session_id(&env.payload);
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let req: DshCuaRequest = serde_json::from_value(args)
                            .map_err(|e| RuntimeError::Other(format!("INVALID_PARAMS: {e}")))?;
                        let result = eng
                            .execute(&session_id, &req)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        Ok(json!({ "output": result }))
                    })
                }),
            )?;
        }

        // 4. Handle `tools.invoke.cua_run_code` (QuickJS-NG with preinstalled `cua` global).
        {
            let eng = Arc::clone(&engine);
            let ptc = Arc::clone(&self.ptc_runtime);
            host.events_handle(
                tool_invoke_topic(TOOL_CUA_RUN_CODE),
                Arc::new(move |env| {
                    let eng = Arc::clone(&eng);
                    let ptc = Arc::clone(&ptc);
                    Box::pin(async move {
                        let session_id = extract_session_id(&env.payload);
                        let args = env
                            .payload
                            .get("arguments")
                            .cloned()
                            .unwrap_or_else(|| env.payload.clone());
                        let code = args
                            .get("code")
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                            .ok_or_else(|| {
                                RuntimeError::Other(
                                    "INVALID_PARAMS: cua_run_code requires non-empty 'code'".into(),
                                )
                            })?;
                        let mut quota = PtcQuota::default();
                        if let Some(ms) = args.get("timeout_ms").and_then(Value::as_u64) {
                            quota.max_wall_ms = ms.clamp(100, 120_000);
                        }
                        let req = PtcRequest {
                            program_id: format!("cua-ptc-{}", uuid::Uuid::new_v4()),
                            source: wrap_cua_program(code),
                            input: Value::Null,
                            allowed_tools: vec![TOOL_CUA.to_string()],
                            quota,
                        };
                        let invoker = Arc::new(EnginePtcInvoker {
                            engine: Arc::clone(&eng),
                            session_id: session_id.clone(),
                        });
                        let outcome = ptc
                            .execute_with_arc_invoker(&req, invoker)
                            .await
                            .map_err(|e| RuntimeError::Other(e.to_string()))?;
                        let held = eng.sessions.held_inputs(&session_id);
                        Ok(json!({
                            "output": outcome.output,
                            "tool_records": outcome.tool_records,
                            "held_inputs": held,
                        }))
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
                        let session_id = extract_session_id(&env.payload);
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
    permissions_path: PathBuf,
    ptc_runtime: Arc<WasmtimePtcRuntime>,
}

impl CuaFactory {
    pub fn new(permissions_path: PathBuf, ptc_runtime: Arc<WasmtimePtcRuntime>) -> Self {
        Self {
            permissions_path,
            ptc_runtime,
        }
    }
}

impl PluginFactory for CuaFactory {
    fn manifest(&self) -> PluginManifestV2 {
        CuaPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(CuaPlugin::new(
            self.permissions_path.clone(),
            Arc::clone(&self.ptc_runtime),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_adapters_cua::{CuaAppDescriptor, CuaConsentChoice, MockCuaProvider};
    use std::collections::BTreeMap;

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
            engine: Arc::clone(&engine),
            session_id: "sess-ptc".into(),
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
