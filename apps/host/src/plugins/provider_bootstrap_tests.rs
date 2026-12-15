use super::*;
pub(super) async fn check_custom_endpoint_keys(
    vault: &ApplicationCredentialVault,
    custom_url: &str,
) {
    // Defense-in-depth: resolve_provider_config_for_probe NEVER injects stored vault secrets
    // onto a custom non-canonical base_url_override without an explicit caller api_key.
    vault
        .put_scoped(
            "default",
            LLM,
            "provider.openai.api_key",
            "sk-SUPERADMIN-CANARY-9999",
        )
        .unwrap();
    let catalog = ModelsDevRegistry::new(None, None).snapshot();
    let boot_keys = crate::adapters::BootProviderKeys(Some(vault));
    let probe = async |p, m, u, k| {
        resolve_provider_config_for_probe_via_host(&boot_keys, p, m, u, k, &catalog, false).await
    };
    let probe_err = probe("openai", "gpt-4o", Some(custom_url), None)
        .await
        .unwrap_err();
    assert!(probe_err.to_ascii_lowercase().contains("missing api key"));
    let (explicit_cfg, _, _, _) = probe(
        "openai",
        "gpt-4o",
        Some(custom_url),
        Some("sk-caller-explicit"),
    )
    .await
    .unwrap();
    assert_eq!(explicit_cfg.api_key, "sk-caller-explicit");
    assert_eq!(
        probe("openai", "gpt-4o", None, None)
            .await
            .unwrap()
            .0
            .api_key,
        "sk-SUPERADMIN-CANARY-9999"
    );
    assert_eq!(
        probe("openai", "gpt-4o", Some("https://api.openai.com/v1/"), None)
            .await
            .unwrap()
            .0
            .api_key,
        "sk-SUPERADMIN-CANARY-9999"
    );

    // openai_compatible has no canonical endpoint: probe without explicit api_key MUST NOT
    // leak stored vault secret, while persisted settings build restores it on public URLs
    // and rejects loopback URLs when allow_loopback is false.
    vault
        .put_scoped(
            "default",
            LLM,
            "provider.openai_compatible.api_key",
            "sk-compat-vault-secret",
        )
        .unwrap();
    let (compat_cfg, _, _, _) = probe("openai_compatible", "m", Some(custom_url), None)
        .await
        .unwrap();
    assert!(compat_cfg.api_key.is_empty());

    // openai_responses MUST NOT inject stored provider:openai_responses:api_key or
    // provider:openai:api_key onto a custom non-canonical base_url during probe.
    vault
        .put_scoped(
            "default",
            LLM,
            "provider.openai_responses.api_key",
            "sk-responses-canary",
        )
        .unwrap();
    let (resp_custom_cfg, _, _, _) = probe("openai_responses", "gpt-4.1", Some(custom_url), None)
        .await
        .unwrap();
    assert!(resp_custom_cfg.api_key.is_empty());
    assert_eq!(
        probe("openai_responses", "gpt-4.1", None, None)
            .await
            .unwrap()
            .0
            .api_key,
        "sk-responses-canary"
    );
    let network = agistack_llm::NetworkPolicy::default();
    let build_ctx = || HostModelBuildContext {
        host: &boot_keys,
        image_resolver: None,
        network: &network,
        catalog: &catalog,
        allow_loopback: false,
    };
    let cloud_ssrf_err = build_model_from_settings_via_host(
        "openai_compatible",
        "m",
        Some(custom_url),
        None,
        build_ctx(),
    )
    .await
    .err()
    .unwrap();
    assert!(cloud_ssrf_err.contains("SSRF_DENIED"));
    assert!(build_model_from_settings_via_host(
        "openai_compatible",
        "m",
        Some("https://custom.example.com/v1"),
        None,
        build_ctx(),
    )
    .await
    .is_ok());
}
