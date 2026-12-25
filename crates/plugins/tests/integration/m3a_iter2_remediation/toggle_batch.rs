use super::*;

const C: &str = "demo.third";
const INVALID: &str = "plugin_manager/invalid_batch";
const MISSING: &str = "plugin_manager/missing_dependency";

async fn boot_chain(profile: &Profile) -> Arc<PluginManager> {
    let pm = profile.manager();
    for (id, topic, dep) in [
        (A, "demo.rpc", None),
        (B, "", Some("event:demo.rpc")),
        (C, "", Some("cap:demo.second")),
    ] {
        pm.register_native_plugin(Arc::new(EventProviderFactory { id, topic, dep }));
    }
    pm.bootstrap_all(&[]).await;
    pm
}

fn batch(ids: &[&str], enabled: bool) -> Vec<(String, bool)> {
    ids.iter().map(|id| ((*id).into(), enabled)).collect()
}

#[tokio::test]
async fn explicit_batch_sorts_both_directions_and_commits_once_per_restartable_change() {
    let profile = Profile::new();
    let pm = boot_chain(&profile).await;
    let disable = batch(&[A, C, B], false);
    let enable = batch(&[C, B, A], true);
    assert_eq!(pm.toggle_plugins_at_revision(disable, 0).await.unwrap(), 1);
    assert!(!pm.kernel().events().has_handler("demo.rpc"));
    let (plugins, revision) = pm.list_plugins_versioned().await.unwrap();
    assert_eq!(revision, 1);
    assert!(plugins.iter().all(|view| !view.enabled));
    let disabled = std::fs::read(profile.path()).unwrap();
    assert_eq!(
        pm.toggle_plugins_at_revision(enable.clone(), 0)
            .await
            .unwrap_err(),
        CONFLICT
    );
    assert_eq!(
        pm.toggle_plugins_at_revision(batch(&[B, C], true), 1)
            .await
            .unwrap_err(),
        MISSING
    );
    assert_eq!(std::fs::read(profile.path()).unwrap(), disabled);
    pm.kernel().dispose().await;

    let pm = boot_chain(&profile).await;
    assert!(pm.list_plugins().await.iter().all(|view| !view.enabled));
    assert_eq!(pm.toggle_plugins_at_revision(enable, 1).await.unwrap(), 2);
    assert!(pm.kernel().events().has_handler("demo.rpc"));
    assert!(pm.list_plugins().await.iter().all(|view| view.enabled));
    let patch: Value = serde_yaml::from_slice(&std::fs::read(profile.path()).unwrap()).unwrap();
    assert_eq!(patch["rows"], json!({}));
    assert_eq!(patch["revision"], 2);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn invalid_or_incomplete_batch_rejects_before_unloading_or_mutating_the_patch() {
    let profile = Profile::new();
    let pm = boot_chain(&profile).await;
    for changes in [
        vec![],
        vec![(A.into(), true), (A.into(), false)],
        batch(&[A, B, C, "missing"], false),
        batch(&["../bad"], true),
    ] {
        assert_eq!(
            pm.toggle_plugins_at_revision(changes, 0).await.unwrap_err(),
            INVALID
        );
    }
    for subset in [vec![A], vec![A, B], vec![B], vec![A, C]] {
        assert_eq!(
            pm.toggle_plugins_at_revision(batch(&subset, false), 0)
                .await
                .unwrap_err(),
            MISSING
        );
    }
    assert_eq!(pm.patch_revision().unwrap(), 0);
    assert!(!profile.path().exists());
    assert!(pm.kernel().events().has_handler("demo.rpc"));
    assert!(pm.list_plugins().await.iter().all(|view| view.enabled));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn batch_activation_timeout_and_disk_failure_restore_old_instances_and_remove_new_ones() {
    for fail_disk in [true, false] {
        let profile = Profile::new();
        let pm = profile.manager();
        for id in [A, C] {
            pm.register_native_plugin(Arc::new(RejectingValidatorFactory(id)));
        }
        pm.register_native_plugin(Arc::new(FailingActivation {
            block_patch: fail_disk.then(|| profile.path()),
        }));
        profile
            .vault
            .set_secret("default", C, "__host_cfg__.fieldA", "before")
            .await
            .unwrap();
        pm.bootstrap_all(&[C.into()]).await;
        // A running plugin can hold a value not yet saved to the profile.
        pm.runtime()
            .settings()
            .update("plugin:demo.third", config("before"))
            .unwrap();
        let before = pm
            .runtime()
            .settings()
            .get_raw("plugin:demo.third")
            .unwrap();
        let observed = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let notifications = observed.clone();
        pm.kernel().events().subscribe(
            "observer",
            "host.plugin.*",
            "*",
            Arc::new(move |_| {
                notifications.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                Box::pin(async {})
            }),
            pm.runtime().effects(),
        );
        let changes = vec![(B.into(), true), (C.into(), false), (A.into(), true)];
        let error = pm.toggle_plugins_at_revision(changes, 0).await.unwrap_err();
        assert_eq!(
            observed.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "a reverted batch must not publish lifecycle events"
        );
        if fail_disk {
            assert_eq!(error, "CONFIG_SAVE_FAILED");
            std::fs::remove_dir(profile.path()).unwrap();
        } else {
            assert!(error.contains("timed out"), "{error}");
        }
        assert!(!profile.path().exists());
        assert_eq!(pm.patch_revision().unwrap(), 0);
        assert!(!pm.runtime().plugin_registry().is_active(A));
        assert!(!pm.runtime().plugin_registry().is_active(B));
        assert!(pm.runtime().plugin_registry().is_active(C));
        assert_eq!(
            pm.runtime()
                .settings()
                .get_raw("plugin:demo.third")
                .unwrap(),
            before
        );
        assert_eq!(before["fieldA"], "before");
        assert!(!pm.kernel().events().has_handler("demo.rpc"));
        assert!(pm.kernel().permissions().plugin_grants(B).is_empty());
        pm.kernel().dispose().await;
    }
}

#[tokio::test]
async fn batch_leaves_existing_instances_and_config_revisions_untouched() {
    let profile = Profile::new();
    let pm = profile.boot().await;
    let saved = pm.update_plugin_config(A, config("before")).await.unwrap();
    let namespace = "plugin:demo.first";
    pm.runtime()
        .settings()
        .update(namespace, config("live"))
        .unwrap();
    let live_revision = pm.runtime().settings().revision(namespace);
    let changes = vec![(B.into(), false), (A.into(), true)];
    assert_eq!(pm.toggle_plugins_at_revision(changes, 1).await.unwrap(), 2);
    assert_eq!(pm.runtime().settings().revision(namespace), live_revision);
    assert_eq!(
        pm.runtime().settings().get_raw(namespace).unwrap()["fieldA"],
        "live"
    );
    assert_eq!(
        pm.get_plugin_config_versioned(A).await.unwrap().revision,
        saved.revision
    );
    assert_eq!(
        profile
            .vault
            .get_direct("default", A, "__host_cfg__.fieldA")
            .as_deref(),
        Some("before")
    );
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn invalid_saved_grants_or_config_fail_preflight_before_stopping_any_fiber() {
    for (field, expected) in [
        (
            "granted_permissions: ['*']",
            "plugin_manager/undeclared_grant",
        ),
        (
            "config: {plainField: false}",
            "plugin_manager/invalid_config",
        ),
    ] {
        let profile = Profile::new();
        let old = format!("plugins:\n  {B}:\n    enabled: false\n    {field}\n");
        std::fs::write(profile.path(), &old).unwrap();
        let pm = profile.boot().await;
        let namespace = "plugin:demo.first";
        pm.runtime()
            .settings()
            .update(namespace, config("live"))
            .unwrap();
        let changes = vec![(A.into(), false), (B.into(), true)];
        assert_eq!(
            pm.toggle_plugins_at_revision(changes, 0).await.unwrap_err(),
            expected
        );
        assert_eq!(pm.patch_revision().unwrap(), 0);
        assert_eq!(std::fs::read_to_string(profile.path()).unwrap(), old);
        assert_eq!(
            pm.runtime().settings().get_raw(namespace).unwrap()["fieldA"],
            "live"
        );
        assert!(!pm.runtime().plugin_registry().is_active(B));
        pm.kernel().dispose().await;
    }
}

#[tokio::test]
async fn mixed_reload_keeps_event_and_capability_dependents_live() {
    use agistack_plugins::manager::PluginRowChange;
    let profile = Profile::new();
    let pm = boot_chain(&profile).await;
    let observed = observe_changes(&pm);
    let changes = vec![
        PluginRowChange {
            row_id: A.into(),
            granted_permissions: Some(vec!["event:handle:demo.rpc".into()]),
            ..Default::default()
        },
        PluginRowChange {
            row_id: B.into(),
            config: Some(json!({"label":"changed"})),
            expected_revision: Some(1),
            ..Default::default()
        },
    ];
    assert_eq!(
        pm.apply_profile_patch_at_revision(changes, 0)
            .await
            .unwrap(),
        1
    );
    assert!(pm.kernel().events().has_handler("demo.rpc"));
    assert!(pm.list_plugins().await.iter().all(|row| row.enabled));
    assert_eq!(pm.get_plugin_config_versioned(B).await.unwrap().revision, 2);
    assert_eq!(pm.get_plugin_config(B).await.unwrap()["label"], "changed");
    assert_eq!(*observed.lock().unwrap(), [1; 6]);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn mixed_disk_failure_does_not_publish_settings_vault_or_lifecycle_events() {
    use agistack_plugins::manager::PluginRowChange;
    let profile = Profile::new();
    let pm = profile.manager();
    pm.register_native_plugin(Arc::new(RejectingValidatorFactory(A)));
    pm.register_native_plugin(Arc::new(FailingActivation {
        block_patch: Some(profile.path()),
    }));
    profile
        .vault
        .set_secret("default", A, "__host_cfg__.fieldA", "before")
        .await
        .unwrap();
    pm.bootstrap_all(&[A.into()]).await;
    let observed = observe_changes(&pm);
    let ns = "plugin:demo.first";
    let settings = pm.runtime().settings();
    settings.update(ns, config("volatile")).unwrap();
    let live = settings.revision(ns);
    let changes = vec![
        PluginRowChange {
            row_id: B.into(),
            enabled: Some(true),
            ..Default::default()
        },
        PluginRowChange {
            row_id: A.into(),
            config: Some(config("candidate")),
            expected_revision: Some(1),
            ..Default::default()
        },
    ];
    assert_eq!(
        pm.apply_profile_patch_at_revision(changes, 0)
            .await
            .unwrap_err(),
        "CONFIG_SAVE_FAILED"
    );
    std::fs::remove_dir(profile.path()).unwrap();
    assert!(!pm.kernel().events().has_handler("demo.rpc"));
    assert!(!pm.runtime().plugin_registry().is_active(B));
    assert_eq!(settings.get_raw(ns), Some(config("volatile")));
    assert_eq!(settings.revision(ns), live);
    assert!(observed.lock().unwrap().is_empty());
    assert_eq!(pm.patch_revision().unwrap(), 0);
    assert_eq!(pm.get_plugin_config_versioned(A).await.unwrap().revision, 1);
    assert_eq!(
        profile
            .vault
            .get_direct("default", A, "__host_cfg__.fieldA")
            .as_deref(),
        Some("before")
    );
    assert!(!profile.path().with_extension("cleanup").exists());
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn batch_rejects_original_plugin_writes_during_a_failed_replacement() {
    use agistack_plugins::manager::PluginRowChange;
    use tokio::sync::Notify;

    #[derive(Clone, Default)]
    struct Reload {
        original: Arc<RwLock<Option<ScopedHostApi>>>,
        entered: Arc<Notify>,
        resume: Arc<Notify>,
    }
    impl PluginFactory for Reload {
        fn manifest(&self) -> PluginManifestV2 {
            RejectingValidatorFactory(A).manifest()
        }
        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            Arc::new(self.clone())
        }
    }

    #[async_trait]
    impl ZeroPrivilegePlugin for Reload {
        fn manifest(&self) -> PluginManifestV2 {
            PluginFactory::manifest(self)
        }
        async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
            {
                let mut original = self.original.write().unwrap();
                if original.is_none() {
                    *original = Some(host.clone());
                    return Ok(());
                }
            }
            self.entered.notify_one();
            self.resume.notified().await;
            Err(RuntimeError::Other("reject the staged instance".into()))
        }
    }

    let profile = Profile::new();
    let pm = profile.manager();
    let reload = Reload::default();
    pm.register_native_plugin(Arc::new(reload.clone()));
    pm.bootstrap_all(&[A.into()]).await;
    let original = reload.original.read().unwrap().clone().unwrap();
    let revision = original.settings_update(config("before")).unwrap();
    let changes = vec![PluginRowChange {
        row_id: A.into(),
        config: Some(config("candidate")),
        expected_revision: Some(1),
        ..Default::default()
    }];
    let mut patch = Box::pin(pm.apply_profile_patch_at_revision(changes, 0));
    tokio::select! {
        _ = reload.entered.notified()=>{},
        result= &mut patch => panic!("batch returned before activation: {result:?}"),
    }
    assert!(original.settings_update(config("lost")).is_err());
    assert_eq!(original.settings_get(), config("before"));
    reload.resume.notify_one();
    assert!(patch.await.is_err());
    assert_eq!(pm.patch_revision().unwrap(), 0);
    assert_eq!(
        original.settings_update(config("after")).unwrap(),
        revision + 1
    );
    assert_eq!(original.settings_get(), config("after"));
    pm.kernel().dispose().await;
}
