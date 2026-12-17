//! Host-owned EventBus handlers (`host.plugins.*`) decoupling `agistack.plugin-tools`
//! from direct `Arc<PluginManager>` references.
//!
//! Uses `Weak<PluginManager>` (zero `Arc` reference cycle), binds automatic cleanup
//! to `kernel.context().effects()`, and enforces defense-in-depth `env.caller_superadmin`
//! checks on every handler.

use std::sync::Arc;

use agistack_runtime::{EventEnvelope, PrincipalContext, RuntimeError};
use serde_json::{json, Value};

use crate::fiber_bridge::PluginInstallRequest;
use crate::manager::PluginManager;
use crate::market::MarketSearchQuery;

pub use agistack_runtime::management::{
    TOPIC_HOST_PLUGINS_MANAGE, TOPIC_HOST_PLUGINS_MARKET, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
};

pub const TOPIC_HOST_PLUGINS_RECOMMEND: &str = "host.plugins.recommend";
pub const TOPIC_HOST_PLUGIN_RECOMMENDED: &str = "host.plugin.recommended";

impl PluginManager {
    /// Register Host-owned `host.plugins.{manage,market,runtime_inspect}` EventBus
    /// request/reply handlers using a weak back-reference to `self`.
    pub(crate) fn register_host_event_handlers(self: &Arc<Self>) {
        let effects = self.kernel.context().effects();

        {
            let weak = Arc::downgrade(self);
            let _ = self.kernel.events().handle(
                "host",
                TOPIC_HOST_PLUGINS_MARKET,
                Arc::new(move |env| {
                    let weak_inner = weak.clone();
                    Box::pin(async move {
                        let mgr = upgrade_manager(&weak_inner)?;
                        authorize_host_plugin_caller(&mgr, &env, TOPIC_HOST_PLUGINS_MARKET)?;
                        handle_market_action(&mgr, &env.payload)
                            .await
                            .map_err(RuntimeError::Other)
                    })
                }),
                effects,
            );
        }

        {
            let weak = Arc::downgrade(self);
            let _ = self.kernel.events().handle(
                "host",
                TOPIC_HOST_PLUGINS_MANAGE,
                Arc::new(move |env| {
                    let weak_inner = weak.clone();
                    Box::pin(async move {
                        let mgr = upgrade_manager(&weak_inner)?;
                        authorize_host_plugin_caller(&mgr, &env, TOPIC_HOST_PLUGINS_MANAGE)?;
                        handle_manager_action(&mgr, &env.payload)
                            .await
                            .map_err(RuntimeError::Other)
                    })
                }),
                effects,
            );
        }

        {
            let weak = Arc::downgrade(self);
            let _ = self.kernel.events().handle(
                "host",
                TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
                Arc::new(move |env| {
                    let weak_inner = weak.clone();
                    Box::pin(async move {
                        let mgr = upgrade_manager(&weak_inner)?;
                        authorize_host_plugin_caller(
                            &mgr,
                            &env,
                            TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
                        )?;
                        handle_inspect_action(&mgr, &env)
                            .await
                            .map_err(RuntimeError::Other)
                    })
                }),
                effects,
            );
        }

        {
            let weak = Arc::downgrade(self);
            let _ = self.kernel.events().handle(
                "host",
                crate::session_plugins::TOPIC_HOST_PLUGINS_SESSION_PLUGIN,
                Arc::new(move |env| {
                    let weak_inner = weak.clone();
                    Box::pin(async move {
                        let mgr = upgrade_manager(&weak_inner)?;
                        authorize_host_plugin_caller(
                            &mgr,
                            &env,
                            crate::session_plugins::TOPIC_HOST_PLUGINS_SESSION_PLUGIN,
                        )?;
                        handle_session_plugin_action(&mgr, &env)
                            .await
                            .map_err(RuntimeError::Other)
                    })
                }),
                effects,
            );
        }

        {
            let weak = Arc::downgrade(self);
            let _ = self.kernel.events().handle(
                "host",
                TOPIC_HOST_PLUGINS_RECOMMEND,
                Arc::new(move |env| {
                    let weak_inner = weak.clone();
                    Box::pin(async move {
                        let mgr = upgrade_manager(&weak_inner)?;
                        authorize_host_plugin_caller(&mgr, &env, TOPIC_HOST_PLUGINS_RECOMMEND)?;
                        handle_recommend_action(&mgr, &env)
                            .await
                            .map_err(RuntimeError::Other)
                    })
                }),
                effects,
            );
        }

        // A scope denial is known to precede any tool effects. Reject it in the
        // policy phase so recovery never mistakes it for an interrupted write.
        // The handlers still enforce the same check for direct bus requests.
        self.kernel.events().intercept(
            "tools.pipeline",
            20,
            Arc::new(|mut env, next| {
                Box::pin(async move {
                    let args = &env.payload["arguments"];
                    let scoped = match env.payload["tool"].as_str() {
                        Some("session_plugin" | "plugin_recommend") => true,
                        Some("runtime_inspect") => args["scope"] == "client_slots",
                        _ => false,
                    };
                    if scoped && env.caller_auth_method == "session_tool" {
                        if let Err(reason) = target_session(&env, args) {
                            env.payload["denied_code"] = json!("SESSION_SCOPE_DENIED");
                            env.payload["denied_reason"] = Value::String(reason);
                            return Ok(env.payload);
                        }
                    }
                    next(env).await
                })
            }),
            effects,
        );
        self.session_plugins
            .register_prompt_feedback_interceptor(&self.kernel, effects);
    }
}

fn authorize_host_plugin_caller(
    manager: &PluginManager,
    env: &EventEnvelope,
    topic: &str,
) -> Result<(), RuntimeError> {
    if env.caller_superadmin {
        return Ok(());
    }
    // A session may propose a change, never grant permissions, accept risk,
    // replace code or modify the global profile. Those require an admin.
    let read_only = match topic {
        TOPIC_HOST_PLUGINS_MANAGE => env.payload["action"] == "list",
        TOPIC_HOST_PLUGINS_RUNTIME_INSPECT => matches!(
            env.payload["scope"].as_str(),
            Some("services" | "plugins" | "runtime" | "tools" | "client_slots")
        ),
        TOPIC_HOST_PLUGINS_MARKET => matches!(
            env.payload["action"].as_str(),
            Some("list_indexes" | "search" | "versions")
        ),
        TOPIC_HOST_PLUGINS_RECOMMEND
        | crate::session_plugins::TOPIC_HOST_PLUGINS_SESSION_PLUGIN => true,
        _ => false,
    };
    if read_only
        && !manager.profile_name.eq_ignore_ascii_case("cloud")
        && manager
            .kernel
            .permissions()
            .check_plugin_capability(
                &env.source_plugin,
                &env.tenant_id,
                agistack_runtime::scoped_api::guest::MANAGEMENT_DELEGATION,
            )
            .is_ok()
        && env.tenant_id == "default"
        && env.user_id.starts_with("session:")
        && env.caller_auth_method == "session_delegate"
    {
        return Ok(());
    }
    Err(RuntimeError::PermissionDenied {
        plugin: env.source_plugin.clone(),
        capability: topic.to_string(),
        reason: format!("event topic '{topic}' strictly requires platform superadmin privileges"),
    })
}

fn upgrade_manager(
    weak: &std::sync::Weak<PluginManager>,
) -> Result<Arc<PluginManager>, RuntimeError> {
    weak.upgrade()
        .ok_or_else(|| RuntimeError::Other("host PluginManager has shut down".into()))
}

pub(crate) async fn handle_market_action(
    manager: &Arc<PluginManager>,
    args: &Value,
) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required field 'action'".to_string())?;
    match action {
        "list_indexes" => Ok(json!({ "indexes": manager.list_indexes() })),
        "search" => {
            let q = MarketSearchQuery {
                query: args
                    .get("query")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                category: args
                    .get("category")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                kind: args.get("kind").and_then(Value::as_str).map(str::to_string),
                sort: args.get("sort").and_then(Value::as_str).map(str::to_string),
                page: args.get("page").and_then(Value::as_u64).unwrap_or(1) as usize,
                page_size: args.get("page_size").and_then(Value::as_u64).unwrap_or(20) as usize,
                ..Default::default()
            };
            let resp = manager.search_market(&q).await;
            serde_json::to_value(resp).map_err(|e| e.to_string())
        }
        "versions" => {
            let pid = required_str(args, "plugin_id")?;
            let versions = manager.market_versions(pid).await?;
            Ok(json!({ "plugin_id": pid, "versions": versions }))
        }
        "detail" => {
            let target = args
                .get("spec")
                .or_else(|| args.get("plugin_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| "missing 'plugin_id' or 'spec'".to_string())?;
            let detail = manager.inspect_spec(target).await?;
            serde_json::to_value(detail).map_err(|e| e.to_string())
        }
        other => Err(format!("unsupported plugin_market action '{other}'")),
    }
}

pub(crate) async fn handle_manager_action(
    manager: &Arc<PluginManager>,
    args: &Value,
) -> Result<Value, String> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required field 'action'".to_string())?;
    match action {
        "list" => {
            let plugins = manager.list_plugins().await;
            Ok(json!({ "plugins": plugins }))
        }
        "inspect" => {
            let target = args
                .get("spec")
                .or_else(|| args.get("plugin_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| "missing 'plugin_id' or 'spec'".to_string())?;
            let detail = manager.inspect_spec(target).await?;
            serde_json::to_value(detail).map_err(|e| e.to_string())
        }
        "enable" => {
            let pid = required_str(args, "plugin_id")?;
            let cascade = args
                .get("cascade")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let res = manager.toggle_plugin(pid, true, cascade).await?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "disable" => {
            let pid = required_str(args, "plugin_id")?;
            let cascade = args
                .get("cascade")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let res = manager.toggle_plugin(pid, false, cascade).await?;
            serde_json::to_value(res).map_err(|e| e.to_string())
        }
        "install" => {
            let spec = args
                .get("spec")
                .or_else(|| args.get("plugin_id"))
                .and_then(Value::as_str)
                .ok_or_else(|| "missing 'spec' or 'plugin_id'".to_string())?;
            let task = manager.enqueue_install(PluginInstallRequest {
                spec: spec.to_string(),
                allow_incompatible: args
                    .get("allow_incompatible")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                accept_risk: args
                    .get("accept_risk")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                risk_reason: args
                    .get("reason")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            })?;
            let final_snap = if args.get("wait").and_then(Value::as_bool).unwrap_or(true) {
                manager
                    .tasks()
                    .wait_for(&task.id, 90_000)
                    .await
                    .unwrap_or(task)
            } else {
                task
            };
            serde_json::to_value(final_snap).map_err(|e| e.to_string())
        }
        "update" => {
            let pid = required_str(args, "plugin_id")?;
            let task = manager.enqueue_update(pid)?;
            let final_snap = if args.get("wait").and_then(Value::as_bool).unwrap_or(true) {
                manager
                    .tasks()
                    .wait_for(&task.id, 90_000)
                    .await
                    .unwrap_or(task)
            } else {
                task
            };
            serde_json::to_value(final_snap).map_err(|e| e.to_string())
        }
        "uninstall" => {
            let pid = required_str(args, "plugin_id")?;
            let task = manager.enqueue_uninstall(pid)?;
            let final_snap = if args.get("wait").and_then(Value::as_bool).unwrap_or(true) {
                manager
                    .tasks()
                    .wait_for(&task.id, 60_000)
                    .await
                    .unwrap_or(task)
            } else {
                task
            };
            serde_json::to_value(final_snap).map_err(|e| e.to_string())
        }
        "task_status" => {
            if let Some(tid) = args.get("task_id").and_then(Value::as_str) {
                let task = manager
                    .tasks()
                    .get(tid)
                    .ok_or_else(|| format!("unknown task '{tid}'"))?;
                serde_json::to_value(task).map_err(|e| e.to_string())
            } else {
                Ok(json!({ "tasks": manager.tasks().list() }))
            }
        }
        "list_exemptions" => Ok(json!({ "exemptions": manager.list_exemptions() })),
        "allow_version" => {
            let pid = required_str(args, "plugin_id")?;
            let ver = required_str(args, "version")?;
            let accept_risk = args
                .get("accept_risk")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("operator accepted compatibility risk");
            let ex = manager.set_exemption(pid, ver, accept_risk, reason)?;
            serde_json::to_value(ex).map_err(|e| e.to_string())
        }
        "revoke_version" => {
            let pid = required_str(args, "plugin_id")?;
            let revoked = manager.revoke_exemption(pid)?;
            Ok(json!({ "plugin_id": pid, "revoked": revoked }))
        }
        other => Err(format!("unsupported plugin_manager action '{other}'")),
    }
}

pub(crate) async fn handle_inspect_action(
    manager: &Arc<PluginManager>,
    env: &EventEnvelope,
) -> Result<Value, String> {
    use agistack_runtime::ScopedWsPort;

    let args = &env.payload;
    let scope = args
        .get("scope")
        .and_then(Value::as_str)
        .ok_or_else(|| "missing required field 'scope'".to_string())?;
    let kernel = manager.kernel();
    let rt = manager.runtime();
    match scope {
        "services" => {
            let active = rt.active_capabilities();
            Ok(json!({
                "scope": "services",
                "active_capabilities": active,
                "handled_event_topics": kernel.events().handled_topics(),
                "registered_routes": kernel.routes().list(),
                "registered_ws_routes": kernel.ws_routes().list_ws(),
                "dependency_edges": rt.dependency_edges(),
            }))
        }
        "plugins" => Ok(json!({
            "scope": "plugins",
            "fibers": rt.list_fibers(),
            "dependency_edges": rt.dependency_edges(),
            "plugins": manager.list_plugins().await,
        })),
        "configs" => {
            let schemas = rt.settings().schemas();
            let namespaces: Vec<Value> = schemas
                .into_iter()
                .map(|s| {
                    let rev = rt.settings().revision(&s.namespace).unwrap_or(1);
                    let val = rt
                        .settings()
                        .get_redacted(&s.namespace)
                        .unwrap_or_else(|| json!({}));
                    json!({
                        "namespace": s.namespace,
                        "title": s.title,
                        "revision": rev,
                        "value": val,
                    })
                })
                .collect();
            Ok(json!({
                "scope": "configs",
                "namespaces": namespaces,
            }))
        }
        "runtime" => Ok(json!({
            "scope": "runtime",
            "profile": manager.profile_name(),
            "host_api_version": crate::manifest::AGISTACK_PLUGIN_API_VERSION,
            "active_plugins": kernel.active_manifests().into_iter().map(|m| m.id).collect::<Vec<_>>(),
            "routes_count": kernel.routes().list().len() + kernel.ws_routes().list_ws().len(),
            "event_catalog_count": kernel.events().catalog().len(),
            "pending_restarts": manager.pending_restarts(),
        })),
        "tools" => {
            let catalog = kernel
                .events()
                .run_intercept(
                    EventEnvelope::new(
                        "tools.catalog",
                        "host",
                        &env.to_principal(),
                        json!({ "tools": [] }),
                    ),
                    Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
                )
                .await
                .unwrap_or_else(|_| json!({ "tools": [] }));
            let tools = catalog
                .get("tools")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            Ok(json!({
                "scope": "tools",
                "count": tools.len(),
                "tools": tools,
            }))
        }
        "diagnostics" => {
            serde_json::to_value(manager.diagnostics().await).map_err(|e| e.to_string())
        }
        "client_slots" => {
            let session_id = target_session(env, args)?;
            let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
            manager
                .inspect_client_slots(&env.tenant_id, session_id, timeout_ms)
                .await
        }
        other => Err(format!("unsupported runtime_inspect scope '{other}'")),
    }
}

fn required_str<'a>(args: &'a Value, field: &str) -> Result<&'a str, String> {
    args.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("missing required string field '{field}'"))
}

/// A session tool's target comes from the caller authenticated by plugin-tools.
/// Host administrators may explicitly select a session or inspect the active client.
fn target_session<'a>(env: &'a EventEnvelope, args: &'a Value) -> Result<Option<&'a str>, String> {
    let requested = match args.get("session_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(id)) => Some(id.trim()).filter(|id| !id.is_empty()),
        Some(_) => return Err("session_id must be a string".into()),
    };
    if env.caller_superadmin {
        return Ok(requested);
    }
    let caller = env
        .user_id
        .strip_prefix("session:")
        .filter(|id| !id.is_empty() && id.trim() == *id)
        .ok_or_else(|| "missing caller session_id".to_string())?;
    if requested.is_some_and(|id| id != caller) {
        return Err("session_id mismatch with calling session".into());
    }
    Ok(Some(caller))
}

async fn handle_session_plugin_action(
    manager: &Arc<PluginManager>,
    env: &EventEnvelope,
) -> Result<Value, String> {
    if manager.profile_name().eq_ignore_ascii_case("cloud") {
        return Err("session dynamic plugins are disabled on the cloud profile".to_string());
    }
    let args = &env.payload;
    let action = required_str(args, "action")?;
    let session_id = target_session(env, args)?
        .ok_or_else(|| "missing required string field 'session_id'".to_string())?;

    match action {
        "propose" => {
            let mut proposal = args.clone();
            proposal["session_id"] = Value::String(session_id.to_string());
            let input = serde_json::from_value(proposal)
                .map_err(|e| format!("invalid session_plugin propose payload: {e}"))?;
            let view = manager
                .session_plugins()
                .propose(manager.kernel(), &env.tenant_id, input)
                .await?;
            serde_json::to_value(view).map_err(|e| e.to_string())
        }
        "list" => {
            let items = manager.session_plugins().list(&env.tenant_id, session_id);
            Ok(json!({ "session_id": session_id, "plugins": items }))
        }
        "dispose" => {
            let disposed = manager
                .session_plugins()
                .dispose_session(manager.kernel(), &env.tenant_id, session_id)
                .await;
            Ok(json!({ "session_id": session_id, "disposed_count": disposed }))
        }
        other => Err(format!("unsupported session_plugin action '{other}'")),
    }
}

#[derive(serde::Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../packages/plugin-contracts/src/generated/"
    )
)]
pub struct PluginRecommendation {
    recommendation_id: String,
    session_id: Option<String>,
    tenant_id: String,
    plugin_id: String,
    title: String,
    reason: String,
    #[cfg_attr(test, ts(type = "'install' | 'enable'"))]
    action: String,
    version: Option<String>,
    source: Option<String>,
    permissions: Vec<String>,
    already_installed: bool,
    already_enabled: bool,
    requires_user_confirmation: bool,
}

async fn handle_recommend_action(
    manager: &Arc<PluginManager>,
    env: &EventEnvelope,
) -> Result<Value, String> {
    let args = &env.payload;
    let plugin_id = required_str(args, "plugin_id")?;
    let reason = required_str(args, "reason")?;
    let title = args
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(plugin_id);
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .filter(|s| matches!(*s, "install" | "enable"))
        .unwrap_or("enable");
    let session_id = target_session(env, args)?;
    let version = args.get("version").and_then(Value::as_str);
    let source = args.get("source").and_then(Value::as_str);
    let permissions: Vec<String> = args
        .get("permissions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();

    let recommendation_id = uuid::Uuid::new_v4().to_string();
    let installed = manager
        .list_plugins()
        .await
        .into_iter()
        .find(|p| p.id == plugin_id);
    let payload = serde_json::to_value(PluginRecommendation {
        recommendation_id,
        session_id: session_id.map(str::to_owned),
        tenant_id: env.tenant_id.clone(),
        plugin_id: plugin_id.to_owned(),
        title: title.to_owned(),
        reason: reason.to_owned(),
        action: action.to_owned(),
        version: version.map(str::to_owned),
        source: source.map(str::to_owned),
        permissions,
        already_installed: installed.is_some(),
        already_enabled: installed.as_ref().is_some_and(|p| p.enabled),
        requires_user_confirmation: true,
    })
    .map_err(|e| e.to_string())?;

    let mut principal = PrincipalContext::system();
    principal.tenant_id = env.tenant_id.clone();
    let _ = manager
        .kernel()
        .events()
        .publish(EventEnvelope::new(
            TOPIC_HOST_PLUGIN_RECOMMENDED,
            "host",
            &principal,
            payload.clone(),
        ))
        .await;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_plugin_tools::PluginToolsFactory;
    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::HostKernel;

    async fn setup() -> (tempfile::TempDir, Arc<PluginManager>, PrincipalContext) {
        let dir = tempfile::tempdir().unwrap();
        let manager = PluginManager::new(
            "desktop",
            dir.path(),
            HostKernel::new("desktop"),
            Arc::new(WasmtimePtcRuntime::new()),
        );
        manager.register_native_plugin(Arc::new(PluginToolsFactory::new()));
        manager
            .toggle_plugin("agistack.plugin-tools", true, false)
            .await
            .unwrap();
        let mut caller = PrincipalContext::anonymous("default");
        caller.role = "member".into();
        caller.user_id = "session:a".into();
        caller.auth_method = "session_tool".into();
        (dir, manager, caller)
    }

    async fn invoke(
        manager: &PluginManager,
        caller: &PrincipalContext,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, RuntimeError> {
        let response = manager
            .kernel()
            .events()
            .request(EventEnvelope::new(
                format!("tools.invoke.{tool}"),
                "agistack.agent-runtime",
                caller,
                json!({ "arguments": arguments }),
            ))
            .await?;
        Ok(serde_json::from_str(response["output"].as_str().unwrap()).unwrap())
    }

    fn proposal() -> Value {
        json!({
            "action": "propose", "plugin_id": "demo", "rev": "v1", "title": "Demo",
            "ui_slot": { "slot": "conversation.chat.turnTail", "entry_id": "item", "html": "hello" }
        })
    }

    #[tokio::test]
    async fn session_tool_proposal_defaults_to_caller_and_admin_can_target_another_session() {
        let (_dir, manager, caller) = setup().await;
        let a = invoke(&manager, &caller, "session_plugin", proposal())
            .await
            .unwrap();
        assert_eq!(a["session_id"], "a");
        let mut other = proposal();
        other["session_id"] = json!("b");
        let admin = PrincipalContext::local_desktop();
        let b = invoke(&manager, &admin, "session_plugin", other)
            .await
            .unwrap();
        assert_eq!(b["session_id"], "b");
        let disposed = invoke(
            &manager,
            &caller,
            "session_plugin",
            json!({"action": "dispose", "session_id":"a"}),
        )
        .await
        .unwrap();
        assert_eq!(disposed["disposed_count"], 1);
        assert_eq!(manager.session_plugins().list("default", "b").len(), 1);
    }

    #[tokio::test]
    async fn session_tool_cannot_redirect_actions_to_another_session() {
        let (_dir, manager, caller) = setup().await;
        for (tool, mut args) in [
            ("session_plugin", proposal()),
            ("session_plugin", json!({"action": "list"})),
            ("session_plugin", json!({"action": "dispose"})),
            (
                "plugin_recommend",
                json!({"plugin_id": "demo", "reason": "test"}),
            ),
            (
                "runtime_inspect",
                json!({"scope": "client_slots", "timeout_ms": 50}),
            ),
        ] {
            args["session_id"] = json!("b");
            let err = invoke(&manager, &caller, tool, args).await.unwrap_err();
            assert!(err.to_string().contains("session_id mismatch"), "{err}");
        }
        assert!(manager.session_plugins().list("default", "b").is_empty());
    }
}
