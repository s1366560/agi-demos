use super::*;
use agistack_runtime::{PluginRuntimeKind, PluginUiRenderer};

fn releases() -> (PluginManifestV2, PluginManifestV2) {
    let mut base = PluginManifestV2::new(
        "test.notes",
        "Notes",
        "1.0.0",
        PluginRuntimeKind::WasmModule,
    );
    base.runtime.parallel = true;
    base.assets.ui_dir = Some("ui".into());
    base.permissions.required = vec![
        "event:request:host.service.notes".into(),
        "ui:client_module".into(),
        "ui:slot:workspace.resources".into(),
    ];
    base.ui.slots = serde_json::from_value(json!([{
        "slot":"workspace.resources", "id":"notes", "title":"Notes", "renderer":"client_module",
        "entry":"ui/client.mjs", "export_name":"NotesPanel"
    }]))
    .unwrap();
    let mut next = base.clone();
    next.version = "1.0.1".into();
    next.permissions.required.push("ui:view".into());
    next.ui.settings_view = serde_json::from_value(json!({
        "id":"notes", "title":"Notes", "nav_group":"settings",
        "renderer":"client_module", "entry":"ui/client.mjs"
    }))
    .unwrap();
    (base, next)
}

#[test]
fn adding_settings_requires_approval_and_removal_requires_the_saved_release() {
    let (base, next) = releases();
    assert!(settings_transition(&base, &next, &["ui:view"], false));
    assert!(!settings_transition(&base, &next, &[], false));
    assert!(!settings_transition(&base, &next, &["other"], true));
    assert!(!settings_transition(&next, &base, &["ui:view"], false));
    assert!(settings_transition(&next, &base, &[], true));
    // A second rollback may restore the newer release, with fresh consent.
    assert!(settings_transition(&base, &next, &["ui:view"], true));
}

#[test]
fn both_directions_preserve_the_existing_service_and_slot() {
    let (base, next) = releases();
    let denied = |other: PluginManifestV2| {
        assert!(!settings_transition(&base, &other, &["ui:view"], false));
        assert!(!settings_transition(&other, &base, &[], true));
    };
    let mut changed = next.clone();
    changed.permissions.required[0] = "event:request:host.service.other".into();
    denied(changed);
    let mut changed = next.clone();
    changed.runtime.parallel = false;
    denied(changed);
    let mut changed = next.clone();
    changed.permissions.required.retain(|p| p != "ui:view");
    denied(changed);
    let mut changed = next.clone();
    changed.ui.settings_view.as_mut().unwrap().entry = Some("ui/other.mjs".into());
    denied(changed);
    let mut changed = next.clone();
    changed.ui.settings_view.as_mut().unwrap().renderer = PluginUiRenderer::SandboxIframe;
    denied(changed);
    let mut changed = next.clone();
    changed.ui.slots[0].export_name = Some("Changed".into());
    denied(changed);
    let mut changed = next.clone();
    changed.ui.slots.clear();
    denied(changed);
    let mut changed = next.clone();
    changed.ui.external_imports.push("other".into());
    denied(changed);
    let mut changed = next;
    changed
        .ui
        .views
        .push(changed.ui.settings_view.clone().unwrap());
    denied(changed);
}
