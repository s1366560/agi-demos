use super::*;
use agistack_plugins::manager::{PluginRowChange, PluginRowOp};

const NEW: &str = "demo.replacement";

fn changes() -> Vec<PluginRowChange> {
    vec![
        PluginRowChange {
            row_id: PACKAGE.into(),
            config: Some(json!({"first":"base-value"})),
            expected_revision: Some(1),
            granted_permissions: Some(vec![]),
            ..Default::default()
        },
        PluginRowChange {
            row_id: NEW.into(),
            op: PluginRowOp::Insert,
            plugin_id: Some(PACKAGE.into()),
            config: Some(json!({"first":"new-value"})),
            enabled: Some(true),
            ..Default::default()
        },
        PluginRowChange {
            row_id: ROW.into(),
            op: PluginRowOp::Remove,
            ..Default::default()
        },
    ]
}

fn verify_committed(pm: &PluginManager) {
    assert_eq!(pm.patch_revision().unwrap(), 4);
    assert!(pm.runtime().plugin_registry().is_active(NEW));
    assert!(!pm.runtime().plugin_registry().is_active(ROW));
    assert!(pm.kernel().permissions().plugin_grants(PACKAGE).is_empty());
    for (id, expected) in [(PACKAGE, "base-value"), (NEW, "new-value")] {
        assert_eq!(
            pm.runtime()
                .settings()
                .get_raw(&format!("plugin:{id}"))
                .unwrap()["first"],
            expected
        );
    }
}

#[tokio::test]
async fn mixed_rows_commit_one_revision_and_recover_both_sides_of_rename() {
    for committed in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let vault = Arc::new(TestVault::default());
        let (pm, _) = prepare(dir.path(), &vault).await;
        let path = dir.path().join("profiles/desktop/profile.patch.yaml");
        let old_patch = std::fs::read(&path).unwrap();
        let old_values = vault.entries.lock().unwrap().clone();
        *vault.fail_once.lock().unwrap() = Some("__host_cfg_remove".into());
        assert_eq!(
            pm.apply_profile_patch_at_revision(changes(), 3)
                .await
                .unwrap_err(),
            "CONFIG_RECOVERY_PENDING"
        );
        verify_committed(&pm);
        let saved = std::fs::read_to_string(&path).unwrap();
        for secret in ["new-value", "base-value", "[REDACTED]"] {
            assert!(!saved.contains(secret));
        }
        pm.kernel().dispose().await;

        if !committed {
            // Simulate interruption just before atomic profile replacement.
            std::fs::write(&path, old_patch).unwrap();
        }
        let pm = boot(dir.path(), vault.clone()).await;
        if committed {
            verify_committed(&pm);
            assert_eq!(vault.entries.lock().unwrap().len(), 2);
            assert_eq!(
                pm.update_plugin_config_checked(NEW, json!({}), Some(1))
                    .await
                    .unwrap_err(),
                "CONFIG_CONFLICT"
            );
        } else {
            assert!(pm.runtime().plugin_registry().is_active(ROW));
            assert!(!pm.runtime().plugin_registry().is_active(NEW));
            assert_eq!(pm.patch_revision().unwrap(), 3);
            assert_eq!(*vault.entries.lock().unwrap(), old_values);
        }
        pm.kernel().dispose().await;
    }
}

#[tokio::test]
async fn mixed_preflight_and_partial_vault_failure_leave_before_image_intact() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(TestVault::default());
    let (pm, _) = prepare(dir.path(), &vault).await;
    let path = dir.path().join("profiles/desktop/profile.patch.yaml");
    let old_patch = std::fs::read(&path).unwrap();
    let old_values = vault.entries.lock().unwrap().clone();
    let mut stale = changes();
    stale[1].expected_revision = Some(2);
    let mut malformed = changes();
    malformed[1].config = Some(json!({"first":123}));
    let mut duplicate = changes();
    duplicate.push(duplicate[0].clone());
    let mut grants = changes();
    grants[1].granted_permissions = Some(vec!["storage:unknown".into()]);
    *vault.fail_once.lock().unwrap() = Some(SECOND.into());
    for (input, revision, expected) in [
        (changes(), 2, "plugin_manager/revision_conflict"),
        (stale, 3, "CONFIG_CONFLICT"),
        (malformed, 3, "plugin_manager/invalid_config"),
        (duplicate, 3, "plugin_manager/invalid_batch"),
        (grants, 3, "plugin_manager/undeclared_grant"),
        (changes(), 3, "CONFIG_VAULT_ERROR"),
    ] {
        assert_eq!(
            pm.apply_profile_patch_at_revision(input, revision)
                .await
                .unwrap_err(),
            expected
        );
        assert_eq!(std::fs::read(&path).unwrap(), old_patch);
        assert_eq!(*vault.entries.lock().unwrap(), old_values);
        assert!(pm.runtime().plugin_registry().is_active(ROW));
        assert!(!pm.runtime().plugin_registry().is_active(NEW));
        assert!(!pm.kernel().permissions().plugin_grants(PACKAGE).is_empty());
        assert_eq!(pm.patch_revision().unwrap(), 3);
    }
    assert_eq!(
        pm.apply_profile_patch_at_revision(changes(), 3)
            .await
            .unwrap(),
        4
    );
    verify_committed(&pm);
    pm.kernel().dispose().await;
}
