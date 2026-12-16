//! Resolve explicit and schema-derived secret settings consistently for hosts and guests.

use std::collections::BTreeSet;

use super::{PluginManifestV2, PluginSettingsSpec};
use serde_json::Value;

impl PluginSettingsSpec {
    pub(super) fn validate_ui(&self) -> Result<(), String> {
        if !matches!(
            self.placement.as_deref(),
            None | Some("settings" | "plugin")
        ) {
            return Err("invalid settings.placement".into());
        }
        let properties = self
            .schema
            .as_ref()
            .and_then(|s| s.get("properties")?.as_object());
        let secrets = self.effective_secret_fields();
        let public_scalar = |field: &str| {
            !field.is_empty()
                && field.trim() == field
                && !field.contains('.')
                && !secrets
                    .iter()
                    .any(|path| path.split('.').next() == Some(field))
                && matches!(
                    properties.and_then(|props| props.get(field)?.get("type")?.as_str()),
                    Some("boolean" | "string" | "integer" | "number")
                )
        };
        let mut patch = BTreeSet::new();
        for field in self.patch_fields.as_deref().unwrap_or_default() {
            if !public_scalar(field) || !patch.insert(field.as_str()) {
                return Err(
                    "settings.patch_fields must name distinct non-secret scalar properties".into(),
                );
            }
        }
        for (name, property) in properties.into_iter().flatten() {
            let Some(scope) = property.get("x-secret-scope") else {
                continue;
            };
            let mut seen = BTreeSet::new();
            if name.contains('.')
                || !secrets.contains(name)
                || !scope.as_array().is_some_and(|fields| {
                    !fields.is_empty()
                        && fields.iter().all(|field| {
                            field.as_str().is_some_and(|key| {
                                public_scalar(key) && !patch.contains(key) && seen.insert(key)
                            })
                        })
                })
            {
                return Err("x-secret-scope must bind a top-level secret to distinct non-secret scalar properties outside patch_fields".into());
            }
        }
        Ok(())
    }

    /// Collect every secret field name/dot-path from explicit `secret_fields`,
    /// JSON Schema markers (`"format": "password"`, `"secret": true`, `"writeOnly": true`),
    /// and `ui_schema` password widgets (`"widget": "password"`, `"ui:widget": "password"`).
    pub fn effective_secret_fields(&self) -> Vec<String> {
        collect_secret_fields_from_settings(self)
            .into_iter()
            .collect()
    }
}

/// Collect the unified sorted set of secret field paths for a plugin manifest.
pub fn collect_secret_field_names(manifest: &PluginManifestV2) -> BTreeSet<String> {
    collect_secret_fields_from_settings(&manifest.settings)
}

fn collect_secret_fields_from_settings(settings: &PluginSettingsSpec) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for field in &settings.secret_fields {
        let trimmed = field.trim();
        if !trimmed.is_empty() {
            out.insert(trimmed.to_string());
        }
    }
    if let Some(schema) = &settings.schema {
        collect_secret_fields_from_schema(schema, "", &mut out);
    }
    collect_secret_fields_from_ui_schema(&settings.ui_schema, "", &mut out);
    out
}

fn collect_secret_fields_from_schema(schema: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    let Some(obj) = schema.as_object() else {
        return;
    };
    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (name, prop_schema) in props {
            let path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}.{name}")
            };
            if let Some(prop_obj) = prop_schema.as_object() {
                let is_password_fmt = prop_obj
                    .get("format")
                    .and_then(Value::as_str)
                    .is_some_and(|f| f.eq_ignore_ascii_case("password"));
                let is_secret_flag = prop_obj
                    .get("secret")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_write_only = prop_obj
                    .get("writeOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if is_password_fmt || is_secret_flag || is_write_only {
                    out.insert(path.clone());
                }
            }
            collect_secret_fields_from_schema(prop_schema, &path, out);
        }
    }
    for combiner in ["allOf", "anyOf", "oneOf"] {
        if let Some(branches) = obj.get(combiner).and_then(Value::as_array) {
            for branch in branches {
                collect_secret_fields_from_schema(branch, prefix, out);
            }
        }
    }
}

fn collect_secret_fields_from_ui_schema(
    ui_schema: &Value,
    prefix: &str,
    out: &mut BTreeSet<String>,
) {
    let Some(obj) = ui_schema.as_object() else {
        return;
    };
    for (key, value) in obj {
        if key.starts_with("ui:") || key == "widget" {
            continue;
        }
        let Some(child) = value.as_object() else {
            continue;
        };
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        let is_password_widget = child
            .get("widget")
            .and_then(Value::as_str)
            .is_some_and(|w| w.eq_ignore_ascii_case("password"))
            || child
                .get("ui:widget")
                .and_then(Value::as_str)
                .is_some_and(|w| w.eq_ignore_ascii_case("password"));
        if is_password_widget {
            out.insert(path.clone());
        }
        collect_secret_fields_from_ui_schema(value, &path, out);
    }
}
