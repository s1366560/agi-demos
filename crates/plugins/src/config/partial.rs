//! Versioned, field-limited edits to active plugin configuration.
use agistack_runtime::{collect_secret_field_names, redact_value, validate_json_schema};
use serde_json::{Map, Value};

use super::commit::{ConfigCommit, CONFLICT};
use super::secret::secret_scope;
use super::settings::remove_json_path;
use crate::fiber_bridge::PluginConfigUpdateResult;
use crate::manager::PluginManager;

impl PluginManager {
    /// Only declared, non-secret scalar fields can be edited in isolation.
    /// Inactive rows use the full editor, since their validators are unavailable.
    pub async fn patch_plugin_config(
        &self,
        plugin_id: &str,
        changes: Map<String, Value>,
        expected_revision: u64,
        expected_patch_revision: Option<u64>,
    ) -> Result<PluginConfigUpdateResult, String> {
        let _serial = self.lock_profile().await?;
        let tx = self.begin_patch(expected_patch_revision)?;
        let manifest = self.editable_manifest(plugin_id)?;
        if tx.next.config_revision(plugin_id) != expected_revision {
            return Err(CONFLICT.into());
        }
        manifest.validate()?;
        let spec = &manifest.settings;
        let allowed = spec.patch_fields.as_deref().unwrap_or_default();
        if changes.is_empty() || changes.keys().any(|key| !allowed.contains(key)) {
            return Err("CONFIG_INVALID".into());
        }
        self.recover_config(&manifest).await?;
        let ns = format!("plugin:{plugin_id}");
        let settings = self.kernel.context().settings();
        let previous_live = settings.revision(&ns).ok_or(CONFLICT)?;
        let mut candidate = settings.get_raw(&ns).ok_or(CONFLICT)?;

        // The live instance can have a different model or other transient values.
        // Apply the same edit to the two bases independently and never persist
        // the live snapshot or stage a secret write for a field-only update.
        let mut defaults = spec.defaults.clone();
        let mut persisted = tx
            .next
            .plugins
            .get(plugin_id)
            .and_then(|row| row.config.clone())
            .unwrap_or_else(|| serde_json::json!({}));
        candidate
            .as_object_mut()
            .ok_or("CONFIG_INVALID")?
            .extend(changes.clone());
        persisted
            .as_object_mut()
            .ok_or("CONFIG_INVALID")?
            .extend(changes);
        validate_json_schema(
            spec.schema.as_ref().ok_or("CONFIG_INVALID")?,
            &candidate,
            "$",
        )?;
        settings.validate_candidate(&ns, &candidate)?;
        let secrets = collect_secret_field_names(&manifest);
        for field in &secrets {
            remove_json_path(&mut defaults, field);
            remove_json_path(&mut persisted, field);
            // A field-only update must not unpin an existing secret scope.
            for key in secret_scope(&manifest, field) {
                if persisted.get(key).is_some() {
                    remove_json_path(&mut defaults, key);
                }
            }
        }
        let revision = self
            .commit_config(
                &manifest,
                ConfigCommit {
                    tx,
                    plugin_id,
                    candidate: &candidate,
                    persisted,
                    defaults,
                    previous_revision: expected_revision,
                    previous_live: Some(previous_live),
                    operations: Vec::new(),
                },
            )
            .await?;
        self.logs.record(
            "info",
            "config",
            Some(plugin_id),
            None,
            format!("Patched config for '{plugin_id}' (rev {revision})"),
            serde_json::json!({"revision": revision}),
        );
        Ok(PluginConfigUpdateResult {
            plugin_id: plugin_id.to_owned(),
            config: redact_value(&candidate, &secrets.iter().map(String::as_str).collect()),
            revision,
            applied: true,
        })
    }
}
