//! Plugin configuration persistence, secret field vault storage, boot hydration,
//! uninstall purge, and redacted `GET` config lookup for [`PluginManager`].

use std::collections::BTreeSet;

use agistack_runtime::{
    collect_secret_field_names, redact_value, validate_json_schema, PluginManifestV2,
};
use serde_json::{json, Value};

use crate::config::commit::{ConfigCommit, CONFLICT};
use crate::fiber_bridge::PluginConfigUpdateResult;
use crate::manager::PluginManager;

pub(crate) const CONFIG_SECRET_TENANT: &str = "default";

/// Build a colon-free, slash-free, dotdot-free vault key for a plugin config secret field.
///
/// Strictly satisfies `ApplicationCredentialVault::build_scoped_key` validation rules.
pub(crate) fn config_secret_key(field_path: &str) -> String {
    let mut encoded = String::with_capacity(field_path.len() + 16);
    encoded.push_str("__host_cfg__.");
    for ch in field_path.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
            if ch == '.' && encoded.ends_with('.') {
                encoded.push_str("_2e_");
            } else {
                encoded.push(ch);
            }
        } else {
            encoded.push_str(&format!("_{:02x}_", ch as u32));
        }
    }
    encoded
}

pub(crate) enum SecretVaultOp {
    Set(String, String),
    Delete(String),
}

impl SecretVaultOp {
    pub(super) fn parts(&self) -> (&str, Option<&str>) {
        match self {
            Self::Set(key, value) => (key, Some(value)),
            Self::Delete(key) => (key, None),
        }
    }
}

pub(crate) struct PreparedConfig {
    pub candidate: Value,
    pub persisted: Value,
    pub defaults: Value,
    pub previous_live: Option<u64>,
    pub operations: Vec<SecretVaultOp>,
}

impl PluginManager {
    /// Return the redacted configuration object for `plugin_id` (active or inactive).
    ///
    /// Never holds any `RwLock` guard across `.await`.
    pub async fn get_plugin_config(&self, plugin_id: &str) -> Result<Value, String> {
        Ok(self.get_plugin_config_versioned(plugin_id).await?.config)
    }

    pub async fn get_plugin_config_versioned(
        &self,
        plugin_id: &str,
    ) -> Result<PluginConfigUpdateResult, String> {
        Ok(self
            .get_plugin_config_with_patch_revision(plugin_id)
            .await?
            .0)
    }

    pub async fn get_plugin_config_with_patch_revision(
        &self,
        plugin_id: &str,
    ) -> Result<(PluginConfigUpdateResult, u64), String> {
        let _serial = self.lock_profile().await?;
        let revision = self.patch_revision()?;
        Ok((self.config_snapshot(plugin_id).await?, revision))
    }

    pub(crate) async fn config_snapshot(
        &self,
        plugin_id: &str,
    ) -> Result<PluginConfigUpdateResult, String> {
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        self.recover_config(&manifest).await?;
        Ok(PluginConfigUpdateResult {
            plugin_id: plugin_id.into(),
            config: self.redacted_settings(plugin_id).await?,
            revision: self.config_revision(plugin_id)?,
            applied: self
                .kernel
                .context()
                .settings()
                .revision(&format!("plugin:{plugin_id}"))
                .is_some(),
        })
    }

    async fn redacted_settings(&self, plugin_id: &str) -> Result<Value, String> {
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        let ns = format!("plugin:{plugin_id}");
        if let Some(live_redacted) = self.kernel.context().settings().get_redacted(&ns) {
            return Ok(live_redacted);
        }

        let mut cfg = self
            .patch
            .read()
            .map(|p| p.config_for(plugin_id, &manifest.settings.defaults))
            .unwrap_or_else(|_| manifest.settings.defaults.clone());
        self.hydrate_config_secrets(plugin_id, &manifest, &mut cfg)
            .await;

        let secret_fields = collect_secret_field_names(&manifest);
        let secret_refs: BTreeSet<&str> = secret_fields.iter().map(String::as_str).collect();
        Ok(redact_value(&cfg, &secret_refs))
    }

    /// Do not apply a replacement package's field or secret policy to a
    /// still-running instance. Its cell must be redacted by its own manifest.
    pub(super) fn editable_manifest(&self, plugin_id: &str) -> Result<PluginManifestV2, String> {
        let manifest = self
            .manifest_for(plugin_id)
            .ok_or_else(|| format!("plugin '{plugin_id}' not found"))?;
        if self
            .kernel
            .active_manifest(plugin_id)
            .is_some_and(|active| active.settings != manifest.settings)
        {
            return Err(CONFLICT.into());
        }
        Ok(manifest)
    }

    /// Update a plugin's isolated configuration live with JSON Schema validation,
    /// automatic secret persistence in `ScopedSecretPort`, `"[REDACTED]"` echo
    /// preservation, and zero secret leakage into `profile.patch.yaml`.
    pub async fn update_plugin_config(
        &self,
        plugin_id: &str,
        next_config: Value,
    ) -> Result<PluginConfigUpdateResult, String> {
        self.update_plugin_config_checked(plugin_id, next_config, None)
            .await
    }

    pub async fn update_plugin_config_checked(
        &self,
        plugin_id: &str,
        next_config: Value,
        expected_revision: Option<u64>,
    ) -> Result<PluginConfigUpdateResult, String> {
        self.update_plugin_config_at_revision(plugin_id, next_config, expected_revision, None)
            .await
    }

    pub async fn update_plugin_config_at_revision(
        &self,
        plugin_id: &str,
        next_config: Value,
        expected_revision: Option<u64>,
        expected_patch_revision: Option<u64>,
    ) -> Result<PluginConfigUpdateResult, String> {
        let _serial = self.lock_profile().await?;
        let tx = self.begin_patch(expected_patch_revision)?;
        let manifest = self.editable_manifest(plugin_id)?;
        let secret_fields = collect_secret_field_names(&manifest);
        let previous_revision = tx.next.config_revision(plugin_id);
        if expected_revision.is_some_and(|expected| expected != previous_revision) {
            return Err(CONFLICT.into());
        }
        self.recover_config(&manifest).await?;
        let PreparedConfig {
            candidate: next_config,
            persisted: persist_cfg,
            defaults: persist_defaults,
            previous_live,
            operations: vault_ops,
        } = self
            .prepare_config(&manifest, &self.resource_id(plugin_id)?, next_config)
            .await?;
        let revision = self
            .commit_config(
                &manifest,
                ConfigCommit {
                    tx,
                    plugin_id,
                    candidate: &next_config,
                    persisted: persist_cfg,
                    defaults: persist_defaults,
                    previous_revision,
                    previous_live,
                    operations: vault_ops,
                },
            )
            .await?;
        let secret_refs: BTreeSet<&str> = secret_fields.iter().map(String::as_str).collect();
        let redacted = redact_value(&next_config, &secret_refs);

        self.logs.record(
            "info",
            "config",
            Some(plugin_id),
            None,
            format!("Updated config for '{plugin_id}' (rev {revision})"),
            json!({ "revision": revision }),
        );

        Ok(PluginConfigUpdateResult {
            plugin_id: plugin_id.to_string(),
            config: redacted,
            revision,
            applied: previous_live.is_some(),
        })
    }

    /// Resolve/redact fields and run validators without writing either store.
    /// A newly inserted row already has a resource ID in the staged profile.
    pub(crate) async fn prepare_config(
        &self,
        manifest: &PluginManifestV2,
        resource: &str,
        mut next_config: Value,
    ) -> Result<PreparedConfig, String> {
        let plugin_id = &manifest.id;
        manifest.validate()?;
        let ns = format!("plugin:{plugin_id}");
        let secret_fields = collect_secret_field_names(manifest);
        let previous_live = self.kernel.context().settings().revision(&ns);
        let live_raw = self.kernel.context().settings().get_raw(&ns);
        let has_vault = self.kernel.secret_port().is_some();

        let mut vault_ops: Vec<SecretVaultOp> = Vec::new();
        for field_path in &secret_fields {
            let vault_key = config_secret_key(field_path);
            let existing_secret = resolve_existing_secret(
                self,
                resource,
                field_path,
                &vault_key,
                live_raw.as_ref(),
                has_vault,
            )
            .await?;

            let supplied = get_json_path(&next_config, field_path);
            let preserve =
                supplied.is_none() || supplied.and_then(Value::as_str) == Some("[REDACTED]");
            let carries_key = if preserve {
                existing_secret.is_some()
            } else {
                supplied
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            };
            if carries_key {
                for key in secret_scope(manifest, field_path) {
                    let values = next_config.as_object_mut().ok_or("CONFIG_INVALID")?;
                    if !values.contains_key(key) {
                        let default = manifest
                            .settings
                            .defaults
                            .get(key)
                            .ok_or("CONFIG_INVALID")?;
                        values.insert(key.to_owned(), default.clone());
                    }
                }
                if preserve {
                    self.check_secret_scope(manifest, field_path, live_raw.as_ref(), &next_config)?;
                }
            }
            match get_json_path(&next_config, field_path).cloned() {
                Some(Value::String(s)) if s == "[REDACTED]" => {
                    if let Some(real) = existing_secret {
                        set_json_path(&mut next_config, field_path, Value::String(real.clone()));
                        if has_vault {
                            vault_ops.push(SecretVaultOp::Set(vault_key, real));
                        }
                    } else {
                        // Never store literal "[REDACTED]" into live config or vault.
                        set_json_path(&mut next_config, field_path, Value::String(String::new()));
                    }
                }
                Some(Value::String(s)) if !s.is_empty() => {
                    if !has_vault {
                        return Err("CONFIG_VAULT_ERROR".into());
                    }
                    vault_ops.push(SecretVaultOp::Set(vault_key, s));
                }
                Some(Value::String(_)) | Some(Value::Null) => {
                    // Empty string or null clears the secret from the vault; never pass "" to put().
                    if has_vault {
                        vault_ops.push(SecretVaultOp::Delete(vault_key));
                    }
                }
                None => {
                    // Omitted secret field preserves the existing secret value.
                    if let Some(real) = existing_secret {
                        set_json_path(&mut next_config, field_path, Value::String(real));
                    }
                }
                Some(_) => {
                    // Non-string/non-null secret value falls through to JSON Schema validation.
                }
            }
        }

        if let Some(schema) = &manifest.settings.schema {
            validate_json_schema(schema, &next_config, "$")?;
        }
        // Run registered pre-commit validators BEFORE mutating ScopedSecretPort so rejected
        // updates never leave vault secrets out of sync with live plugin settings.
        self.kernel
            .context()
            .settings()
            .validate_candidate(&ns, &next_config)?;

        // Strip every detected secret path from both persist_cfg and persist_defaults so
        // profile.patch.yaml contains neither plaintext secrets nor "[REDACTED]".
        let mut persist_cfg = next_config.clone();
        let mut persist_defaults = manifest.settings.defaults.clone();
        for field_path in &secret_fields {
            remove_json_path(&mut persist_cfg, field_path);
            remove_json_path(&mut persist_defaults, field_path);
            // Never prune the credential's destination even when it exactly
            // matches today's factory defaults. Those can change on restart.
            if next_config
                .get(field_path)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
            {
                for key in secret_scope(manifest, field_path) {
                    remove_json_path(&mut persist_defaults, key);
                }
            }
        }

        Ok(PreparedConfig {
            candidate: next_config,
            persisted: persist_cfg,
            defaults: persist_defaults,
            previous_live,
            operations: vault_ops,
        })
    }

    /// A redacted echo or omission authorizes reuse only for the original
    /// destination. If the live cell no longer has the key, its address may
    /// have changed independently of the copy stored in the profile vault.
    fn check_secret_scope(
        &self,
        manifest: &PluginManifestV2,
        secret: &str,
        live: Option<&Value>,
        candidate: &Value,
    ) -> Result<(), String> {
        let mut scope = secret_scope(manifest, secret).peekable();
        if scope.peek().is_none() {
            return Ok(());
        }
        let persisted;
        let original = if let Some(active) = live.filter(|raw| {
            raw.get(secret)
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty() && s != "[REDACTED]")
        }) {
            active
        } else {
            persisted = self
                .patch
                .read()
                .map_err(|_| CONFLICT)?
                .config_for(&manifest.id, &manifest.settings.defaults);
            &persisted
        };
        for key in scope {
            if original.get(key) != candidate.get(key) {
                return Err("CONFIG_INVALID".into());
            }
        }
        Ok(())
    }

    /// Hydrate persisted plugin config secrets from `ScopedSecretPort` before mount.
    pub(crate) async fn hydrate_config_secrets(
        &self,
        plugin_id: &str,
        manifest: &PluginManifestV2,
        cfg: &mut Value,
    ) {
        if self.kernel.secret_port().is_none() {
            return;
        }
        let Ok(resource) = self.resource_id(plugin_id) else {
            return;
        };
        let secret_fields = collect_secret_field_names(manifest);
        for field_path in secret_fields {
            let key = config_secret_key(&field_path);
            match self
                .kernel
                .get_plugin_secret(CONFIG_SECRET_TENANT, &resource, &key)
                .await
            {
                Ok(Some(secret)) if !secret.is_empty() => {
                    set_json_path(cfg, &field_path, Value::String(secret));
                }
                Ok(_) => {}
                Err(_) => {
                    tracing::warn!(
                        plugin = %plugin_id,
                        field = %field_path,
                        "failed to hydrate plugin config secret from vault"
                    );
                }
            }
        }
    }

    /// Purge persisted plugin config secrets from `ScopedSecretPort` on uninstall.
    pub(crate) async fn purge_config_secrets(&self, plugin_id: &str, manifest: &PluginManifestV2) {
        if self.kernel.secret_port().is_none() {
            return;
        }
        let Ok(resource) = self.resource_id(plugin_id) else {
            return;
        };
        let secret_fields = collect_secret_field_names(manifest);
        for field_path in secret_fields {
            let key = config_secret_key(&field_path);
            if self
                .kernel
                .delete_plugin_secret(CONFIG_SECRET_TENANT, &resource, &key)
                .await
                .is_err()
            {
                tracing::warn!(
                    plugin = %plugin_id,
                    field = %field_path,
                    "failed to purge uninstalled plugin config secret from vault"
                );
            }
        }
    }
}

pub(super) fn secret_scope<'a>(
    manifest: &'a PluginManifestV2,
    secret: &str,
) -> impl Iterator<Item = &'a str> {
    manifest
        .settings
        .schema
        .as_ref()
        .and_then(|schema| {
            schema
                .get("properties")?
                .get(secret)?
                .get("x-secret-scope")?
                .as_array()
        })
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

async fn resolve_existing_secret(
    manager: &PluginManager,
    resource: &str,
    field_path: &str,
    vault_key: &str,
    live_raw: Option<&Value>,
    has_vault: bool,
) -> Result<Option<String>, String> {
    if let Some(existing) = live_raw
        .and_then(|raw| get_json_path(raw, field_path))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && *s != "[REDACTED]")
    {
        return Ok(Some(existing.to_string()));
    }
    if has_vault {
        return manager
            .kernel
            .get_plugin_secret(CONFIG_SECRET_TENANT, resource, vault_key)
            .await
            .map_err(|_| "CONFIG_VAULT_ERROR".to_string());
    }
    Ok(None)
}

pub(crate) fn get_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path.split('.').filter(|s| !s.is_empty()) {
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

pub(crate) fn set_json_path(root: &mut Value, path: &str, value: Value) {
    let segs: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return;
    }
    if !root.is_object() {
        *root = Value::Object(serde_json::Map::new());
    }
    let mut cur = root;
    for seg in &segs[..segs.len() - 1] {
        let Some(map) = cur.as_object_mut() else {
            return;
        };
        cur = map
            .entry((*seg).to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if !cur.is_object() {
            *cur = Value::Object(serde_json::Map::new());
        }
    }
    if let Some(map) = cur.as_object_mut() {
        map.insert(segs[segs.len() - 1].to_string(), value);
    }
}

pub(crate) fn remove_json_path(root: &mut Value, path: &str) {
    let segs: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return;
    }
    remove_json_path_segments(root, &segs);
}

fn remove_json_path_segments(cur: &mut Value, segs: &[&str]) {
    let Some(map) = cur.as_object_mut() else {
        return;
    };
    if segs.len() == 1 {
        map.remove(segs[0]);
        return;
    }
    if let Some(child) = map.get_mut(segs[0]) {
        remove_json_path_segments(child, &segs[1..]);
    }
}
