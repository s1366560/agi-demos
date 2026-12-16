use agistack_llm::ModelsDevCatalog;
use agistack_vault_auth::ApplicationCredentialVault;

const LLM_PLUGIN_ID: &str = "agistack.llm-router";
const LLM_SECRET_TENANT: &str = "default";

fn provider_secret_key(canonical: &str) -> String {
    let sanitized: String = canonical
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("provider.{sanitized}.api_key")
}

/// Idempotent, crash-safe Host boot migration moving legacy unscoped `provider:<id>:api_key`
/// records into `agistack.llm-router`'s isolated `(default, agistack.llm-router, provider.<sanitized_canonical>.api_key)`
/// namespace.
///
/// Canonical legacy keys (`google`, `openai_responses`) are processed before alias keys
/// (`gemini`, `openai-responses`). Each legacy key is deleted ONLY after confirming the
/// scoped key is already present or `put_scoped` succeeded, preventing deleted/rotated keys
/// from resurrecting on subsequent restarts.
pub fn migrate_legacy_provider_keys_to_plugin_secrets(vault: Option<&ApplicationCredentialVault>) {
    let Some(vault) = vault else {
        return;
    };
    let Ok(keys) = vault.list_record_keys_with_prefix("provider:") else {
        return;
    };
    let mut entries: Vec<(bool, String, String)> = keys
        .into_iter()
        .filter_map(|legacy_key| {
            let rest = legacy_key.strip_prefix("provider:")?;
            let raw_provider = rest.strip_suffix(":api_key")?;
            let canonical = ModelsDevCatalog::canonical_provider_id(raw_provider);
            let is_alias = raw_provider != canonical;
            Some((is_alias, legacy_key, canonical))
        })
        .collect();
    // Sort canonical keys (is_alias = false) strictly before aliases (is_alias = true).
    entries.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (_, legacy_key, canonical) in entries {
        let scoped_key = provider_secret_key(&canonical);
        match vault.get_scoped(LLM_SECRET_TENANT, LLM_PLUGIN_ID, &scoped_key) {
            Ok(Some(_)) => {
                if let Err(err) = vault.clear(&legacy_key) {
                    tracing::warn!(
                        provider = %canonical,
                        error = %err,
                        "failed to remove already-migrated legacy provider API key"
                    );
                }
            }
            Ok(None) => match vault.get(&legacy_key) {
                Ok(Some(plaintext)) if !plaintext.trim().is_empty() => {
                    match vault.put_scoped(
                        LLM_SECRET_TENANT,
                        LLM_PLUGIN_ID,
                        &scoped_key,
                        &plaintext,
                    ) {
                        Ok(()) => {
                            if let Err(err) = vault.clear(&legacy_key) {
                                tracing::warn!(
                                    provider = %canonical,
                                    error = %err,
                                    "migrated provider API key but failed to clear legacy record"
                                );
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                provider = %canonical,
                                error = %err,
                                "failed to migrate legacy provider API key into llm-router scoped vault"
                            );
                        }
                    }
                }
                Ok(Some(_)) => {
                    if let Err(err) = vault.clear(&legacy_key) {
                        tracing::warn!(
                            provider = %canonical,
                            error = %err,
                            "failed to clear empty legacy provider API key"
                        );
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(
                        provider = %canonical,
                        error = %err,
                        "failed to read legacy provider API key during migration"
                    );
                }
            },
            Err(err) => {
                tracing::warn!(
                    provider = %canonical,
                    error = %err,
                    "failed to inspect scoped provider API key during migration"
                );
            }
        }
    }
}
