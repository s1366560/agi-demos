use super::*;
use agistack_plugins::ProfilePatchFile;

const A: &str = "demo.first";
const B: &str = "demo.second";
const CONFLICT: &str = "plugin_manager/revision_conflict";

struct Profile {
    root: PathBuf,
    vault: Arc<InMemorySecretPort>,
}

impl Profile {
    fn new() -> Self {
        let root = make_temp_dir("profile-patch");
        std::fs::create_dir_all(root.join("profiles/desktop")).unwrap();
        Self {
            root,
            vault: Arc::new(InMemorySecretPort::default()),
        }
    }

    fn path(&self) -> PathBuf {
        self.root.join("profiles/desktop/profile.patch.yaml")
    }

    fn manager(&self) -> Arc<PluginManager> {
        let kernel = HostKernel::new("desktop");
        kernel.attach_secret_port(self.vault.clone());
        PluginManager::new(
            "desktop",
            &self.root,
            kernel,
            Arc::new(WasmtimePtcRuntime::new()),
        )
    }

    async fn boot(&self) -> Arc<PluginManager> {
        let pm = self.manager();
        for id in [A, B] {
            pm.register_native_plugin(Arc::new(RejectingValidatorFactory(id)));
        }
        pm.bootstrap_all(&[]).await;
        pm
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn config(label: &str) -> Value {
    json!({"fieldA":label, "fieldB":"", "plainField":"changed"})
}

fn observe_changes(pm: &Arc<PluginManager>) -> Arc<std::sync::Mutex<Vec<u64>>> {
    let revisions = Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = revisions.clone();
    let weak = Arc::downgrade(pm);
    pm.kernel().events().subscribe(
        "observer",
        "host.plugin.*",
        "*",
        Arc::new(move |_| {
            let revision = weak.upgrade().unwrap().patch_revision().unwrap();
            subscriber.lock().unwrap().push(revision);
            Box::pin(async {})
        }),
        pm.runtime().effects(),
    );
    revisions
}

#[tokio::test]
async fn permission_reload_preserves_the_live_settings_of_the_same_row() {
    let profile = Profile::new();
    let pm = profile.boot().await;
    let settings = pm.runtime().settings();
    let ns = "plugin:demo.first";
    settings.update(ns, config("live")).unwrap();
    let revision = settings.revision(ns);
    let observed = observe_changes(&pm);
    pm.update_plugin_permissions_at_revision(A, vec![], Some(0))
        .await
        .unwrap();
    assert_eq!(settings.get_raw(ns).unwrap(), config("live"));
    assert_eq!(settings.revision(ns), revision);
    assert_eq!(*observed.lock().unwrap(), [1, 1]);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn late_write_failure_after_grant_reload_can_restore_the_same_row_twice() {
    use agistack_runtime::SettingsScopeKey;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct BlockOnReload(PathBuf, AtomicUsize);
    impl PluginFactory for BlockOnReload {
        fn manifest(&self) -> PluginManifestV2 {
            RejectingValidatorFactory(A).manifest()
        }

        fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
            if self.1.fetch_add(1, Ordering::Relaxed) == 1 {
                std::fs::create_dir(&self.0).unwrap();
            }
            RejectingValidatorFactory(A).build()
        }
    }

    let profile = Profile::new();
    let pm = profile.manager();
    pm.register_native_plugin(Arc::new(BlockOnReload(profile.path(), AtomicUsize::new(0))));
    pm.bootstrap_all(&[]).await;
    let observed = observe_changes(&pm);
    let settings = pm.runtime().settings();
    let ns = "plugin:demo.first";
    settings.update(ns, config("live")).unwrap();
    let key = SettingsScopeKey::Tenant {
        tenant_id: "first".into(),
    };
    settings
        .set_scoped_override(ns, key, json!({"plainField":"local"}))
        .unwrap();
    let overrides = settings.list_scoped_overrides(ns);
    let revision = settings.revision(ns);
    assert_eq!(
        pm.update_plugin_permissions_at_revision(A, vec![], Some(0))
            .await
            .unwrap_err(),
        "CONFIG_SAVE_FAILED"
    );
    std::fs::remove_dir(profile.path()).unwrap();
    assert_eq!(settings.get_raw(ns).unwrap(), config("live"));
    assert_eq!(settings.revision(ns), revision);
    assert_eq!(settings.list_scoped_overrides(ns), overrides);
    assert!(observed.lock().unwrap().is_empty());
    assert_eq!(pm.patch_revision().unwrap(), 0);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn v1_read_does_not_rewrite_and_legacy_writes_merge_into_v2() {
    let profile = Profile::new();
    let v1 = r#"# keep this file byte-for-byte until a successful edit
version: 1
plugins:
  demo.first:
    enabled: false
    source: local
    granted_permissions: []
    config: { plainField: previous }
    config_revision: 7
"#;
    std::fs::write(profile.path(), v1).unwrap();
    let pm = profile.boot().await;
    let (views, revision) = pm.list_plugins_versioned().await.unwrap();
    let first = views.iter().find(|v| v.id == A).unwrap();
    assert!(!first.enabled);
    assert_eq!(first.config_revision, 7);
    assert_eq!(first.config["plainField"], "previous");
    assert_eq!(revision, 0);
    assert_eq!(std::fs::read_to_string(profile.path()).unwrap(), v1);

    pm.toggle_plugin(B, false, false).await.unwrap();
    let written = pm
        .update_plugin_config_checked(A, config("private"), Some(7))
        .await
        .unwrap();
    assert_eq!(written.revision, 8);
    assert_eq!(pm.patch_revision().unwrap(), 2);
    let text = std::fs::read_to_string(profile.path()).unwrap();
    assert!(!text.contains("private"));
    let data: Value = serde_yaml::from_str(&text).unwrap();
    assert!(data.get("plugins").is_none());
    assert_eq!(data["version"], 2);
    assert_eq!(data["revision"], 2);
    assert_eq!(data["rows"][A]["granted_permissions"], json!([]));
    assert_eq!(data["rows"][A]["source"], "local");
    assert_eq!(data["rows"][A]["enabled"], false);
    assert_eq!(data["rows"][B]["enabled"], false);
    assert_eq!(data["rows"][A]["config_revision"], 8);
    pm.kernel().dispose().await;

    let pm = profile.boot().await;
    assert_eq!(pm.patch_revision().unwrap(), 2);
    assert_eq!(pm.get_plugin_config_versioned(A).await.unwrap(), written);
    assert_eq!(
        pm.update_plugin_config_at_revision(A, config("other"), Some(7), Some(2))
            .await
            .unwrap_err(),
        "CONFIG_CONFLICT"
    );
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn concurrent_distinct_rows_share_a_cas_and_stale_writers_never_touch_vault_or_runtime() {
    let profile = Profile::new();
    let pm = profile.boot().await;
    let save = |id| pm.update_plugin_config_at_revision(id, config(id), Some(1), Some(0));
    let (a, b) = tokio::join!(save(A), save(B));
    let (winner, loser, error) = match (a, b) {
        (Ok(_), Err(error)) => (A, B, error),
        (Err(error), Ok(_)) => (B, A, error),
        _ => panic!("exactly one conflicting update must commit"),
    };
    assert_eq!(error, CONFLICT);
    assert_eq!(pm.patch_revision().unwrap(), 1);
    let before = std::fs::read(profile.path()).unwrap();
    assert_eq!(
        profile
            .vault
            .get_direct("default", loser, "__host_cfg__.fieldA"),
        None
    );
    assert_eq!(
        profile
            .vault
            .get_direct("default", winner, "__host_cfg__.fieldA")
            .as_deref(),
        Some(winner)
    );
    // Recovery would read this malformed record and fail if CAS ran too late.
    use sha2::{Digest, Sha256};
    let key = format!("__host_cfg_undo_{:x}", Sha256::digest("desktop"));
    profile
        .vault
        .set_secret("default", loser, &key, "bad-record")
        .await
        .unwrap();
    assert_eq!(
        pm.update_plugin_config_at_revision(loser, config("stale"), None, Some(0))
            .await
            .unwrap_err(),
        CONFLICT
    );
    assert_eq!(
        pm.toggle_plugin_at_revision(loser, false, false, Some(0))
            .await
            .unwrap_err(),
        CONFLICT
    );
    assert_eq!(
        pm.update_plugin_permissions_at_revision(loser, vec![], Some(0))
            .await
            .unwrap_err(),
        CONFLICT
    );
    assert!(pm.runtime().plugin_registry().is_active(loser));
    assert_eq!(std::fs::read(profile.path()).unwrap(), before);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn unsupported_bundle_or_row_and_invalid_files_fail_closed_without_rewrite() {
    for raw in [
        "version: 2\nrevision: 12\nbundles: [{id: first}, {id: second}]\nrows: {}\n",
        "version: 2\nrevision: 3\nrows: {demo.second: {op: insert, plugin_id: demo.first, config: {value: 1}}}\n",
        "version: 3\nrows: {}\n",
        "version: 2\nrows: {",
    ] {
        let profile = Profile::new();
        std::fs::write(profile.path(), raw).unwrap();
        let pm = profile.boot().await;
        assert!(!pm.runtime().plugin_registry().is_active(B));
        assert!(pm.patch_revision().is_err());
        assert!(pm.update_plugin_config(A, config("blocked")).await.is_err());
        assert!(pm.toggle_plugin(B, true, false).await.is_err());
        assert_eq!(std::fs::read_to_string(profile.path()).unwrap(), raw);
        pm.kernel().dispose().await;
    }
}

#[test]
fn v2_roundtrip_preserves_distinct_instances_bundle_order_and_extensions() {
    let raw = json!({
        "version": 2,
        "revision": 7,
        "bundles": [{"id":"z"}, {"id":"a"}],
        "rows": {"custom": {"op":"insert","plugin_id":A,"tenant_id":"one","config":{"x":1}}},
        "profile_extension": true
    });
    let mut patch: ProfilePatchFile = serde_json::from_value(raw.clone()).unwrap();
    patch.set_enabled(B, false, true);
    let next = serde_json::to_value(patch).unwrap();
    assert_eq!(next["bundles"], raw["bundles"]);
    assert_eq!(next["rows"]["custom"], raw["rows"]["custom"]);
    assert_eq!(next["profile_extension"], true);
}

#[tokio::test]
async fn activation_failure_rolls_back_grants_children_and_patch_then_cascade_commits_once() {
    let profile = Profile::new();
    let pm = profile.manager();
    for (id, topic, dep) in [(A, "demo.rpc", None), (B, "", Some("event:demo.rpc"))] {
        pm.register_native_plugin(Arc::new(EventProviderFactory { id, topic, dep }));
    }
    pm.bootstrap_all(&[]).await;
    let observed = observe_changes(&pm);
    assert!(pm
        .update_plugin_permissions_at_revision(A, vec!["*".to_string()], Some(0))
        .await
        .is_err());
    assert_eq!(pm.patch_revision().unwrap(), 0);
    assert!(pm
        .update_plugin_permissions_at_revision(A, vec![], Some(0))
        .await
        .is_err());
    assert!(!profile.path().exists());
    assert!(observed.lock().unwrap().is_empty());
    assert_eq!(pm.patch_revision().unwrap(), 0);
    assert!(pm.kernel().events().has_handler("demo.rpc"));
    assert!(pm.runtime().plugin_registry().is_active(B));
    assert_eq!(
        pm.kernel().permissions().plugin_grants(A),
        ["event:handle:demo.rpc"]
    );

    pm.toggle_plugin_at_revision(A, false, true, Some(0))
        .await
        .unwrap();
    assert_eq!(pm.patch_revision().unwrap(), 1);
    assert!(!pm.runtime().plugin_registry().is_active(B));
    pm.toggle_plugin_at_revision(A, true, true, Some(1))
        .await
        .unwrap();
    assert_eq!(pm.patch_revision().unwrap(), 2);
    assert_eq!(*observed.lock().unwrap(), [1, 1, 2, 2]);
    assert!(pm.runtime().plugin_registry().is_active(B));
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn late_live_validator_failure_restores_exact_v1_bytes_and_vault_across_restart() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let profile = Profile::new();
    let original = "# v1, no version field\nplugins:\n  demo.first:\n    config_revision: 8\n    config: {plainField: before}\n";
    std::fs::write(profile.path(), original).unwrap();
    profile
        .vault
        .set_secret("default", A, "__host_cfg__.fieldA", "earlier")
        .await
        .unwrap();
    let pm = profile.boot().await;
    let effects = EffectStack::new();
    let calls = AtomicUsize::new(0);
    pm.runtime()
        .settings()
        .register_validator("plugin:demo.first", &effects, move |_| {
            // Allow preflight, then reject the live update after the patch rename.
            if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(())
            } else {
                Err("injected".into())
            }
        })
        .unwrap();
    let before = pm.get_plugin_config_with_patch_revision(A).await.unwrap();
    let error = pm
        .update_plugin_config_at_revision(A, config("late"), Some(8), Some(0))
        .await
        .unwrap_err();
    assert_eq!(error, "CONFIG_APPLY_FAILED");
    assert_eq!(std::fs::read_to_string(profile.path()).unwrap(), original);
    assert_eq!(
        pm.get_plugin_config_with_patch_revision(A).await.unwrap(),
        before
    );
    assert_eq!(
        profile
            .vault
            .get_direct("default", A, "__host_cfg__.fieldA")
            .as_deref(),
        Some("earlier")
    );
    effects.dispose().await;
    pm.kernel().dispose().await;
    let restarted = profile.boot().await;
    assert_eq!(
        restarted
            .get_plugin_config_with_patch_revision(A)
            .await
            .unwrap(),
        before
    );
    assert_eq!(
        restarted
            .runtime()
            .settings()
            .get_raw("plugin:demo.first")
            .unwrap()["fieldA"],
        "earlier"
    );
    restarted.kernel().dispose().await;
}

#[derive(Clone)]
struct FailingActivation {
    block_patch: Option<PathBuf>,
}

impl PluginFactory for FailingActivation {
    fn manifest(&self) -> PluginManifestV2 {
        ZeroPrivilegePlugin::manifest(self)
    }

    fn build(&self) -> Arc<dyn ZeroPrivilegePlugin> {
        Arc::new(self.clone())
    }
}

#[async_trait]
impl ZeroPrivilegePlugin for FailingActivation {
    fn manifest(&self) -> PluginManifestV2 {
        let mut manifest = EventProviderPlugin {
            id: B,
            topic: "demo.rpc",
            dep: Some(A),
        }
        .manifest();
        manifest.runtime.limits.max_wall_ms = Some(50);
        manifest
    }

    async fn activate(&self, host: &ScopedHostApi) -> RuntimeResult<()> {
        host.events_handle(
            "demo.rpc",
            Arc::new(|_| Box::pin(async { Ok(json!(true)) })),
        )?;
        if let Some(path) = &self.block_patch {
            std::fs::create_dir(path).unwrap();
            return Ok(());
        }
        std::future::pending().await
    }
}

#[tokio::test]
async fn late_disk_failure_or_activation_timeout_undo_cascade_registrations() {
    for fail_disk in [true, false] {
        let profile = Profile::new();
        let pm = profile.manager();
        pm.register_native_plugin(Arc::new(RejectingValidatorFactory(A)));
        pm.register_native_plugin(Arc::new(FailingActivation {
            block_patch: fail_disk.then(|| profile.path()),
        }));
        let observed = observe_changes(&pm);
        let error = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            pm.toggle_plugin_at_revision(A, true, true, Some(0)),
        )
        .await
        .unwrap()
        .unwrap_err();
        assert!(observed.lock().unwrap().is_empty());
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
        assert!(!pm.kernel().events().has_handler("demo.rpc"));
        assert!(pm.kernel().permissions().plugin_grants(B).is_empty());
        assert!(pm
            .runtime()
            .settings()
            .get_raw("plugin:demo.second")
            .is_none());
        pm.kernel().dispose().await;
    }
}

#[tokio::test]
async fn package_tasks_preserve_an_active_version_on_failure_and_advance_the_profile_once() {
    let profile = Profile::new();
    let pm = profile.manager();
    let observed = observe_changes(&pm);
    let src = profile.root.join("source");
    let mut manifest = json!({
        "schema_version": "2.0", "id": A, "name": "Example", "version": "1.0.0",
        "runtime": { "kind": "declarative" }
    });
    write_pkg(&src, manifest.clone(), "");
    let install = pm.enqueue_install(install_req(&src)).unwrap();
    assert_eq!(
        pm.tasks()
            .wait_for(&install.id, 10_000)
            .await
            .unwrap()
            .status,
        PluginTaskStatus::Done
    );
    assert_eq!(pm.patch_revision().unwrap(), 1);
    let previous = std::fs::read(profile.path()).unwrap();
    let settings = pm.runtime().settings();
    let ns = "plugin:demo.first";
    settings.update(ns, json!({"view":"live"})).unwrap();
    manifest["version"] = json!("2.0.0");
    manifest["dependencies"] = json!([{"target":"capability:missing", "optional":false}]);
    write_pkg(&src, manifest, "");
    let update = pm.enqueue_install(install_req(&src)).unwrap();
    assert_eq!(
        pm.tasks()
            .wait_for(&update.id, 10_000)
            .await
            .unwrap()
            .status,
        PluginTaskStatus::Failed
    );
    assert_eq!(pm.kernel().active_manifest(A).unwrap().version, "1.0.0");
    assert_eq!(std::fs::read(profile.path()).unwrap(), previous);
    assert_eq!(pm.patch_revision().unwrap(), 1);

    assert_eq!(*observed.lock().unwrap(), [1]);
    assert_eq!(settings.get_raw(ns).unwrap(), json!({"view":"live"}));
    let backup = profile.root.join("old.yaml");
    std::fs::rename(profile.path(), &backup).unwrap();
    std::fs::create_dir(profile.path()).unwrap();
    let blocked = pm.enqueue_uninstall(A).unwrap();
    assert_eq!(
        pm.tasks()
            .wait_for(&blocked.id, 10_000)
            .await
            .unwrap()
            .status,
        PluginTaskStatus::Failed
    );
    assert_eq!(pm.kernel().active_manifest(A).unwrap().version, "1.0.0");
    std::fs::remove_dir(profile.path()).unwrap();
    std::fs::rename(backup, profile.path()).unwrap();
    let uninstall = pm.enqueue_uninstall(A).unwrap();
    assert_eq!(
        pm.tasks()
            .wait_for(&uninstall.id, 10_000)
            .await
            .unwrap()
            .status,
        PluginTaskStatus::Done
    );
    assert!(pm.kernel().active_manifest(A).is_none());
    assert_eq!(*observed.lock().unwrap(), [1, 2]);
    assert_eq!(pm.patch_revision().unwrap(), 2);
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn stale_disk_contents_or_another_manager_cannot_overwrite_the_same_revision() {
    let profile = Profile::new();
    let pm = profile.boot().await;
    let other = profile.boot().await;
    let bytes = "version: 1\nplugins: {demo.second: {source: external}}\n";
    std::fs::write(profile.path(), bytes).unwrap();
    assert_eq!(
        pm.toggle_plugin(A, false, false).await.unwrap_err(),
        CONFLICT
    );
    assert_eq!(std::fs::read_to_string(profile.path()).unwrap(), bytes);
    assert!(pm.runtime().plugin_registry().is_active(A));
    std::fs::remove_file(profile.path()).unwrap();

    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(profile.path().with_extension("lock"))
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    assert_eq!(
        pm.toggle_plugin(A, false, false).await.unwrap_err(),
        CONFLICT
    );
    drop(lock);
    pm.toggle_plugin(A, false, false).await.unwrap();
    assert_eq!(
        other.toggle_plugin(B, false, false).await.unwrap_err(),
        CONFLICT
    );
    pm.kernel().dispose().await;
    other.kernel().dispose().await;
}

#[tokio::test]
async fn interrupted_publication_restores_previous_patch_before_secret_recovery_and_mount() {
    use sha2::{Digest, Sha256};
    let profile = Profile::new();
    let v1 =
        "# saved bytes\nplugins: {demo.first: {config_revision: 2, config: {plainField: old}}}\n";
    std::fs::write(profile.path().with_extension("rollback"), v1).unwrap();
    std::fs::write(profile.path(), "version: 2\nrevision: 1\nrows: {demo.first: {config_revision: 3, config: {plainField: rejected}}}\n").unwrap();
    let key = format!("__host_cfg_undo_{:x}", Sha256::digest("desktop"));
    let backup = json!({"revision":2, "values":[["__host_cfg__.fieldA","old"]]});
    profile
        .vault
        .set_secret("default", A, &key, &backup.to_string())
        .await
        .unwrap();
    profile
        .vault
        .set_secret("default", A, "__host_cfg__.fieldA", "rejected")
        .await
        .unwrap();
    let pm = profile.boot().await;
    assert_eq!(std::fs::read_to_string(profile.path()).unwrap(), v1);
    assert!(!profile.path().with_extension("rollback").exists());
    assert_eq!(profile.vault.get_direct("default", A, &key), None);
    let live = pm
        .runtime()
        .settings()
        .get_raw("plugin:demo.first")
        .unwrap();
    assert_eq!(live["fieldA"], "old");
    assert_eq!(live["plainField"], "old");
    pm.kernel().dispose().await;
}

#[tokio::test]
async fn rollback_io_error_leaves_undo_for_restart_and_blocks_later_writes() {
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};
    let profile = Profile::new();
    let pm = profile.boot().await;
    pm.update_plugin_config(A, config("prior")).await.unwrap();
    let original = std::fs::read(profile.path()).unwrap();
    let effects = EffectStack::new();
    let preflight = AtomicBool::new(true);
    let path = profile.path();
    pm.runtime()
        .settings()
        .register_validator("plugin:demo.first", &effects, move |_| {
            if preflight.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            Err("injected validator and rollback failure".into())
        })
        .unwrap();
    assert_eq!(
        pm.update_plugin_config(A, config("rejected"))
            .await
            .unwrap_err(),
        "CONFIG_RECOVERY_PENDING"
    );
    assert_eq!(
        pm.toggle_plugin(B, false, false).await.unwrap_err(),
        "CONFIG_RECOVERY_PENDING"
    );
    let key = format!("__host_cfg_undo_{:x}", Sha256::digest("desktop"));
    assert!(profile.vault.get_direct("default", A, &key).is_some());
    assert_eq!(
        std::fs::read(profile.path().with_extension("rollback")).unwrap(),
        original
    );
    assert!(pm.runtime().plugin_registry().is_active(B));
    effects.dispose().await;
    pm.kernel().dispose().await;

    std::fs::remove_dir(profile.path()).unwrap();
    let restarted = profile.boot().await;
    assert_eq!(std::fs::read(profile.path()).unwrap(), original);
    assert_eq!(profile.vault.get_direct("default", A, &key), None);
    assert_eq!(restarted.patch_revision().unwrap(), 1);
    assert_eq!(
        restarted
            .runtime()
            .settings()
            .get_raw("plugin:demo.first")
            .unwrap()["fieldA"],
        "prior"
    );
    restarted.kernel().dispose().await;
}

#[path = "toggle_batch.rs"]
mod toggle_batch;

#[tokio::test]
async fn ordered_bundles_override_the_profile_but_not_explicit_rows() {
    let profile = Profile::new();
    let body = r#"version: 2
revision: 8
bundles:
  - id: minimal
    rows:
      demo.first: {enabled: false}
      demo.second: {enabled: false}
  - id: coding
    rows:
      demo.first: {enabled: true}
rows:
  demo.first: {enabled: false}
"#;
    std::fs::write(profile.path(), body).unwrap();
    let pm = profile.boot().await;
    assert_eq!(pm.patch_revision().unwrap(), 8);
    for id in [A, B] {
        assert!(!pm.runtime().plugin_registry().is_active(id));
    }
    pm.toggle_plugin_at_revision(A, true, false, Some(8))
        .await
        .unwrap();
    pm.toggle_plugin_at_revision(B, true, false, Some(9))
        .await
        .unwrap();
    let data: Value = serde_yaml::from_slice(&std::fs::read(profile.path()).unwrap()).unwrap();
    assert_eq!(data["bundles"][1]["id"], "coding");
    assert!(data["rows"].get(A).is_none());
    assert_eq!(data["rows"][B]["enabled"], true);
    pm.kernel().dispose().await;
    let pm = profile.boot().await;
    for id in [A, B] {
        assert!(pm.runtime().plugin_registry().is_active(id));
    }
    pm.kernel().dispose().await;
}
