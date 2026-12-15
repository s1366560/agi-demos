use std::sync::{Arc, Mutex};

use agistack_runtime::{
    EffectStack, SettingsLookupContext, SettingsNamespaceSpec, SettingsRegistry, SettingsScopeKey,
};
use futures::executor::block_on;
use serde_json::json;

const NS: &str = "plugin:connector";

fn spec() -> SettingsNamespaceSpec {
    SettingsNamespaceSpec {
        namespace: NS.into(),
        title: "Connector".into(),
        description: String::new(),
        json_schema: json!({"type":"object","required":["name"]}),
        default_value: json!({"name":"default"}),
        secret_fields: vec!["private".into()],
    }
}

#[test]
fn restore_revalidates_all_layers_then_notifies_only_new_subscribers() {
    let registry = SettingsRegistry::new();
    assert!(registry.snapshot_live(NS).unwrap().is_none());
    let old = EffectStack::new();
    let cell = registry.register(spec(), &old);
    let base = json!({"name":"live","private":"test-only"});
    registry.update(NS, base.clone()).unwrap();
    let key = SettingsScopeKey::Tenant {
        tenant_id: "a".into(),
    };
    registry
        .set_scoped_override(NS, key, json!({"name":"scoped"}))
        .unwrap();
    cell.subscribe(&old, |_| panic!("old listener invoked"));
    registry
        .register_validator(NS, &old, |_| Err("old validator invoked".into()))
        .unwrap();
    let snapshot = registry.snapshot_live(NS).unwrap().unwrap();
    assert!(registry.restore_live(&snapshot).is_err());
    block_on(old.dispose());
    assert!(registry.restore_live(&snapshot).is_err());

    let new = EffectStack::new();
    let fresh = registry.register(spec(), &new);
    let checks = EffectStack::new();
    let lookup = registry.clone();
    registry
        .register_validator(NS, &checks, move |candidate| {
            assert_eq!(lookup.revision(NS), Some(1));
            if candidate["name"] == "scoped" {
                Err("denied".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
    let observed = Arc::new(Mutex::new(Vec::new()));
    let values = observed.clone();
    let lookup = registry.clone();
    fresh.subscribe(&new, move |v| {
        let ctx = SettingsLookupContext {
            tenant_id: Some("a".into()),
            ..Default::default()
        };
        assert_eq!(lookup.revision(NS), Some(3));
        assert_eq!(lookup.resolve_scoped(NS, &ctx).unwrap()["name"], "scoped");
        values.lock().unwrap().push(v.clone());
    });
    assert!(registry.restore_live(&snapshot).is_err());
    assert_eq!(registry.revision(NS), Some(1));
    assert!(registry.list_scoped_overrides(NS).is_empty());
    assert_eq!(registry.get_raw(NS), Some(spec().default_value));
    assert!(observed.lock().unwrap().is_empty());
    block_on(checks.dispose());
    registry.restore_live(&snapshot).unwrap();
    assert_eq!(registry.get_raw(NS), Some(base.clone()));
    assert_eq!(registry.get_redacted(NS).unwrap()["private"], "[REDACTED]");
    assert_eq!(*observed.lock().unwrap(), vec![base]);
    assert!(registry.restore_live(&snapshot).is_err());
    block_on(new.dispose());
}

#[test]
fn snapshot_rejects_other_registry_spec_and_newer_edits() {
    let registry = SettingsRegistry::new();
    let old = EffectStack::new();
    registry.register(spec(), &old);
    registry.update(NS, json!({"name":"earlier"})).unwrap();
    let snapshot = registry.snapshot_live(NS).unwrap().unwrap();
    block_on(old.dispose());
    let other = SettingsRegistry::new();
    let scope = EffectStack::new();
    other.register(spec(), &scope);
    assert!(other.restore_live(&snapshot).is_err());
    registry.register(
        SettingsNamespaceSpec {
            title: "Other".into(),
            ..spec()
        },
        &scope,
    );
    assert!(registry.restore_live(&snapshot).is_err());
    block_on(scope.dispose());
    let new = EffectStack::new();
    registry.register(spec(), &new);
    registry.update(NS, json!({"name":"newer"})).unwrap();
    assert!(registry.restore_live(&snapshot).is_err());
    assert_eq!(registry.get_raw(NS).unwrap()["name"], "newer");
    block_on(new.dispose());
}

#[test]
fn replacement_during_validation_cannot_receive_a_previous_rows_settings() {
    let registry = SettingsRegistry::new();
    let old = EffectStack::new();
    registry.register(spec(), &old);
    registry.update(NS, json!({"name":"earlier"})).unwrap();
    let snapshot = registry.snapshot_live(NS).unwrap().unwrap();
    block_on(old.dispose());
    let new = EffectStack::new();
    registry.register(spec(), &new);
    let replacement = EffectStack::new();
    let target = replacement.clone();
    let lookup = registry.clone();
    registry
        .register_validator(NS, &new, move |_| {
            lookup.register(spec(), &target);
            Ok(())
        })
        .unwrap();
    assert!(registry.restore_live(&snapshot).is_err());
    block_on(new.dispose());
    assert_eq!(registry.get_raw(NS), Some(spec().default_value));
    block_on(replacement.dispose());
}
