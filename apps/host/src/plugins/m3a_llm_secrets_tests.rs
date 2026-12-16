//! M3a Iteration 2 regression tests for `agistack.llm-router`:
//! 1. Collision-free `provider_secret_key` sanitization accepted by `ApplicationCredentialVault`.
//! 2. Crash-safe canonical-first legacy key migration, legacy key deletion, zero resurrection
//!    after `DELETE /providers/{id}/key` + restart, and boot `resolve_provider_api_key` scoped read.
//! 3. Fail-closed HTTP 403 mapping on revoked `"secret:self"` for BOTH `POST /configure` and
//!    `DELETE /providers/{id}/key` (without deleting the key or falsely returning 200).
//! 4. Monotonic `rebind_gen` / `committed_gen` guard settling rapid settings updates cleanly
//!    and `on_dispose_sync` preventing post-unload rebinds.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use agistack_llm::ModelsDevRegistry;
use agistack_runtime::PluginFactory;
use agistack_runtime::{HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};

use super::migrate_legacy_provider_keys_to_plugin_secrets;
use crate::adapters::VaultScopedSecretAdapter;
use agistack_llm_router::llm_secrets::resolve_provider_api_key_via_host;
use agistack_llm_router::llm_secrets::{provider_secret_key, LLM_SECRET_TENANT};
use agistack_llm_router::{LlmRouterFactory, LLM_PLUGIN_ID};

async fn call_llm_route(
    kernel: &HostKernel,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(LLM_PLUGIN_ID, method, path)
        .expect("llm-router route must be registered");
    let req = PluginHttpRequest {
        plugin_id: LLM_PLUGIN_ID.into(),
        method: method.into(),
        relative_path: path.into(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal: PrincipalContext::local_desktop(),
        trace_id: "test-trace".into(),
    };
    let resp = (matched.handler)(req).await;
    let parsed = serde_json::from_slice::<Value>(resp.body_bytes()).unwrap_or(Value::Null);
    (resp.status, parsed)
}

#[test]
fn provider_secret_key_sanitizes_injectively_and_vault_accepts_every_key() {
    let dir = tempfile::tempdir().unwrap();
    let vault = ApplicationCredentialVault::open(dir.path()).unwrap();

    assert_eq!(provider_secret_key("openai"), "provider.openai.api_key");
    assert_eq!(provider_secret_key("gemini"), "provider.google.api_key");
    assert_eq!(
        provider_secret_key("fireworks-ai"),
        "provider.fireworks-ai.api_key"
    );
    assert_eq!(
        provider_secret_key("openai_responses"),
        "provider.openai_responses.api_key"
    );
    assert_eq!(provider_secret_key(""), "provider.~empty.api_key");
    assert_eq!(provider_secret_key("   "), "provider.~empty.api_key");

    let tricky = [
        "custom:ns",
        "custom/ns",
        "custom..ns",
        "custom~3ans",
        "custom\x01ctrl",
        "my provider",
    ];
    let mut keys = Vec::new();
    for raw in tricky {
        let k = provider_secret_key(raw);
        assert!(!k.contains(':'), "colon leaked in {k}");
        assert!(!k.contains('/'), "slash leaked in {k}");
        assert!(!k.contains(".."), "dotdot leaked in {k}");
        assert!(
            !k.bytes()
                .any(|b| b.is_ascii_control() || b.is_ascii_whitespace()),
            "control/ws leaked in {k}"
        );
        vault
            .put_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, &k, &format!("sec-{raw}"))
            .unwrap();
        assert_eq!(
            vault
                .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, &k)
                .unwrap()
                .as_deref(),
            Some(format!("sec-{raw}").as_str())
        );
        keys.push(k);
    }
    // Verify injectivity: every tricky input produced a distinct key!
    let unique: std::collections::BTreeSet<&String> = keys.iter().collect();
    assert_eq!(unique.len(), keys.len());
}

#[tokio::test]
async fn legacy_migration_canonical_first_deletes_legacy_prevents_resurrection_and_boot_reads_scoped(
) {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());

    // Seed BOTH canonical and alias legacy keys to verify canonical-first precedence.
    vault
        .put("provider:gemini:api_key", "sk-alias-gemini")
        .unwrap();
    vault
        .put("provider:google:api_key", "sk-canonical-google")
        .unwrap();
    vault
        .put("provider:openai:api_key", "sk-legacy-openai")
        .unwrap();

    // Boot #1 migration moves legacy keys into scoped namespace and deletes legacy keys.
    migrate_legacy_provider_keys_to_plugin_secrets(Some(&vault));
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.google.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-canonical-google")
    );
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.openai.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-legacy-openai")
    );
    assert_eq!(vault.get("provider:gemini:api_key").unwrap(), None);
    assert_eq!(vault.get("provider:google:api_key").unwrap(), None);
    assert_eq!(vault.get("provider:openai:api_key").unwrap(), None);

    // Bootloader `resolve_provider_api_key` reads strictly from scoped vault keys.
    let catalog = ModelsDevRegistry::builtin_only().snapshot();
    let resolved = resolve_provider_api_key_via_host(
        &crate::adapters::BootProviderKeys(Some(&vault)),
        "openai",
        &catalog,
    )
    .await
    .unwrap();
    assert_eq!(resolved.0, "sk-legacy-openai");
    assert_eq!(resolved.1, "vault");

    // Mount llm-router and delete the migrated openai key via DELETE /providers/openai/key.
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));
    let factory = LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::builtin_only()),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    );
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    let (st, del_body) = call_llm_route(&kernel, "DELETE", "/providers/openai/key", None).await;
    assert_eq!((st, del_body["removed"].as_bool()), (200, Some(true)));
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.openai.api_key")
            .unwrap(),
        None
    );

    // Boot #2 restart simulation: re-running migration MUST NOT resurrect the deleted key!
    migrate_legacy_provider_keys_to_plugin_secrets(Some(&vault));
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.openai.api_key")
            .unwrap(),
        None
    );
    let (_, status) = call_llm_route(&kernel, "GET", "/status", None).await;
    let configured = status["configured_providers"].as_array().unwrap();
    assert!(
        !configured.iter().any(|v| v == "openai"),
        "deleted openai key must never resurrect on restart: {status}"
    );

    // Also verify already-migrated scoped key + stale legacy key cleans up legacy key idempotently.
    vault
        .put("provider:google:api_key", "sk-stale-old-google")
        .unwrap();
    migrate_legacy_provider_keys_to_plugin_secrets(Some(&vault));
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.google.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-canonical-google")
    );
    assert_eq!(vault.get("provider:google:api_key").unwrap(), None);

    kernel.dispose().await;
}

#[tokio::test]
async fn boot_does_not_forward_provider_keys_to_unbound_addresses() {
    const URL: &str = "https://custom.example/v1";
    // Run each environment in a private process. Other tests read these
    // variables concurrently and must never observe the fixture values.
    let Ok(mode) = std::env::var("AGISTACK_BOOT_KEY_TEST") else {
        for mode in ["legacy", "unbound", "fallback", "paired"] {
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact","plugins::m3a_llm_secrets_tests::boot_does_not_forward_provider_keys_to_unbound_addresses"])
                .env("AGISTACK_BOOT_KEY_TEST",mode)
                .env_remove("OPENAI_API_KEY")
                .env_remove("LLM_BASE_URL")
                .env_remove("LLM_PROVIDER")
                .env_remove("LLM_MODEL");
            if mode != "legacy" {
                cmd.env("LLM_BASE_URL", URL).env(
                    "LLM_PROVIDER",
                    if mode == "fallback" {
                        "unknown"
                    } else {
                        "openai"
                    },
                );
            }
            if mode == "paired" {
                cmd.env("OPENAI_API_KEY", "explicit-env");
            }
            assert!(cmd.output().unwrap().status.success(), "failed mode {mode}");
        }
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let vault = ApplicationCredentialVault::open(dir.path()).unwrap();
    vault
        .put_scoped(
            LLM_SECRET_TENANT,
            LLM_PLUGIN_ID,
            "provider.openai.api_key",
            "standard-key",
        )
        .unwrap();
    let legacy = json!({"provider":"openai","model":"gpt-4o","base_url":URL});
    let chosen = agistack_llm_router::bootstrap::select_initial_model(
        (mode == "legacy").then_some(&legacy),
        &crate::adapters::BootProviderKeys(Some(&vault)),
        None,
        &ModelsDevRegistry::builtin_only().snapshot(),
        false,
    )
    .await;
    if mode == "paired" {
        assert_eq!(chosen.provider, "openai");
        assert_eq!(chosen.base_url, URL);
    } else {
        assert!(chosen.base_url.is_empty());
    }
}

#[tokio::test]
async fn saved_secret_pins_its_address_when_factory_defaults_change_after_restart() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    let original = "https://original.example";
    for base in [original, "https://changed.example"] {
        let kernel = HostKernel::new("desktop");
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault.clone())));
        let pm = agistack_plugins::PluginManager::new(
            "desktop",
            dir.path(),
            kernel.clone(),
            Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()),
        );
        pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
            Arc::new(ModelsDevRegistry::builtin_only()),
            None,
            "openai".into(),
            "gpt-4o".into(),
            base.into(),
        )));
        let mut config = pm.get_plugin_config(LLM_PLUGIN_ID).await.unwrap();
        if base == original {
            config["api_key"] = json!("saved-key");
            pm.update_plugin_config(LLM_PLUGIN_ID, config)
                .await
                .unwrap();
        } else {
            assert_eq!(config["api_key"], "[REDACTED]");
            assert_eq!(config["base_url"], original);
        }
        kernel.dispose().await;
    }
}

#[tokio::test]
async fn generic_settings_cannot_move_a_preserved_key_to_another_provider_or_endpoint() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault.clone())));
    let pm = agistack_plugins::PluginManager::new(
        "desktop",
        dir.path(),
        kernel.clone(),
        Arc::new(agistack_ptc_wasm::WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(Arc::new(LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::builtin_only()),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    )));
    let original = json!({"provider":"openai","base_url":"https://first.example","api_key":"saved-key","auto_sync_catalog":false});
    let mut saved = pm
        .update_plugin_config(LLM_PLUGIN_ID, original)
        .await
        .unwrap()
        .config;
    assert_eq!(saved["api_key"], "[REDACTED]");
    let mut changed = saved.clone();
    changed["base_url"] = json!("https://other.example");
    for mounted in [false, true] {
        if mounted {
            pm.bootstrap_all(&[LLM_PLUGIN_ID.into()]).await;
        }
        let revision = pm.patch_revision().unwrap();
        for (key, value) in [
            ("provider", "deepseek"),
            ("base_url", "https://other.example"),
        ] {
            let mut edit = saved.clone();
            edit[key] = json!(value);
            for omit in [false, true] {
                if omit {
                    edit.as_object_mut().unwrap().remove("api_key");
                }
                assert!(pm
                    .update_plugin_config(LLM_PLUGIN_ID, edit.clone())
                    .await
                    .is_err());
            }
        }
        assert_eq!(pm.patch_revision().unwrap(), revision);
        saved["model"] = json!("gpt-4o");
        pm.update_plugin_config(LLM_PLUGIN_ID, saved.clone())
            .await
            .unwrap();
    }
    // A transient binding replaced the live address and cleared the live key,
    // but the older encrypted profile value still belongs to the first URL.
    let (status, _) = call_llm_route(&kernel, "POST","/configure", Some(json!({
        "provider_id":"openai","base_url":"https://other.example","activate":true,"api_key":"new-key"
    }))).await;
    assert_eq!(status, 200);
    assert!(pm
        .update_plugin_config(LLM_PLUGIN_ID, changed.clone())
        .await
        .is_err());
    changed["api_key"] = json!("");
    pm.update_plugin_config(LLM_PLUGIN_ID, changed)
        .await
        .unwrap();
    assert_eq!(
        vault
            .get_scoped("default", LLM_PLUGIN_ID, "__host_cfg__.api_key")
            .unwrap(),
        None
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn revoked_secret_self_returns_403_on_configure_and_delete_without_mutating_vault() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));

    let factory = LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::builtin_only()),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    );
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    // Persist an initial key while secret:self is granted.
    let (st, body) = call_llm_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "provider_id": "openai",
            "api_key": "sk-initial-key",
            "activate": false
        })),
    )
    .await;
    assert_eq!((st, body["key_saved"].as_bool()), (200, Some(true)));

    // Revoke secret:self capability from agistack.llm-router.
    let full_grants = factory.manifest().permissions.required;
    let reduced: Vec<String> = full_grants
        .iter()
        .filter(|p| p.as_str() != "secret:self")
        .cloned()
        .collect();
    kernel
        .permissions()
        .set_plugin_grants(LLM_PLUGIN_ID, reduced);

    // POST /configure attempting to persist a new key MUST return HTTP 403.
    let (cfg_st, cfg_err) = call_llm_route(
        &kernel,
        "POST",
        "/configure",
        Some(json!({
            "provider_id": "openai",
            "api_key": "sk-new-blocked",
            "activate": false
        })),
    )
    .await;
    assert_eq!(
        cfg_st, 403,
        "expected 403 on revoked secret:self: {cfg_err}"
    );

    // DELETE /providers/openai/key MUST return HTTP 403 and NOT delete the key!
    let (del_st, del_err) = call_llm_route(&kernel, "DELETE", "/providers/openai/key", None).await;
    assert_eq!(
        del_st, 403,
        "expected 403 on revoked secret:self: {del_err}"
    );
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.openai.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-initial-key")
    );

    // Re-grant secret:self -> DELETE succeeds with 200 and removes the key.
    kernel
        .permissions()
        .set_plugin_grants(LLM_PLUGIN_ID, full_grants);
    let (del_ok_st, del_ok) =
        call_llm_route(&kernel, "DELETE", "/providers/openai/key", None).await;
    assert_eq!((del_ok_st, del_ok["removed"].as_bool()), (200, Some(true)));
    assert_eq!(
        vault
            .get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, "provider.openai.api_key")
            .unwrap(),
        None
    );

    kernel.dispose().await;
}

#[tokio::test]
async fn rapid_settings_rebind_generation_guard_settles_to_latest_update_and_respects_dispose() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(Arc::clone(&vault))));

    let factory = LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::builtin_only()),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    );
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    // Fire rapid back-to-back settings updates: openai -> deepseek -> local -> openai -> local.
    // The final update MUST win (including A -> B -> A while B is still in flight!).
    let ns = format!("plugin:{LLM_PLUGIN_ID}");
    let sequence = [
        json!({"provider": "openai", "model": "gpt-4o", "base_url": "", "api_key": "sk-gen-1"}),
        json!({"provider": "deepseek", "model": "deepseek-chat", "base_url": "", "api_key": "sk-gen-2"}),
        json!({"provider": "local", "model": "echo", "base_url": "", "api_key": ""}),
        json!({"provider": "openai", "model": "gpt-4o-mini", "base_url": "", "api_key": "sk-gen-4"}),
        json!({"provider": "local", "model": "echo", "base_url": "", "api_key": ""}),
    ];
    for cfg in sequence {
        kernel.context().settings().update(&ns, cfg).unwrap();
    }

    // Allow all spawned rebind tasks to finish settling.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let (_, status) = call_llm_route(&kernel, "GET", "/status", None).await;
    assert_eq!(status["provider"], "local");
    assert_eq!(status["model"], "echo");
    let active_meta = kernel.active_model_metadata().unwrap();
    assert_eq!(active_meta.provider, "local");
    assert_eq!(active_meta.model, "echo");

    // Fire a rebind and immediately unload llm-router: on_dispose_sync must prevent
    // any stale post-unload rebind from lingering on HostKernel.
    kernel
        .context()
        .settings()
        .update(
            &ns,
            json!({"provider": "openai", "model": "gpt-4o", "base_url": "", "api_key": "sk-post-unload"}),
        )
        .unwrap();
    kernel.unload_plugin(LLM_PLUGIN_ID, false).await.unwrap();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        kernel.active_model_metadata().is_none(),
        "disposed llm-router must not re-bind active model post-unload"
    );

    kernel.dispose().await;
}
