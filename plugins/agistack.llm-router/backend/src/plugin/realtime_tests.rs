use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use agistack_llm::ModelsDevRegistry;
use agistack_llm_router_contracts::{
    BoundModelHandle, BoundRealtimeBrokerHandle, RealtimeModelStatusDto, TOPIC_LLM_REALTIME_REBOUND,
};
use agistack_plugin_sdk::native::{
    PluginHttpRequest, PluginManifestV2, PrincipalContext, RuntimeResult, ScopedHostApi,
    ZeroPrivilegePlugin,
};
use agistack_runtime::{
    EventEnvelope, HostKernel, InMemoryScopedStorage, PluginRuntimeKind, ScopedSecretPort,
    ScopedStoragePort,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::plugin::{LlmRouterPlugin, LLM_PLUGIN_ID};

#[derive(Default)]
struct InMemorySecretPort {
    entries: Mutex<HashMap<(String, String, String), String>>,
}

impl InMemorySecretPort {
    fn seed(&self, tenant: &str, plugin: &str, key: &str, value: &str) {
        self.entries.lock().unwrap().insert(
            (tenant.into(), plugin.into(), key.into()),
            value.to_string(),
        );
    }
}

#[async_trait]
impl ScopedSecretPort for InMemorySecretPort {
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

struct RealtimeConsumerProbe {
    api: Arc<Mutex<Option<ScopedHostApi>>>,
    events: Arc<Mutex<Vec<EventEnvelope>>>,
}

#[async_trait]
impl ZeroPrivilegePlugin for RealtimeConsumerProbe {
    fn manifest(&self) -> PluginManifestV2 {
        let mut m = PluginManifestV2::new(
            "test.realtime.consumer",
            "Realtime Consumer",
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

struct TestHarness {
    kernel: HostKernel,
    secrets: Arc<InMemorySecretPort>,
    storage: Arc<InMemoryScopedStorage>,
    consumer_api: Arc<Mutex<Option<ScopedHostApi>>>,
    rebound_events: Arc<Mutex<Vec<EventEnvelope>>>,
}

impl TestHarness {
    async fn new(profile: &str) -> Self {
        let kernel = HostKernel::new(profile);
        let storage = Arc::new(InMemoryScopedStorage::new());
        let secrets = Arc::new(InMemorySecretPort::default());
        kernel.attach_storage_port(storage.clone());
        kernel.attach_secret_port(secrets.clone());
        let h = Self {
            kernel,
            secrets,
            storage,
            consumer_api: Arc::new(Mutex::new(None)),
            rebound_events: Arc::new(Mutex::new(Vec::new())),
        };
        h.mount_consumer().await;
        h.mount_llm_router().await;
        h
    }

    async fn mount_consumer(&self) {
        let probe = Arc::new(RealtimeConsumerProbe {
            api: Arc::clone(&self.consumer_api),
            events: Arc::clone(&self.rebound_events),
        });
        self.kernel.mount_plugin(probe, None, None).await.unwrap();
    }

    async fn mount_llm_router(&self) {
        let plugin = Arc::new(LlmRouterPlugin::new(
            Arc::new(ModelsDevRegistry::builtin_only()),
            None,
            "local".into(),
            "echo".into(),
            String::new(),
        ));
        self.kernel
            .mount_plugin(plugin, Some(json!({ "auto_sync_catalog": false })), None)
            .await
            .unwrap();
    }

    fn consumer_host(&self) -> ScopedHostApi {
        self.consumer_api.lock().unwrap().clone().unwrap()
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        self.call_as(method, path, body, PrincipalContext::local_desktop())
            .await
    }

    async fn call_as(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        principal: PrincipalContext,
    ) -> (u16, Value) {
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
            principal,
            trace_id: "realtime-test".to_string(),
        };
        let resp = (matched.handler)(req).await;
        let parsed = serde_json::from_slice(resp.body_bytes()).unwrap_or(Value::Null);
        (resp.status, parsed)
    }
}

#[tokio::test]
async fn realtime_slot_binds_independently_of_primary_chat_model() {
    let h = TestHarness::new("desktop").await;
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.google.api_key",
        "AIza-test-gemini-secret-1234",
    );
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.anthropic.api_key",
        "sk-ant-test-chat-secret-5678",
    );

    // 1. Configure Anthropic as primary chat model.
    let (status, _) = h
        .call(
            "POST",
            "/configure",
            Some(json!({
                "provider_id": "anthropic",
                "model": "claude-sonnet-4-6",
                "activate": true
            })),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        h.kernel.active_model_metadata().unwrap().provider,
        "anthropic"
    );
    assert!(h.kernel.active_realtime_model_metadata().is_none());

    // 2. Bind Gemini Live in the independent optional Realtime slot.
    let (rt_status, rt_body) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "gemini",
                "model": "gemini-2.5-flash-native-audio-preview"
            })),
        )
        .await;
    assert_eq!(rt_status, 200, "unexpected body: {rt_body}");
    let dto: RealtimeModelStatusDto = serde_json::from_value(rt_body).unwrap();
    assert!(dto.configured);
    assert!(dto.bound);
    assert_eq!(dto.provider.as_deref(), Some("google"));
    assert_eq!(
        dto.model.as_deref(),
        Some("gemini-2.5-flash-native-audio-preview")
    );
    assert!(dto.key_available);
    assert_eq!(dto.key_source, "vault");

    // 3. Consumer with `llm:realtime` reads BoundRealtimeBrokerHandle cleanly.
    let (meta, handle) = h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .expect("realtime model handle must be bound");
    assert_eq!(meta.provider, "google");
    assert_eq!(meta.model, "gemini-2.5-flash-native-audio-preview");
    assert_eq!(handle.0.provider(), "gemini");
    assert_eq!(handle.0.model(), "gemini-2.5-flash-native-audio-preview");

    // 4. Primary chat model stays Anthropic; switching primary chat to local echo does NOT clobber Realtime!
    assert_eq!(
        h.kernel.active_model_metadata().unwrap().provider,
        "anthropic"
    );
    let (switch_status, _) = h
        .call(
            "POST",
            "/configure",
            Some(json!({
                "provider_id": "local",
                "model": "echo",
                "activate": true
            })),
        )
        .await;
    assert_eq!(switch_status, 200);
    assert_eq!(h.kernel.active_model_metadata().unwrap().provider, "local");
    assert!(h.kernel.active_model_handle::<BoundModelHandle>().is_some());

    let (meta_after_chat_switch, _) = h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .expect("switching primary chat model must never clobber Realtime slot");
    assert_eq!(meta_after_chat_switch.provider, "google");
    assert_eq!(
        meta_after_chat_switch.model,
        "gemini-2.5-flash-native-audio-preview"
    );

    // 5. Clearing Realtime slot does NOT affect primary chat model.
    let (clear_status, _) = h
        .call("POST", "/realtime", Some(json!({ "clear": true })))
        .await;
    assert_eq!(clear_status, 200);
    assert!(h.kernel.active_realtime_model_metadata().is_none());
    assert_eq!(h.kernel.active_model_metadata().unwrap().provider, "local");
}

#[tokio::test]
async fn reconfiguring_or_clearing_realtime_slot_emits_llm_realtime_rebound() {
    let h = TestHarness::new("desktop").await;
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.google.api_key",
        "AIza-rebound-gemini-key",
    );
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        "sk-proj-rebound-openai-key",
    );

    // 1. Bind Gemini Live -> emits llm.realtime.rebound (bound = true).
    let (s1, _) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({ "provider": "google", "model": "gemini-live-1" })),
        )
        .await;
    assert_eq!(s1, 200);

    // 2. Reconfigure to OpenAI Realtime -> emits llm.realtime.rebound (bound = true, provider = openai).
    let (s2, _) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({ "provider": "openai", "model": "gpt-realtime" })),
        )
        .await;
    assert_eq!(s2, 200);

    // 3. Clear Realtime slot -> unbinds host handle and emits llm.realtime.rebound (bound = false).
    let (s3, cleared_body) = h
        .call("POST", "/realtime", Some(json!({ "clear": true })))
        .await;
    assert_eq!(s3, 200);
    let cleared: RealtimeModelStatusDto = serde_json::from_value(cleared_body).unwrap();
    assert!(!cleared.configured);
    assert!(!cleared.bound);
    assert!(cleared.provider.is_none());
    assert!(h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .is_none());

    let events = h.rebound_events.lock().unwrap().clone();
    assert_eq!(events.len(), 3, "expected 3 llm.realtime.rebound events");
    assert_eq!(events[0].topic, TOPIC_LLM_REALTIME_REBOUND);
    assert_eq!(events[0].payload["bound"], json!(true));
    assert_eq!(events[0].payload["provider"], json!("google"));
    assert_eq!(events[0].payload["model"], json!("gemini-live-1"));

    assert_eq!(events[1].payload["bound"], json!(true));
    assert_eq!(events[1].payload["provider"], json!("openai"));
    assert_eq!(events[1].payload["model"], json!("gpt-realtime"));

    assert_eq!(events[2].payload["bound"], json!(false));
    assert!(events[2].payload["provider"].is_null());
    assert!(events[2].payload["model"].is_null());
}

#[tokio::test]
async fn realtime_status_and_errors_never_expose_vault_api_keys() {
    let h = TestHarness::new("desktop").await;
    let gemini_secret = "AIzaSy-ULTRA-SECRET-GEMINI-KEY-99999";
    let openai_secret = "sk-proj-ULTRA-SECRET-OPENAI-KEY-88888";
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.google.api_key",
        gemini_secret,
    );
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        openai_secret,
    );

    let assert_no_secret = |surface: &str, text: &str| {
        assert!(
            !text.contains(gemini_secret) && !text.contains(openai_secret),
            "secret leaked in {surface}: {text}"
        );
    };

    // 1. GET /realtime before configuring.
    let (get_s1, get_b1) = h.call("GET", "/realtime", None).await;
    assert_eq!(get_s1, 200);
    assert_no_secret("GET /realtime (unbound)", &get_b1.to_string());

    // 2. POST /realtime configure.
    let (post_s, post_b) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({ "provider": "openai", "model": "gpt-realtime" })),
        )
        .await;
    assert_eq!(post_s, 200);
    assert_no_secret("POST /realtime", &post_b.to_string());

    // 3. GET /realtime while bound.
    let (get_s2, get_b2) = h.call("GET", "/realtime", None).await;
    assert_eq!(get_s2, 200);
    assert_no_secret("GET /realtime (bound)", &get_b2.to_string());

    // 4. Persisted KV record & HostRealtimeModelMetadata & BoundRealtimeBrokerHandle Debug.
    let kv_val = h
        .storage
        .get_value("default", LLM_PLUGIN_ID, "realtime_binding")
        .await
        .unwrap();
    if let Some(v) = kv_val {
        assert_no_secret("KV realtime_binding", &v.to_string());
    }
    let (meta, handle) = h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .unwrap();
    assert_no_secret("HostRealtimeModelMetadata", &format!("{meta:?}"));
    assert_no_secret("BoundRealtimeBrokerHandle", &format!("{handle:?}"));

    // 5. Event bus payloads.
    for ev in h.rebound_events.lock().unwrap().iter() {
        assert_no_secret("llm.realtime.rebound payload", &ev.payload.to_string());
    }

    // 6. Error responses (bad URL containing a fake secret, missing key, unsupported provider).
    let injected_url_secret = "sk-injected-url-secret-77777";
    let (err_s, err_b) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "openai",
                "model": "gpt-realtime",
                "base_url": format!("{injected_url_secret}:443/ws")
            })),
        )
        .await;
    assert_eq!(err_s, 400);
    let err_str = err_b.to_string();
    assert_no_secret("POST /realtime invalid URL error", &err_str);
    assert!(
        !err_str.contains(injected_url_secret),
        "injected URL secret echoed in error: {err_str}"
    );
}

#[tokio::test]
async fn invalid_or_disallowed_custom_wss_base_url_is_rejected() {
    // Cloud profile disallows loopback too (strict fail-closed).
    let cloud = TestHarness::new("cloud").await;
    cloud.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        "sk-cloud-openai-key",
    );

    let mut superadmin = PrincipalContext::system();
    superadmin.role = "owner".into();

    for bad_url in [
        "https://api.openai.com/v1/realtime",
        "http://api.openai.com/v1/realtime",
        "ws://api.openai.com/v1/realtime",
        "ws://127.0.0.1:8080/v1/realtime",
        "wss://127.0.0.1:8080/v1/realtime",
        "wss://10.0.0.5/v1/realtime",
        "wss://169.254.169.254/latest/meta-data",
        "wss://user:pass@api.openai.com/v1/realtime",
        "wss://api.openai.com/v1/realtime#frag",
        "data:text/plain,sk-secret",
        "not-a-url",
    ] {
        let (status, body) = cloud
            .call_as(
                "POST",
                "/realtime",
                Some(json!({
                    "provider": "openai",
                    "model": "gpt-realtime",
                    "base_url": bad_url
                })),
                superadmin.clone(),
            )
            .await;
        assert_eq!(
            status, 400,
            "expected 400 rejecting disallowed custom base_url '{bad_url}', got {status}: {body}"
        );
        assert!(
            cloud.kernel.active_realtime_model_metadata().is_none(),
            "disallowed base_url '{bad_url}' must not bind realtime model"
        );
    }

    // Valid wss:// custom endpoint succeeds on Cloud superadmin.
    let (ok_status, ok_body) = cloud
        .call_as(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "openai",
                "model": "gpt-realtime",
                "base_url": "wss://gateway.example.com/v1/realtime"
            })),
            superadmin,
        )
        .await;
    assert_eq!(ok_status, 200, "valid wss:// must succeed: {ok_body}");
    let dto: RealtimeModelStatusDto = serde_json::from_value(ok_body).unwrap();
    assert_eq!(
        dto.base_url.as_deref(),
        Some("wss://gateway.example.com/v1/realtime")
    );
    assert_eq!(
        cloud
            .kernel
            .active_realtime_model_metadata()
            .unwrap()
            .base_url
            .as_deref(),
        Some("wss://gateway.example.com/v1/realtime")
    );
}

#[tokio::test]
async fn realtime_startup_hydrates_persisted_config_and_reacts_to_vault_key_changes() {
    let h = TestHarness::new("desktop").await;
    // Verify legacy/alias `provider.gemini.api_key` vault slot is also resolved cleanly.
    h.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.gemini.api_key",
        "AIza-alias-vault-key",
    );

    let (s, _) = h
        .call(
            "POST",
            "/realtime",
            Some(json!({ "provider": "gemini", "model": "gemini-live-restart" })),
        )
        .await;
    assert_eq!(s, 200);
    h.rebound_events.lock().unwrap().clear();

    // Unload and remount llm-router against the same KV + Vault -> startup hydration re-binds!
    h.kernel.unload_plugin(LLM_PLUGIN_ID, false).await.unwrap();
    assert!(h.kernel.active_realtime_model_metadata().is_none());
    h.mount_llm_router().await;

    let (meta, handle) = h
        .consumer_host()
        .realtime_model_handle::<BoundRealtimeBrokerHandle>()
        .unwrap()
        .expect("startup hydration must re-bind persisted realtime model");
    assert_eq!(meta.provider, "google");
    assert_eq!(meta.model, "gemini-live-restart");
    assert_eq!(handle.0.provider(), "gemini");

    let boot_events = h.rebound_events.lock().unwrap().clone();
    assert_eq!(boot_events.len(), 1);
    assert_eq!(boot_events[0].payload["bound"], json!(true));
    assert_eq!(
        boot_events[0].payload["model"],
        json!("gemini-live-restart")
    );
    h.rebound_events.lock().unwrap().clear();

    // Deleting the Google key unbinds the realtime handle and emits unbound event.
    let (del_status, _) = h.call("DELETE", "/providers/google/key", None).await;
    assert_eq!(del_status, 200);
    assert!(h.kernel.active_realtime_model_metadata().is_none());
    let (_, status_after_del) = h.call("GET", "/realtime", None).await;
    let dto: RealtimeModelStatusDto = serde_json::from_value(status_after_del).unwrap();
    assert!(dto.configured);
    assert!(!dto.bound);
    assert!(!dto.key_available);
    assert_eq!(dto.key_source, "none");

    let del_events = h.rebound_events.lock().unwrap().clone();
    assert_eq!(del_events.len(), 1);
    assert_eq!(del_events[0].payload["bound"], json!(false));
    h.rebound_events.lock().unwrap().clear();

    // Saving a fresh Google key via POST /configure (activate: false) re-binds automatically!
    let (save_status, _) = h
        .call(
            "POST",
            "/configure",
            Some(json!({
                "provider_id": "google",
                "api_key": "AIza-fresh-restored-key",
                "activate": false
            })),
        )
        .await;
    assert_eq!(save_status, 200);
    let restored = h
        .kernel
        .active_realtime_model_metadata()
        .expect("saving vault key must re-bind persisted realtime model");
    assert_eq!(restored.provider, "google");
    assert_eq!(restored.model, "gemini-live-restart");
    let restore_events = h.rebound_events.lock().unwrap().clone();
    assert_eq!(restore_events.len(), 1);
    assert_eq!(restore_events[0].payload["bound"], json!(true));
}

#[tokio::test]
async fn realtime_rejects_missing_vault_key_unsupported_provider_and_cloud_non_superadmin() {
    let desktop = TestHarness::new("desktop").await;

    // Missing vault key -> 400.
    let (s_missing, b_missing) = desktop
        .call("POST", "/realtime", Some(json!({ "provider": "openai" })))
        .await;
    assert_eq!(s_missing, 400, "expected 400 for missing key: {b_missing}");

    // Unsupported provider -> 400.
    let (s_unsup, _) = desktop
        .call(
            "POST",
            "/realtime",
            Some(json!({ "provider": "anthropic" })),
        )
        .await;
    assert_eq!(s_unsup, 400);

    // Desktop allows loopback ws://127.0.0.1 for local relays, still blocks non-loopback ws:// & private IPs.
    desktop.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        "sk-desk",
    );
    let (s_priv, _) = desktop
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "openai",
                "base_url": "wss://10.0.0.1/v1/realtime"
            })),
        )
        .await;
    assert_eq!(s_priv, 400);
    let (s_plain_remote, _) = desktop
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "openai",
                "base_url": "ws://api.openai.com/v1/realtime"
            })),
        )
        .await;
    assert_eq!(s_plain_remote, 400);
    let (s_loop, _) = desktop
        .call(
            "POST",
            "/realtime",
            Some(json!({
                "provider": "openai",
                "base_url": "ws://127.0.0.1:9001/v1/realtime"
            })),
        )
        .await;
    assert_eq!(s_loop, 200);

    // Cloud non-superadmin receives 403 on POST /realtime and can_configure=false on GET /realtime.
    let cloud = TestHarness::new("cloud").await;
    cloud.secrets.seed(
        "default",
        LLM_PLUGIN_ID,
        "provider.openai.api_key",
        "sk-cld",
    );
    let mut tenant_owner = PrincipalContext::anonymous("tenant-a");
    tenant_owner.auth_method = "jwt".into();
    tenant_owner.role = "owner".into();
    let (s_get, b_get) = cloud
        .call_as("GET", "/realtime", None, tenant_owner.clone())
        .await;
    assert_eq!(s_get, 200);
    assert_eq!(b_get["can_configure"], json!(false));

    let (s_post, _) = cloud
        .call_as(
            "POST",
            "/realtime",
            Some(json!({ "provider": "openai" })),
            tenant_owner,
        )
        .await;
    assert_eq!(s_post, 403);
}
