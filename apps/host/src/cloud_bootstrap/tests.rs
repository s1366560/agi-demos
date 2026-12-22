//! Unit tests for `cloud_bootstrap`: CubeSandbox env seeding, vault sync policy,
//! Decision 2A shutdown drain configuration, and `AGISTACK_SKIP_AUTO_MIGRATE`.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use agistack_runtime::{
    HostKernel, PluginManifestV2, PluginRuntimeKind, RuntimeResult, ScopedSecretPort,
};
use async_trait::async_trait;
use serde_json::json;

use super::*;

#[derive(Default)]
struct InMemorySecretPort {
    records: RwLock<BTreeMap<(String, String, String), String>>,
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
            .records
            .read()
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
        self.records.write().unwrap().insert(
            (tenant_id.into(), plugin_id.into(), key.into()),
            value.into(),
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
            .records
            .write()
            .unwrap()
            .remove(&(tenant_id.into(), plugin_id.into(), key.into()))
            .is_some())
    }
}

#[test]
fn cubesandbox_env_seeding_disables_docker_fallback_when_requested() {
    let env = CubeSandboxEnvConfig {
        active_provider: Some("cubesandbox".into()),
        fallback_enabled: Some(false),
        cubesandbox_api_url: Some("http://cubesandbox.sandbox.svc:3000".into()),
        cubesandbox_domain: Some("sandbox.internal".into()),
        cubesandbox_template_id: Some("agistack-py312".into()),
        cubesandbox_proxy_node_ip: Some("10.0.0.15".into()),
        cubesandbox_proxy_port: Some(8080),
        cubesandbox_api_key: Some("super-secret-cube-key".into()),
        sync_secrets: false,
    };
    let overlay = build_cubesandbox_settings_overlay(&env)
        .expect("non-empty cubesandbox env must produce settings overlay");
    assert_eq!(overlay["active_provider"], "cubesandbox");
    assert_eq!(overlay["fallback_enabled"], false);
    assert_eq!(
        overlay["cubesandbox_api_url"],
        "http://cubesandbox.sandbox.svc:3000"
    );
    assert_eq!(overlay["cubesandbox_domain"], "sandbox.internal");
    assert_eq!(overlay["cubesandbox_template_id"], "agistack-py312");
    assert_eq!(overlay["cubesandbox_proxy_node_ip"], "10.0.0.15");
    assert_eq!(overlay["cubesandbox_proxy_port"], 8080);
    // Secret API key MUST NEVER appear in non-secret settings overlay.
    assert!(overlay.get("cubesandbox_api_key").is_none());

    // Empty env yields None.
    assert!(build_cubesandbox_settings_overlay(&CubeSandboxEnvConfig::default()).is_none());
}

#[tokio::test]
async fn cubesandbox_env_seeding_populates_kernel_defaults_and_respects_sync_secrets() {
    let kernel = HostKernel::new("cloud");
    let secrets = Arc::new(InMemorySecretPort::default());
    kernel.attach_secret_port(secrets);

    let initial_env = CubeSandboxEnvConfig {
        active_provider: Some("cubesandbox".into()),
        fallback_enabled: Some(false),
        cubesandbox_api_url: Some("http://cube.svc:3000".into()),
        cubesandbox_api_key: Some("first-secret".into()),
        sync_secrets: false,
        ..Default::default()
    };
    apply_cubesandbox_env_seeding(&kernel, &initial_env).await;

    let mut manifest = PluginManifestV2::new(
        CLOUD_SANDBOX_PLUGIN_ID,
        "Cloud Sandbox",
        "0.2.3",
        PluginRuntimeKind::NativeModule,
    );
    manifest.settings.defaults = json!({
        "active_provider": "cubesandbox",
        "fallback_enabled": true,
        "cubesandbox_api_url": "http://127.0.0.1:3000",
        "docker_image": "agistack/execd:latest"
    });
    let effective = kernel.effective_settings(&manifest);
    assert_eq!(effective.defaults["fallback_enabled"], false);
    assert_eq!(
        effective.defaults["cubesandbox_api_url"],
        "http://cube.svc:3000"
    );
    assert_eq!(effective.defaults["docker_image"], "agistack/execd:latest");

    assert_eq!(
        kernel
            .get_plugin_secret(
                "default",
                CLOUD_SANDBOX_PLUGIN_ID,
                SECRET_CUBESANDBOX_API_KEY
            )
            .await
            .unwrap()
            .as_deref(),
        Some("first-secret")
    );

    // Seed-if-absent preserves existing vault secret when sync_secrets == false.
    let second_env = CubeSandboxEnvConfig {
        cubesandbox_api_key: Some("rotated-secret".into()),
        sync_secrets: false,
        ..Default::default()
    };
    apply_cubesandbox_env_seeding(&kernel, &second_env).await;
    assert_eq!(
        kernel
            .get_plugin_secret(
                "default",
                CLOUD_SANDBOX_PLUGIN_ID,
                SECRET_CUBESANDBOX_API_KEY
            )
            .await
            .unwrap()
            .as_deref(),
        Some("first-secret")
    );

    // Explicit AGISTACK_SANDBOX_SYNC_SECRETS=1 overwrites the vault secret.
    let sync_env = CubeSandboxEnvConfig {
        cubesandbox_api_key: Some("rotated-secret".into()),
        sync_secrets: true,
        ..Default::default()
    };
    apply_cubesandbox_env_seeding(&kernel, &sync_env).await;
    assert_eq!(
        kernel
            .get_plugin_secret(
                "default",
                CLOUD_SANDBOX_PLUGIN_ID,
                SECRET_CUBESANDBOX_API_KEY
            )
            .await
            .unwrap()
            .as_deref(),
        Some("rotated-secret")
    );
}

#[test]
fn shutdown_drain_config_defaults_and_env_overrides() {
    let public: SocketAddr = "0.0.0.0:8000".parse().unwrap();
    let loopback: SocketAddr = "127.0.0.1:8000".parse().unwrap();

    let cloud_pub = resolve_shutdown_drain_config(HostProfile::Cloud, public, false, None, None);
    assert_eq!(cloud_pub.pre_drain_secs, 5);
    assert_eq!(cloud_pub.drain_cap_secs, 30);

    let cloud_local =
        resolve_shutdown_drain_config(HostProfile::Cloud, loopback, false, None, None);
    assert_eq!(cloud_local.pre_drain_secs, 0);
    assert_eq!(cloud_local.drain_cap_secs, 30);

    let desktop = resolve_shutdown_drain_config(HostProfile::Desktop, loopback, true, None, None);
    assert_eq!(desktop.pre_drain_secs, 0);
    assert_eq!(desktop.drain_cap_secs, 3);

    let custom =
        resolve_shutdown_drain_config(HostProfile::Cloud, public, false, Some("12"), Some("45"));
    assert_eq!(custom.pre_drain_secs, 12);
    assert_eq!(custom.drain_cap_secs, 45);
}

#[test]
fn skip_auto_migrate_parses_truthy_and_falsy_values() {
    assert!(!should_skip_auto_migrate(None));
    assert!(!should_skip_auto_migrate(Some("0")));
    assert!(!should_skip_auto_migrate(Some("false")));
    assert!(should_skip_auto_migrate(Some("1")));
    assert!(should_skip_auto_migrate(Some("true")));
    assert!(should_skip_auto_migrate(Some("YES")));
}

#[tokio::test]
async fn decoupled_pre_drain_marks_draining_before_cancelling_shutdown() {
    let dir = std::env::temp_dir().join(format!("agistack-drain-test-{}", uuid::Uuid::new_v4()));
    let kernel = HostKernel::new("cloud");
    let ptc = Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new());
    let pm = agistack_plugins::PluginManager::new("cloud", &dir, kernel.clone(), ptc);
    let identity = Arc::new(agistack_vault_auth::TenantUserStore::open_in_memory().unwrap());
    let shutdown = ShutdownSignal::new();
    let state = ApiState::new("cloud", kernel, pm, identity).with_shutdown_token(shutdown.clone());

    let trigger = Arc::new(tokio::sync::Notify::new());
    let trigger_wait = Arc::clone(&trigger);
    let drain_task = tokio::spawn(run_decoupled_drain(
        async move { trigger_wait.notified().await },
        state.clone(),
        shutdown.clone(),
        Duration::from_millis(120),
    ));

    tokio::task::yield_now().await;
    assert!(!state.is_draining());
    assert!(!shutdown.is_cancelled());

    trigger.notify_one();
    tokio::time::sleep(Duration::from_millis(30)).await;
    // During pre-drain window: /ready is already draining (503), while listeners stay open.
    assert!(state.is_draining());
    assert!(!shutdown.is_cancelled());

    drain_task.await.unwrap();
    assert!(state.is_draining());
    assert!(shutdown.is_cancelled());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cubesandbox_env_config_debug_redacts_api_key() {
    let secret = "cs_live_super_secret_key_987654321";
    let with_key = CubeSandboxEnvConfig {
        active_provider: Some("cubesandbox".into()),
        cubesandbox_api_url: Some("https://cube.internal:3000".into()),
        cubesandbox_api_key: Some(secret.into()),
        sync_secrets: true,
        ..Default::default()
    };
    let rendered = format!("{with_key:?}");
    assert!(
        !rendered.contains(secret),
        "Debug output must never leak cubesandbox_api_key: {rendered}"
    );
    assert!(
        rendered.contains("[REDACTED]"),
        "Debug output must indicate redaction: {rendered}"
    );
    assert!(rendered.contains("https://cube.internal:3000"));

    let without_key = CubeSandboxEnvConfig::default();
    let rendered_none = format!("{without_key:?}");
    assert!(
        rendered_none.contains("cubesandbox_api_key: None"),
        "Debug output should show None when key absent: {rendered_none}"
    );
}
