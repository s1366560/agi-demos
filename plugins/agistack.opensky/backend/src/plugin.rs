//! Zero-privilege `agistack.opensky` in-host plugin, EventBus tool
//! advertisement/invocation, model/realtime rebind subscriptions, and
//! publication-gated OS hotkey/Tray binding.

use std::sync::Arc;

use agistack_agent_runtime_contracts::{
    tool_invoke_topic, TOPIC_AGENT_SESSION_DELETED, TOPIC_TOOLS_CATALOG,
};
use agistack_opensky_contracts::{OPENSKY_PLUGIN_ID, TOOL_DESKTOP};
use agistack_plugin_sdk::native::{
    PluginFactory, PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use agistack_runtime::DesktopSurfaceRequest;
use agistack_skills_rules_contracts::TOPIC_SKILLS_REGISTER_RUNTIME;
use async_trait::async_trait;
use serde_json::{json, Value};

mod state;

pub use agistack_opensky_contracts::OPENSKY_PLUGIN_ID as PLUGIN_ID;
pub use state::{
    ActiveEscapeGuard, BrowserSessionRecord, OpenskyImageStore, OpenskyState, RecordingStopClaim,
    HOTKEY_TOGGLE_BAR_ID,
};

use crate::guard::execute_desktop_tool;
use crate::routes;

const TOPIC_LLM_MODEL_REBOUND: &str = "llm.model.rebound";
const TOPIC_LLM_REALTIME_REBOUND: &str = "llm.realtime.rebound";
const TOPIC_HOST_PLUGIN_ACTIVATED: &str = "host.plugin.activated";
const TOPIC_DESKTOP_SURFACE_HOTKEY: &str = "desktop.surface.hotkey";
const TOPIC_DESKTOP_SURFACE_TRAY_ASK: &str = "desktop.surface.tray_ask";
const TOPIC_DESKTOP_EPOCH_BUMPED: &str = "desktop.epoch.bumped";
const OPENSKY_SKILL_NAME: &str = "opensky-desktop";

fn matches_current_instance(api: &ScopedHostApi, payload: &Value) -> bool {
    if !api.is_current() {
        return false;
    }
    if let Some(pid) = payload.get("plugin_id").and_then(Value::as_str) {
        if pid != OPENSKY_PLUGIN_ID {
            return false;
        }
    }
    if let Some(gen) = payload.get("generation").and_then(Value::as_u64) {
        if gen != api.generation() {
            return false;
        }
    }
    true
}

fn desktop_tool_catalog_entry() -> Value {
    json!({
        "name": TOOL_DESKTOP,
        "plugin_id": OPENSKY_PLUGIN_ID,
        "description": "Execute a validated closed-set batch of desktop actions (click, double_click, right_click, middle_click, move, drag, scroll, type, press, key_down, key_up, wait, screenshot, label, zoom, click_control) behind risk classification, Host consent, and post-approval drift verification.",
        "read_only": false,
        "mutating": true,
        "elevated": true,
        "host_consent_surface": true,
        "input_schema": {
            "type": "object",
            "required": ["actions"],
            "properties": {
                "actions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 16,
                    "items": {
                        "type": "object",
                        "required": ["action", "effect"],
                        "properties": {
                            "action": { "type": "string" },
                            "effect": { "type": "string" },
                            "x": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "y": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "to_x": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "to_y": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "w": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "h": { "type": "number", "minimum": 0, "maximum": 1000 },
                            "dx": { "type": "integer", "minimum": -3000, "maximum": 3000 },
                            "dy": { "type": "integer", "minimum": -3000, "maximum": 3000 },
                            "text": { "type": "string" },
                            "control_ref": { "type": "string" },
                            "duration_ms": { "type": "integer", "minimum": 0, "maximum": 15000 }
                        }
                    }
                },
                "display_id": { "type": "string" },
                "window_only": { "type": "boolean" }
            }
        }
    })
}

async fn register_opensky_runtime_skill(host: &ScopedHostApi) {
    let payload = json!({
        "name": OPENSKY_SKILL_NAME,
        "description": "Control the local desktop safely via the Opensky `desktop` tool with risk-classified Host consent and drift protection.",
        "when_to_use": "Use when assisting with native desktop applications, UI inspection, or replayable desktop workflows.",
        "body": "# Opensky Desktop Guide\n\nUse the `desktop` tool with validated closed-set batches (1..=16 steps), mandatory `effect`, and 0..=1000 normalized coordinates. Respect user consent denials and never retry after focus or pixel drift.",
        "allowed_tools": [TOOL_DESKTOP],
    });
    let _ = host
        .events_request(
            &PrincipalContext::system(),
            TOPIC_SKILLS_REGISTER_RUNTIME,
            payload,
        )
        .await;
}

/// Zero-privilege in-host continuation for `agistack.opensky`.
pub struct OpenskyPlugin {
    image_store: Option<OpenskyImageStore>,
}

impl Default for OpenskyPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl OpenskyPlugin {
    pub fn new() -> Self {
        Self { image_store: None }
    }

    #[must_use]
    pub fn with_image_store(mut self, store: Option<OpenskyImageStore>) -> Self {
        self.image_store = store;
        self
    }

    pub fn build_manifest() -> PluginManifestV2 {
        crate::manifest()
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for OpenskyPlugin {
    fn manifest(&self) -> PluginManifestV2 {
        Self::build_manifest()
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        let state = Arc::new(OpenskyState::new(host.clone(), self.image_store.clone()));

        {
            let st = Arc::clone(&state);
            host.on_settings_change(move |val| {
                let hotkey_changed = st.apply_settings(val);
                if hotkey_changed
                    && st.host().is_current()
                    && st.host().runtime_profile() == "desktop"
                {
                    st.spawn_sync_hotkeys();
                }
            });
        }

        // 1. Register all 24 HTTP & SSE routes declared in agistack-plugin.toml.
        routes::register_routes(host, Arc::clone(&state))?;

        if host.runtime_profile() != "desktop" {
            return Ok(());
        }

        // 2. Intercept tools.catalog (priority 27) to advertise `desktop` tool
        //    with Host-verified `host_consent_surface: true`.
        host.events_intercept(
            TOPIC_TOOLS_CATALOG,
            27,
            Arc::new(move |mut env, next| {
                Box::pin(async move {
                    let mut tools = env
                        .payload
                        .get("tools")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if !tools
                        .iter()
                        .any(|t| t.get("name").and_then(Value::as_str) == Some(TOOL_DESKTOP))
                    {
                        tools.push(desktop_tool_catalog_entry());
                    }
                    env.payload["tools"] = Value::Array(tools);
                    next(env).await
                })
            }),
        )?;

        // 3. Handle `tools.invoke.desktop`.
        {
            let st = Arc::clone(&state);
            host.events_handle(
                tool_invoke_topic(TOOL_DESKTOP),
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    Box::pin(async move { execute_desktop_tool(&st, &env).await })
                }),
            )?;
        }

        // 4. Subscribe to `llm.model.rebound` and `llm.realtime.rebound` ->
        //    reset reviewMode (never -> matters) and shareControls (-> false).
        {
            let st = Arc::clone(&state);
            host.events_subscribe(
                TOPIC_LLM_MODEL_REBOUND,
                "*",
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    Box::pin(async move {
                        st.handle_model_rebind(false, &env.payload);
                    })
                }),
            )?;
        }
        {
            let st = Arc::clone(&state);
            host.events_subscribe(
                TOPIC_LLM_REALTIME_REBOUND,
                "*",
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    Box::pin(async move {
                        st.voice().bump_rebind_epoch();
                        st.voice().stop_all(&st).await;
                        st.handle_model_rebind(true, &env.payload);
                    })
                }),
            )?;
        }

        // Stop any active live voice session cleanly on plugin unload/reload/disable
        // so background tasks release Arc<OpenskyState> and microphone handles immediately.
        {
            let st = Arc::clone(&state);
            host.on_dispose_async(move || async move {
                st.voice().bump_rebind_epoch();
                st.voice().stop_all(&st).await;
            });
        }

        // 5. Subscribe to `agent.session.deleted` -> release tenant-scoped session mappings & zoom budgets.
        {
            let st = Arc::clone(&state);
            host.events_subscribe(
                TOPIC_AGENT_SESSION_DELETED,
                "*",
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    Box::pin(async move {
                        let tenant_ok = env
                            .payload
                            .get("tenant_id")
                            .and_then(Value::as_str)
                            .is_none_or(|t| t == env.tenant_id);
                        if tenant_ok {
                            if let Some(sid) = env.payload.get("session_id").and_then(Value::as_str)
                            {
                                st.handle_session_deleted(&env.tenant_id, sid);
                            }
                        }
                    })
                }),
            )?;
        }

        // 6. Subscribe to `host.plugin.activated` -> re-register runtime skill when skills-rules mounts.
        {
            let api = host.clone();
            host.events_subscribe(
                TOPIC_HOST_PLUGIN_ACTIVATED,
                "*",
                Arc::new(move |env| {
                    let api = api.clone();
                    Box::pin(async move {
                        if env.payload.get("plugin_id").and_then(Value::as_str)
                            == Some("agistack.skills-rules")
                        {
                            register_opensky_runtime_skill(&api).await;
                        }
                    })
                }),
            )?;
        }

        // 7. Subscribe to generic Host desktop surface/epoch notifications so global invoke
        //    hotkey, Tray "Ask", and Escape/Tray Stop work end-to-end strictly on the current generation.
        {
            let st = Arc::clone(&state);
            let api = host.clone();
            host.events_subscribe(
                TOPIC_DESKTOP_SURFACE_HOTKEY,
                "*",
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    let api = api.clone();
                    Box::pin(async move {
                        if !matches_current_instance(&api, &env.payload) {
                            return;
                        }
                        if env.payload.get("id").and_then(Value::as_str)
                            == Some(HOTKEY_TOGGLE_BAR_ID)
                        {
                            let _ = st
                                .toggle_floating_bar(&PrincipalContext::local_desktop())
                                .await;
                        }
                    })
                }),
            )?;
        }
        {
            let st = Arc::clone(&state);
            let api = host.clone();
            host.events_subscribe(
                TOPIC_DESKTOP_SURFACE_TRAY_ASK,
                "*",
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    let api = api.clone();
                    Box::pin(async move {
                        if !matches_current_instance(&api, &env.payload) {
                            return;
                        }
                        let _ = st
                            .open_floating_bar(&PrincipalContext::local_desktop())
                            .await;
                    })
                }),
            )?;
        }
        {
            let st = Arc::clone(&state);
            let api = host.clone();
            host.events_subscribe(
                TOPIC_DESKTOP_EPOCH_BUMPED,
                "*",
                Arc::new(move |env| {
                    let st = Arc::clone(&st);
                    let api = api.clone();
                    Box::pin(async move {
                        if !matches_current_instance(&api, &env.payload) {
                            return;
                        }
                        let reason = env
                            .payload
                            .get("reason")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if matches!(reason, "escape_hotkey" | "tray_stop") {
                            st.emergency_stop_all(&PrincipalContext::local_desktop())
                                .await;
                        }
                    })
                }),
            )?;
        }

        // 8. Bind ONLY the invoke hotkey (`opensky.toggle_bar`) and Tray strictly inside
        //    `host.on_published(...)` — never hijack bare `"Escape"` while idle!
        {
            let published_host = host.clone();
            let published_state = Arc::clone(&state);
            host.on_published(move || async move {
                let principal = PrincipalContext::local_desktop();
                published_state.sync_hotkeys_now().await;
                let _ = published_host
                    .desktop_surface_call(
                        &principal,
                        DesktopSurfaceRequest::SetTrayStatus {
                            status: "idle".into(),
                            tooltip: Some("Opensky Desktop Assistant".into()),
                        },
                    )
                    .await;
                register_opensky_runtime_skill(&published_host).await;
            })?;
        }

        Ok(())
    }
}

/// Factory registered with `apps/guest-adapters` for signed `agistack.opensky` guests.
#[derive(Default)]
pub struct OpenskyFactory {
    image_store: Option<OpenskyImageStore>,
}

impl OpenskyFactory {
    pub fn new() -> Self {
        Self { image_store: None }
    }

    #[must_use]
    pub fn with_image_store(mut self, store: Option<OpenskyImageStore>) -> Self {
        self.image_store = store;
        self
    }
}

impl PluginFactory for OpenskyFactory {
    fn guest_contract(&self) -> PluginManifestV2 {
        crate::manifest()
    }

    fn manifest(&self) -> PluginManifestV2 {
        OpenskyPlugin::build_manifest()
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(OpenskyPlugin::new().with_image_store(self.image_store.clone()))
    }
}
