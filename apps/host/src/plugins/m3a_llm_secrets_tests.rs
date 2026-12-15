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
