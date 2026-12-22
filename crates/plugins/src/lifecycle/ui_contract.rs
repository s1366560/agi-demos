use agistack_runtime::PluginUiSpec;

/// A sidebar group only places a view in the host navigation. Keep settings,
/// bindings and every other signed field identical for existing UI leases.
pub(super) fn same_ui_contract(before: &PluginUiSpec, after: &PluginUiSpec) -> bool {
    if before == after {
        return true;
    }
    let mut normalized = after.clone();
    for (view, old) in normalized.views.iter_mut().zip(&before.views) {
        view.nav_group.clone_from(&old.nav_group);
    }
    &normalized == before
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn chat() -> PluginUiSpec {
        serde_json::from_value(json!({
            "views": [{
                "id": "chat", "title": "Chat", "nav_group": "workspace",
                "renderer": "client_module", "entry": "ui/client.mjs"
            }],
            "settings_view": {"id": "configuration", "title": "Settings", "nav_group": "settings"}
        }))
        .unwrap()
    }

    #[test]
    fn regrouping_a_view_is_compatible_for_update_and_rollback() {
        let before = chat();
        let mut after = before.clone();
        after.views[0].nav_group = "work".into();
        assert!(same_ui_contract(&before, &after));
        assert!(same_ui_contract(&after, &before));
    }

    #[test]
    fn regrouping_does_not_mask_changes_to_entry_points_or_settings() {
        let before = chat();
        let mut after = before.clone();
        after.views[0].nav_group = "work".into();
        let reject = |change: fn(&mut PluginUiSpec)| {
            let mut changed = after.clone();
            change(&mut changed);
            assert!(!same_ui_contract(&before, &changed));
            assert!(!same_ui_contract(&changed, &before));
        };
        reject(|ui| ui.views[0].entry = Some("ui/other.mjs".into()));
        reject(|ui| ui.views[0].id = "other".into());
        reject(|ui| ui.views[0].renderer = agistack_runtime::PluginUiRenderer::SandboxIframe);
        reject(|ui| ui.views.clear());
        reject(|ui| ui.settings_view.as_mut().unwrap().nav_group = "work".into());
        reject(|ui| ui.external_imports.push("other".into()));
    }
}
