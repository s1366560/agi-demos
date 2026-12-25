use super::*;

async fn transition(root: &Path) -> (Arc<PluginManager>, PluginManifestV2) {
    let (pm, mut manifest) = trusted_installation(root).await;
    manifest.schema_version = "2.1".into();
    manifest.runtime.parallel = true;
    manifest.version = "1.1.0".into();
    let task = install(&pm, &publish(root, &manifest), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    (pm, manifest)
}

fn ledger(root: &Path) -> serde_json::Value {
    serde_json::from_slice(&fs::read(root.join("profiles/cloud/installed-versions.json")).unwrap())
        .unwrap()
}

#[tokio::test]
async fn parallel_releases_have_distinct_bytes_and_restore_only_the_default() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (pm, mut next) = transition(root).await;
    let first = ledger(root);
    let digest = first["packages"][ID]["sha256"].as_str().unwrap();
    let artifacts = root.join("profiles/cloud/artifacts");
    assert!(artifacts.join(digest).is_dir());
    assert!(first["parallel"][ID]["previous"].is_null());
    next.name = "Second build".into();
    let done = install(&pm, &publish(root, &next), false).await;
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let second = ledger(root);
    assert_ne!(second["packages"][ID]["sha256"], digest);
    assert_eq!(second["parallel"][ID]["previous"]["sha256"], digest);
    assert_eq!(
        second["parallel"][ID]["installation"],
        first["parallel"][ID]["installation"]
    );
    pm.kernel().dispose().await;
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    assert_eq!(
        restarted
            .kernel()
            .active_manifests()
            .into_iter()
            .find(|m| m.id == ID)
            .unwrap()
            .name,
        "Second build"
    );
    assert!(restarted.runtime().plugin_registry().is_active(ID));
}

#[tokio::test]
async fn prepared_third_release_waits_for_last_binding_and_old_requests_cannot_roll_back() {
    use agistack_runtime::{PrincipalContext, ScopePath};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    let first = pm.parallel_entry(ID).unwrap();
    let v1 = pm
        .kernel()
        .events()
        .bind_execution(&ScopePath::Global, &PrincipalContext::system())
        .unwrap();
    next.version = "2.0.0".into();
    let second = install(&pm, &publish(root, &next), false).await;
    assert_eq!(second.status, PluginTaskStatus::Done, "{second:?}");
    let current = pm.parallel_entry(ID).unwrap();
    assert!(pm.enqueue_rollback(ID, first.1).is_err());
    let before = ledger(root);
    next.version = "3.0.0".into();
    let archive = publish(root, &next);
    let busy = install(&pm, &archive, false).await;
    assert!(
        busy.error
            .as_deref()
            .unwrap()
            .contains("parallel_slots_busy"),
        "{busy:?}"
    );
    assert_eq!(ledger(root), before);
    assert_eq!(pm.parallel_entry(ID).unwrap(), current);
    let artifacts = root.join("profiles/cloud/artifacts");
    assert_eq!(fs::read_dir(&artifacts).unwrap().count(), 3);
    next.version = "4.0.0".into();
    let last = publish(root, &next);
    let busy = install(&pm, &last, false).await;
    assert!(busy.error.unwrap().contains("parallel_slots_busy"));
    assert_eq!(fs::read_dir(&artifacts).unwrap().count(), 3);
    assert_eq!(ledger(root), before);
    drop(v1);
    let published = install(&pm, &archive, false).await;
    assert_eq!(published.status, PluginTaskStatus::Done, "{published:?}");
    assert!(!artifacts.join(first.0).exists());
    assert_eq!(fs::read_dir(&artifacts).unwrap().count(), 2);
    fs::remove_file(&archive).unwrap();
    let rollback = pm
        .enqueue_rollback(ID, pm.parallel_entry(ID).unwrap().1)
        .unwrap();
    let result = pm.tasks().wait_for(&rollback.id, 10000).await.unwrap();
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
    let (digest, revision) = pm.parallel_entry(ID).unwrap();
    assert_eq!(digest, current.0);
    assert!(revision > current.1);
}

#[tokio::test]
async fn stale_permissions_missing_dependency_and_unmarked_rollback_keep_serving() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    let before = ledger(root);
    for scenario in ["permissions", "missing", "unmarked", "cycle"] {
        let mut bad = next.clone();
        match scenario {
            "permissions" => bad.permissions.required.push("storage:journal:self".into()),
            "unmarked" => bad.runtime.parallel = false,
            _ => bad
                .dependencies
                .push(agistack_runtime::PluginDependencySpec {
                    target: if scenario == "cycle" {
                        ID
                    } else {
                        "demo.unknown"
                    }
                    .to_owned(),
                    version_range: None,
                    optional: false,
                }),
        }
        let failed = install(&pm, &publish(root, &bad), false).await;
        assert_eq!(
            failed.status,
            PluginTaskStatus::Failed,
            "{scenario}: {failed:?}"
        );
        assert_eq!(ledger(root), before);
        assert_eq!(
            pm.kernel().active_manifest(ID).unwrap().version,
            next.version
        );
    }
    next.dependencies
        .push(agistack_runtime::PluginDependencySpec {
            target: "demo.unknown".into(),
            version_range: None,
            optional: true,
        });
    let ok = install(&pm, &publish(root, &next), false).await;
    assert_eq!(ok.status, PluginTaskStatus::Done, "{ok:?}");
    assert_eq!(
        pm.parallel_release(ID).await.unwrap().unavailable_optional,
        ["demo.unknown"]
    );
}

#[tokio::test]
async fn damaged_previous_release_cannot_replace_a_disabled_default_or_return_after_uninstall() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    let first = pm.parallel_entry(ID).unwrap();
    pm.toggle_plugin(ID, false, false).await.unwrap();
    next.version = "1.2.0".into();
    let task = install(&pm, &publish(root, &next), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    assert!(pm.kernel().active_manifest(ID).is_none());
    let current = pm.parallel_entry(ID).unwrap();
    fs::write(
        root.join("profiles/cloud/artifacts")
            .join(first.0)
            .join("unexpected"),
        b"changed",
    )
    .unwrap();
    let rollback = pm.enqueue_rollback(ID, current.1).unwrap();
    let result = pm.tasks().wait_for(&rollback.id, 10000).await.unwrap();
    assert_eq!(result.status, PluginTaskStatus::Failed);
    assert_eq!(pm.parallel_entry(ID).unwrap(), current);
    pm.toggle_plugin(ID, true, false).await.unwrap();
    assert_eq!(pm.kernel().active_manifest(ID).unwrap().version, "1.2.0");
    let uninstall = pm.enqueue_uninstall(ID).unwrap();
    let result = pm.tasks().wait_for(&uninstall.id, 10000).await.unwrap();
    assert_eq!(result.status, PluginTaskStatus::Done, "{result:?}");
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    assert!(restarted.parallel_entry(ID).is_none());
    assert!(restarted.kernel().active_manifest(ID).is_none());
}

#[tokio::test]
async fn boot_never_substitutes_old_code_if_the_selected_artifact_is_damaged() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    next.version = "2.0.0".into();
    assert_eq!(
        install(&pm, &publish(root, &next), false).await.status,
        PluginTaskStatus::Done
    );
    let digest = pm.parallel_entry(ID).unwrap().0;
    pm.kernel().dispose().await;
    fs::remove_file(
        root.join("profiles/cloud/artifacts")
            .join(digest)
            .join("SIGNATURE.ed25519"),
    )
    .unwrap();
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    assert!(restarted.kernel().active_manifest(ID).is_none());
}

#[tokio::test]
async fn disabled_consumer_can_upgrade_without_reactivating_its_provider() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    let source = PluginManifestV2::new(
        "demo.source",
        "Source",
        "1.3.0",
        PluginRuntimeKind::Declarative,
    );
    let task = install(&pm, &publish(root, &source), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    next.dependencies
        .push(agistack_runtime::PluginDependencySpec {
            target: source.id.clone(),
            version_range: Some("^1.0.0".into()),
            optional: false,
        });
    let task = install(&pm, &publish(root, &next), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    pm.toggle_plugin(&source.id, false, true).await.unwrap();
    assert!(pm.kernel().active_manifest(ID).is_none());

    next.version = "2.0.0".into();
    let task = install(&pm, &publish(root, &next), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    assert!(pm.kernel().active_manifest(ID).is_none());
    assert!(pm.kernel().active_manifest(&source.id).is_none());
    assert!(pm.toggle_plugin(ID, true, false).await.is_err());
    let selected = pm.parallel_entry(ID).unwrap();
    let mut additional = next.dependencies[0].clone();
    additional.target = "demo.missing".into();
    let mut changed = next.dependencies[0].clone();
    changed.version_range = Some("^2.0.0".into());
    for deps in [
        vec![next.dependencies[0].clone(), additional],
        vec![changed],
    ] {
        let mut invalid = next.clone();
        invalid.version = "2.1.0".into();
        invalid.dependencies = deps;
        let task = install(&pm, &publish(root, &invalid), false).await;
        assert_eq!(task.status, PluginTaskStatus::Failed, "{task:?}");
        assert_eq!(pm.parallel_entry(ID).unwrap(), selected);
    }

    pm.toggle_plugin(&source.id, true, false).await.unwrap();
    assert!(pm.kernel().active_manifest(ID).is_none());
    let mut incompatible = source.clone();
    incompatible.version = "2.0.0".into();
    let task = install(&pm, &publish(root, &incompatible), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    assert!(pm.toggle_plugin(ID, true, false).await.is_err());
    assert!(pm.kernel().active_manifest(ID).is_none());
    next.version = "2.2.0".into();
    next.dependencies[0].version_range = Some("^2.0.0".into());
    let task = install(&pm, &publish(root, &next), false).await;
    assert_eq!(task.status, PluginTaskStatus::Done, "{task:?}");
    pm.toggle_plugin(ID, true, false).await.unwrap();
    assert_eq!(pm.kernel().active_manifest(ID).unwrap().version, "2.2.0");
}

#[tokio::test]
async fn resolve_signed_dependency_versions_and_reject_ambiguous_providers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    let capability = "capability:demo.source";
    let mut source = PluginManifestV2::new(
        "demo.source",
        "Source",
        "1.3.0",
        PluginRuntimeKind::Declarative,
    );
    source.provides.push(capability.into());
    let job = install(&pm, &publish(root, &source), false).await;
    assert_eq!(job.status, PluginTaskStatus::Done, "{job:?}");
    let first = pm.parallel_entry(ID).unwrap();
    next.dependencies
        .push(agistack_runtime::PluginDependencySpec {
            target: capability.into(),
            version_range: Some("^2.0.0".into()),
            optional: false,
        });
    let failed = install(&pm, &publish(root, &next), false).await;
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|e| e.contains("incompatible")),
        "{failed:?}"
    );
    assert_eq!(pm.parallel_entry(ID).unwrap(), first);
    next.dependencies[0].version_range = Some("^1.0.0".into());
    let job = install(&pm, &publish(root, &next), false).await;
    assert_eq!(job.status, PluginTaskStatus::Done, "{job:?}");
    let current = pm.parallel_entry(ID).unwrap();
    next.provides.push(capability.into());
    let failed = install(&pm, &publish(root, &next), false).await;
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|e| e.contains("conflicting provider")),
        "{failed:?}"
    );
    assert_eq!(pm.parallel_entry(ID).unwrap(), current);
}

#[tokio::test]
async fn import_verified_parallel_installation_from_a_legacy_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let (pm, mut next) = transition(root).await;
    let (digest, _) = pm.parallel_entry(ID).unwrap();
    pm.kernel().dispose().await;
    drop(pm);
    // Recreate a previous installer which wrote the same signed package to
    // installed/<id> and knew only the original ledger shape.
    let profile = root.join("profiles/cloud");
    let legacy = profile.join("installed").join(ID);
    fs::rename(&legacy, profile.join("old-fixture")).unwrap();
    fs::rename(profile.join("artifacts").join(&digest), legacy).unwrap();
    let mut original = ledger(root);
    original.as_object_mut().unwrap().remove("parallel");
    fs::write(
        profile.join("installed-versions.json"),
        serde_json::to_vec(&original).unwrap(),
    )
    .unwrap();
    let restarted = manager(root, "cloud");
    restarted.bootstrap_all(&[]).await;
    assert!(restarted.kernel().active_manifest(ID).is_some());
    assert!(restarted.parallel_entry(ID).is_none());
    next.version = "2.0.0".into();
    let job = install(&restarted, &publish(root, &next), false).await;
    assert_eq!(job.status, PluginTaskStatus::Done, "{job:?}");
    assert_eq!(
        restarted
            .parallel_release(ID)
            .await
            .unwrap()
            .previous_artifact,
        Some(digest.clone())
    );
    assert!(profile.join("artifacts").join(digest).is_dir());
}

#[tokio::test]
async fn untrusted_parallel_declaration_cannot_bypass_the_installer_on_boot() {
    let temp = tempfile::tempdir().unwrap();
    let pm = manager(temp.path(), "desktop");
    let dir = temp.path().join("profiles/desktop/installed").join(ID);
    fs::create_dir_all(&dir).unwrap();
    let mut manifest =
        PluginManifestV2::new(ID, "Unsigned", "1.0.0", PluginRuntimeKind::Declarative);
    manifest.schema_version = "2.1".into();
    manifest.runtime.parallel = true;
    fs::write(
        dir.join("agistack-plugin.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    pm.bootstrap_all(&[]).await;
    assert!(pm.kernel().active_manifest(ID).is_none());
    assert!(pm.parallel_entry(ID).is_none());
}
