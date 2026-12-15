use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::effect::EffectStack;
use crate::manifest::SettingsScope;
use crate::volatile::{
    merge_json_overlay, redact_value, SettingsLookupContext, SettingsNamespaceSpec,
    SettingsRegistry, SettingsScopeKey, Volatile,
};

#[test]
fn volatile_notifies_and_cleans_up_on_effect_dispose() {
    let effects = EffectStack::new();
    let cell = Volatile::new(10u32);
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = Arc::clone(&seen);
        cell.subscribe(&effects, move |v| seen.lock().unwrap().push(*v));
    }
    cell.set(20);
    assert_eq!(*cell.get(), 20);
    assert_eq!(*seen.lock().unwrap(), vec![20]);

    futures::executor::block_on(effects.dispose());
    cell.set(30);
    assert_eq!(*cell.get(), 30);
    assert_eq!(*seen.lock().unwrap(), vec![20]);
}

#[test]
fn settings_registry_validates_schema_revisions_and_redacts_secrets() {
    let effects = EffectStack::new();
    let registry = SettingsRegistry::new();
    let cell = registry.register(
        SettingsNamespaceSpec {
            namespace: "llm".into(),
            title: "LLM".into(),
            description: "Provider settings".into(),
            json_schema: json!({
                "type": "object",
                "required": ["model"],
                "properties": {
                    "model": { "type": "string", "minLength": 1 },
                    "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000 },
                    "api_key": { "type": "string" }
                }
            }),
            default_value: json!({"model": "gpt-4o", "timeout_ms": 5000, "api_key": "sk-secret"}),
            secret_fields: vec!["api_key".into()],
        },
        &effects,
    );

    let redacted = registry.get_redacted("llm").unwrap();
    assert_eq!(redacted["model"], "gpt-4o");
    assert_eq!(redacted["api_key"], "[REDACTED]");
    assert_eq!(registry.revision("llm"), Some(1));

    // Schema violation fails before mutating Volatile.
    assert!(registry
        .update("llm", json!({"model": "gpt-4o", "timeout_ms": 50}))
        .is_err());
    assert_eq!(cell.get()["timeout_ms"], 5000);
    assert_eq!(registry.revision("llm"), Some(1));

    // Pre-commit validator rejects bad update before mutation.
    registry
        .register_validator("llm", &effects, |val| {
            if val["model"] == "forbidden" {
                Err("forbidden model".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
    assert!(registry
        .update("llm", json!({"model": "forbidden"}))
        .is_err());

    // Optimistic concurrency check rejects stale revision and advances on match.
    assert!(registry
        .update_checked("llm", json!({"model": "claude-4"}), Some(99))
        .is_err());
    let rev2 = registry
        .update_checked(
            "llm",
            json!({"model": "claude-4", "timeout_ms": 10000}),
            Some(1),
        )
        .unwrap();
    assert_eq!(rev2, 2);
    assert_eq!(cell.get()["model"], "claude-4");
}

#[test]
fn redact_value_supports_dot_paths_and_preserves_empty_and_null() {
    let value = json!({
        "api_token": "",
        "optional_secret": null,
        "live_secret": "s3cr3t",
        "auth": {
            "client_id": "cid-1",
            "client_secret": "cs-xyz",
            "empty_secret": ""
        },
        "other": {
            "client_secret": "not-matched-by-auth-dot-path"
        }
    });
    let secrets: BTreeSet<&str> = [
        "api_token",
        "optional_secret",
        "live_secret",
        "auth.client_secret",
        "auth.empty_secret",
    ]
    .into_iter()
    .collect();
    let redacted = redact_value(&value, &secrets);
    assert_eq!(redacted["api_token"], "");
    assert!(redacted["optional_secret"].is_null());
    assert_eq!(redacted["live_secret"], "[REDACTED]");
    assert_eq!(redacted["auth"]["client_id"], "cid-1");
    assert_eq!(redacted["auth"]["client_secret"], "[REDACTED]");
    assert_eq!(redacted["auth"]["empty_secret"], "");
    assert_eq!(
        redacted["other"]["client_secret"],
        "not-matched-by-auth-dot-path"
    );
}

#[test]
fn scoped_overrides_enforce_precedence_fencing_validation_and_dispose() {
    let effects = EffectStack::new();
    let registry = SettingsRegistry::new();
    registry.register(
        SettingsNamespaceSpec {
            namespace: "plugin:demo".into(),
            title: "Demo".into(),
            description: "Layered settings".into(),
            json_schema: json!({
                "type": "object",
                "properties": {
                    "theme": { "type": "string" },
                    "timeout_ms": { "type": "integer", "minimum": 100 },
                    "nested": {
                        "type": "object",
                        "properties": {
                            "a": { "type": "integer" },
                            "b": { "type": "integer" }
                        }
                    },
                    "api_token": { "type": "string" }
                }
            }),
            default_value: json!({
                "theme": "base",
                "timeout_ms": 1000,
                "nested": { "a": 1, "b": 2 },
                "api_token": ""
            }),
            secret_fields: vec!["api_token".into()],
        },
        &effects,
    );

    // Invalid empty IDs are rejected.
    assert!(registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::Tenant {
                tenant_id: "   ".into(),
            },
            json!({ "theme": "bad" }),
        )
        .is_err());

    // Schema validation runs against the merged candidate before commit.
    assert!(registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::Global,
            json!({ "timeout_ms": 10 }),
        )
        .is_err());

    // Pre-commit validator also runs on scoped overrides.
    registry
        .register_validator("plugin:demo", &effects, |val| {
            if val.get("theme").and_then(|v| v.as_str()) == Some("banned") {
                Err("banned theme".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
    assert!(registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::Global,
            json!({ "theme": "banned" }),
        )
        .is_err());

    // Apply overrides at all 4 scope levels.
    assert_eq!(SettingsScopeKey::Global.scope(), SettingsScope::Global);
    registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::Global,
            json!({ "theme": "global", "nested": { "a": 10 } }),
        )
        .unwrap();
    registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::Tenant {
                tenant_id: "t-a".into(),
            },
            json!({ "theme": "tenant-a", "api_token": "tok-a" }),
        )
        .unwrap();
    registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::User {
                tenant_id: "t-a".into(),
                user_id: "u-1".into(),
            },
            json!({ "theme": "user-1", "nested": { "b": 20 } }),
        )
        .unwrap();
    registry
        .set_scoped_override(
            "plugin:demo",
            SettingsScopeKey::Workspace {
                tenant_id: "t-a".into(),
                workspace_id: "w-1".into(),
            },
            json!({ "theme": "ws-1" }),
        )
        .unwrap();

    // Global only.
    let global_val = registry
        .resolve_scoped("plugin:demo", &SettingsLookupContext::default())
        .unwrap();
    assert_eq!(global_val["theme"], "global");
    assert_eq!(global_val["nested"], json!({ "a": 10, "b": 2 }));
    assert_eq!(global_val["api_token"], "");

    // Strict tenant fencing: Tenant B cannot see Tenant A's user/workspace/tenant overrides.
    let tenant_b = registry
        .resolve_scoped(
            "plugin:demo",
            &SettingsLookupContext {
                tenant_id: Some("t-b".into()),
                user_id: Some("u-1".into()),
                workspace_id: Some("w-1".into()),
            },
        )
        .unwrap();
    assert_eq!(tenant_b["theme"], "global");
    assert_eq!(tenant_b["api_token"], "");
    assert_eq!(tenant_b["nested"], json!({ "a": 10, "b": 2 }));

    // Tenant A full precedence chain: Global < Tenant < User < Workspace.
    let tenant_a_full = registry
        .resolve_scoped(
            "plugin:demo",
            &SettingsLookupContext {
                tenant_id: Some("t-a".into()),
                user_id: Some("u-1".into()),
                workspace_id: Some("w-1".into()),
            },
        )
        .unwrap();
    assert_eq!(tenant_a_full["theme"], "ws-1");
    assert_eq!(tenant_a_full["nested"], json!({ "a": 10, "b": 20 }));
    assert_eq!(tenant_a_full["api_token"], "tok-a");

    // Redacted resolution hides secret values.
    let tenant_a_redacted = registry
        .resolve_scoped_redacted(
            "plugin:demo",
            &SettingsLookupContext {
                tenant_id: Some("t-a".into()),
                user_id: Some("u-1".into()),
                workspace_id: Some("w-1".into()),
            },
        )
        .unwrap();
    assert_eq!(tenant_a_redacted["api_token"], "[REDACTED]");
    assert_eq!(registry.list_scoped_overrides("plugin:demo").len(), 4);
    let listed_redacted = registry.list_scoped_overrides_redacted("plugin:demo");
    assert!(listed_redacted
        .iter()
        .all(|(_, v)| v.get("api_token").and_then(|s| s.as_str()) != Some("tok-a")));

    // Remove workspace override -> falls back to user override.
    assert!(registry
        .remove_scoped_override(
            "plugin:demo",
            &SettingsScopeKey::Workspace {
                tenant_id: "t-a".into(),
                workspace_id: "w-1".into(),
            },
        )
        .unwrap());
    let after_remove = registry
        .resolve_scoped(
            "plugin:demo",
            &SettingsLookupContext {
                tenant_id: Some("t-a".into()),
                user_id: Some("u-1".into()),
                workspace_id: Some("w-1".into()),
            },
        )
        .unwrap();
    assert_eq!(after_remove["theme"], "user-1");

    // Merge helper handles deep objects and scalar replacement.
    let mut base = json!({ "a": { "x": 1, "y": 2 }, "k": "old" });
    merge_json_overlay(&mut base, &json!({ "a": { "y": 9, "z": 3 }, "k": "new" }));
    assert_eq!(base, json!({ "a": { "x": 1, "y": 9, "z": 3 }, "k": "new" }));

    // EffectStack dispose cleans up namespace & overrides.
    futures::executor::block_on(effects.dispose());
    assert!(registry
        .resolve_scoped("plugin:demo", &SettingsLookupContext::default())
        .is_none());
}

#[test]
fn scope_segment_rejects_leading_trailing_whitespace_and_validate_candidate_runs_validators() {
    let registry = SettingsRegistry::new();
    let effects = EffectStack::new();
    let spec = SettingsNamespaceSpec {
        namespace: "plugin:strict".into(),
        title: "Strict".into(),
        description: String::new(),
        json_schema: json!({
            "type": "object",
            "properties": { "mode": { "type": "string" } }
        }),
        default_value: json!({ "mode": "safe" }),
        secret_fields: vec![],
    };
    registry.register(spec, &effects);
    registry
        .register_validator("plugin:strict", &effects, |val| {
            if val.get("mode").and_then(|v| v.as_str()) == Some("forbidden") {
                return Err("forbidden mode rejected by validator".into());
            }
            Ok(())
        })
        .unwrap();

    // Leading/trailing whitespace in scope segments is rejected fail-closed.
    assert!(registry
        .set_scoped_override(
            "plugin:strict",
            SettingsScopeKey::Tenant {
                tenant_id: " t1 ".into(),
            },
            json!({ "mode": "safe" }),
        )
        .is_err());

    // validate_candidate rejects both schema errors and pre-commit validator failures without mutating live state.
    assert!(registry
        .validate_candidate("plugin:strict", &json!({ "mode": 42 }))
        .is_err());
    assert!(registry
        .validate_candidate("plugin:strict", &json!({ "mode": "forbidden" }))
        .unwrap_err()
        .contains("forbidden mode"));
    assert_eq!(registry.get_raw("plugin:strict").unwrap()["mode"], "safe");

    // Unmounted namespace returns Ok(()) from validate_candidate.
    assert!(registry
        .validate_candidate("plugin:unmounted", &json!({ "mode": "forbidden" }))
        .is_ok());

    futures::executor::block_on(effects.dispose());
}
