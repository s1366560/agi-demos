use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_llm::realtime::RealtimeSessionConfig;
use agistack_llm::ModelsDevRegistry;
use agistack_llm_router_contracts::{BoundRealtimeBrokerHandle, TOPIC_LLM_REALTIME_REBOUND};
use agistack_plugin_sdk::native::{
    PluginHttpRequest, PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use agistack_runtime::{
    EventEnvelope, HostKernel, InMemoryScopedStorage, PluginRuntimeKind, ScopedSecretPort,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::plugin::{LlmRouterPlugin, LLM_PLUGIN_ID};

#[derive(Default)]
struct SecretStore {
    entries: Mutex<HashMap<(String, String, String), String>>,
}

impl SecretStore {
    fn seed(&self, tenant: &str, plugin: &str, key: &str, value: &str) {
        self.entries.lock().unwrap().insert(
            (tenant.into(), plugin.into(), key.into()),
            value.to_string(),
        );
    }

    fn clear_key(&self, tenant: &str, plugin: &str, key: &str) {
        self.entries
            .lock()
            .unwrap()
            .remove(&(tenant.into(), plugin.into(), key.into()));
    }
}

#[async_trait]
impl ScopedSecretPort for SecretStore {
    async fn get_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<Option<String>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .get(&(tenant_id.into(), plugin_id.into(), key.into()))
            .cloned())
    }

    async fn set_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
        value: &str,
    ) -> RuntimeResult<()> {
        self.entries.lock().unwrap().insert(
            (tenant_id.into(), plugin_id.into(), key.into()),
            value.to_string(),
        );
        Ok(())
    }

    async fn delete_secret(
        &self,
        tenant_id: &str,
        plugin_id: &str,
        key: &str,
    ) -> RuntimeResult<bool> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .remove(&(tenant_id.into(), plugin_id.into(), key.into()))
            .is_some())
    }
}

/// Minimal `llm:realtime`-only consumer (zero `llm:bind`, zero `llm:use`, zero `secret:self`).
struct RealtimeOnlyConsumer {
    api: Arc<Mutex<Option<ScopedHostApi>>>,
    events: Arc<Mutex<Vec<EventEnvelope>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for RealtimeOnlyConsumer {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.realtime.only_consumer",
            "Realtime Only Consumer",
            "1.0.0",
            PluginRuntimeKind::NativeModule,
        );
        m.permissions.required = vec![
            "llm:realtime".into(),
            format!("event:subscribe:{TOPIC_LLM_REALTIME_REBOUND}"),
        ];
        m
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        *self.api.lock().unwrap() = Some(host.clone());
        let events = Arc::clone(&self.events);
        host.events_subscribe(
            TOPIC_LLM_REALTIME_REBOUND,
            "*",
            Arc::new(move |env| {
                let events = Arc::clone(&events);
                Box::pin(async move {
                    events.lock().unwrap().push(env);
                })
            }),
        )?;
        Ok(())
    }
}

struct SecurityHarness {
    kernel: HostKernel,
    secrets: Arc<SecretStore>,
    consumer_api: Arc<Mutex<Option<ScopedHostApi>>>,
    rebound_events: Arc<Mutex<Vec<EventEnvelope>>>,
}

impl SecurityHarness {
    async fn new() -> Self {
        let kernel = HostKernel::new("desktop");
        let storage = Arc::new(InMemoryScopedStorage::new());
        let secrets = Arc::new(SecretStore::default());
        kernel.attach_storage_port(storage);
        kernel.attach_secret_port(secrets.clone());

        let consumer_api = Arc::new(Mutex::new(None));
        let rebound_events = Arc::new(Mutex::new(Vec::new()));
        kernel
            .mount_plugin(
                Arc::new(RealtimeOnlyConsumer {
                    api: Arc::clone(&consumer_api),
                    events: Arc::clone(&rebound_events),
                }),
                None,
                None,
            )
            .await
            .unwrap();
        kernel
            .mount_plugin(
                Arc::new(LlmRouterPlugin::new(
                    Arc::new(ModelsDevRegistry::builtin_only()),
                    None,
                    "local".into(),
                    "echo".into(),
                    String::new(),
                )),
                Some(json!({ "auto_sync_catalog": false })),
                None,
            )
            .await
            .unwrap();

        Self {
            kernel,
            secrets,
            consumer_api,
            rebound_events,
        }
    }

    fn consumer_host(&self) -> ScopedHostApi {
        self.consumer_api.lock().unwrap().clone().unwrap()
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let matched = self
            .kernel
            .routes()
            .match_route(LLM_PLUGIN_ID, method, path)
            .unwrap_or_else(|| panic!("route {method} {path} not registered"));
        let req = PluginHttpRequest {
            method: method.to_string(),
            plugin_id: LLM_PLUGIN_ID.to_string(),
            relative_path: path.to_string(),
            full_path: matched.info.full_path.clone(),
            path_params: matched.path_params,
            query: BTreeMap::new(),
            headers: BTreeMap::new(),
            body: body
                .map(|v| serde_json::to_vec(&v).unwrap())
                .unwrap_or_default(),
            principal: PrincipalContext::local_desktop(),
            trace_id: "realtime-sec-test".to_string(),
        };
        let resp = (matched.handler)(req).await;
        let parsed = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
        (resp.status, parsed)
    }
}

#[tokio::test]
async fn realtime_open_session_fails_closed_on_revocations_deleted_key_and_stale_handle() {
    let h = SecurityHarness::new().await;
    let openai_secret = "sk-proj-DO-NOT-LEAK-OPEN-SESSION-1111";
    let gemini_secret = "AIzaSy-DO-NOT-LEAK-OPEN-SESSION-2222";
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        openai_secret,
    );
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.google.api_key",
        gemini_secret,
    );

    let (status, body) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "openai",
                "model": "gpt-realtime",
                "base_url": "ws://127.0.0.1:9/v1/realtime"
            })),
        )
        .await;
    assert_eq!(status, 200, "configure failed: {body}");

    // Clone a handle from the `llm:realtime`-only consumer.
    let (_, handle_v1) = h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .expect("expected live realtime handle");

    let assert_auth_error_no_secret = |label: &str, err: agistack_core::ports::CoreError| {
        let rendered = format!("{err} | {err:?}");
        assert!(
            rendered.contains("AUTH_ERROR"),
            "{label}: expected AUTH_ERROR, got {rendered}"
        );
        assert!(
            !rendered.contains(openai_secret) && !rendered.contains(gemini_secret),
            "{label}: raw vault API key leaked in error: {rendered}"
        );
    };

    let original_grants = h.kernel.permissions().plugin_grants(LLM_PLUGIN_ID);

    // 1. Revoking `llm:bind` on llm-router denies BOTH `realtime_model_handle` AND cloned `open_session`.
    h.kernel.permissions().set_plugin_grants(
        LLM_PLUGIN_ID,
        original_grants
            .iter()
            .filter(|g| g.as_str() != "llm:bind")
            .cloned(),
    );
    assert!(
        h.consumer_host()
            .realtime_model_handle::<BoundRealtimeBrokerHandle>()
            .unwrap()
            .is_none(),
        "realtime_model_handle must fail closed when owner loses llm:bind"
    );
    let err_bind = handle_v1
        .0
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .expect("open_session must fail closed when owner loses llm:bind");
    assert_auth_error_no_secret("llm:bind revoked", err_bind);

    // Restore `llm:bind`.
    h.kernel
        .permissions()
        .set_plugin_grants(LLM_PLUGIN_ID, original_grants.clone());

    // 2. Revoking `secret:self` on llm-router causes `open_session` to fail closed with AUTH_ERROR.
    h.kernel.permissions().set_plugin_grants(
        LLM_PLUGIN_ID,
        original_grants
            .iter()
            .filter(|g| g.as_str() != "secret:self")
            .cloned(),
    );
    let err_secret_cap = handle_v1
        .0
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .expect("open_session must fail closed when owner loses secret:self");
    assert_auth_error_no_secret("secret:self revoked", err_secret_cap);

    // Restore `secret:self`.
    h.kernel
        .permissions()
        .set_plugin_grants(LLM_PLUGIN_ID, original_grants);

    // 3. Removing the Vault key directly causes `open_session` to fail closed with AUTH_ERROR.
    h.secrets
        .clear_key("default", LLM_PLUGIN_ID, "provider.openai.api_key");
    let err_missing_key = handle_v1
        .0
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .expect("open_session must fail closed when vault key is deleted");
    assert_auth_error_no_secret("vault key deleted", err_missing_key);

    // Re-seed OpenAI key, then rebind slot to Gemini -> previously cloned `handle_v1` is STALE!
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        openai_secret,
    );
    let (rebind_s, _) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "google",
                "model": "gemini-2.5-flash-native-audio-preview"
            })),
        )
        .await;
    assert_eq!(rebind_s, 200);

    let err_superseded = handle_v1
        .0
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .expect("superseded handle must fail closed after rebind");
    assert_auth_error_no_secret("superseded handle after rebind", err_superseded);

    // 4. Clone the new handle, then clear the Realtime slot -> cloned handle fails closed!
    let (_, handle_v2) = h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .expect("expected live v2 handle");
    let (clear_s, _) = h
        .call("POST", "/realtime", Some(json!({ "clear": true })))
        .await;
    assert_eq!(clear_s, 200);

    let err_cleared = handle_v2
        .0
        .open_session(RealtimeSessionConfig::default())
        .await
        .err()
        .expect("cleared handle must fail closed after clear");
    assert_auth_error_no_secret("stale handle after clear", err_cleared);
}

#[tokio::test]
async fn realtime_settings_update_key_save_rebinds_waiting_slot_and_emits_event() {
    let h = SecurityHarness::new().await;
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.google.api_key",
        "AIza-initial-key",
    );

    // 1. Configure Google realtime slot, then delete its Vault key so it sits persisted-but-unbound.
    let (s, _) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({ "provider": "google", "model": "gemini-live-settings-sync" })),
        )
        .await;
    assert_eq!(s, 200);
    let (del_s, _) = h.call("DELETE", "/providers/google/key", None).await;
    assert_eq!(del_s, 200);
    assert!(h.kernel.active_realtime_model_metadata().is_none());
    h.rebound_events.lock().unwrap().clear();

    // 2. Save a fresh Google key via plugin settings update (`on_settings_update`).
    h.kernel
        .context()
        .settings()
        .update(
            &format!("plugin:{LLM_PLUGIN_ID}"),
            json!({
                "provider": "google",
                "model": "gemini-2.5-flash",
                "base_url": "",
                "api_key": "AIza-restored-via-settings",
                "auto_sync_catalog": false
            }),
        )
        .unwrap();

    // Wait briefly for the spawned `on_settings_update` task to complete.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if h.kernel.active_realtime_model_metadata().is_some()
            && !h.rebound_events.lock().unwrap().is_empty()
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for on_settings_update to rebind realtime slot"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let meta = h
        .kernel
        .active_realtime_model_metadata()
        .expect("realtime slot must rebind after settings key save");
    assert_eq!(meta.provider, "google");
    assert_eq!(meta.model, "gemini-live-settings-sync");

    let events = h.rebound_events.lock().unwrap().clone();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].topic, TOPIC_LLM_REALTIME_REBOUND);
    assert_eq!(events[0].payload["bound"], json!(true));
    assert_eq!(events[0].payload["provider"], json!("google"));
    assert_eq!(
        events[0].payload["model"],
        json!("gemini-live-settings-sync")
    );
    assert!(!events[0]
        .payload
        .to_string()
        .contains("AIza-restored-via-settings"));
}

#[tokio::test]
async fn realtime_rejects_overlong_or_control_char_model_identifier() {
    let h = SecurityHarness::new().await;
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        "sk-model-val",
    );

    let overlong = "m".repeat(257);
    for bad_model in [
        overlong.as_str(),
        "gpt-realtime\nX-Injected: 1",
        "gpt\x00rt",
    ] {
        let (status, _) = h
            .call(
                "POST",
                "/realtime",
                Some(json!({ "provider": "openai", "model": bad_model })),
            )
            .await;
        assert_eq!(
            status, 400,
            "expected 400 for invalid model '{bad_model:?}'"
        );
    }
}
