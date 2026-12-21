use super::*;

#[tokio::test]
async fn reviewed_grants_are_exact_and_stale_reviews_cannot_restore_a_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let pm = paired_manager(
        root,
        &Durable(paired_manifest(DOCUMENT), Default::default()),
    );
    let key = publisher(root, &pm);
    let mut old = paired_manifest("storage:kv:self");
    old.runtime.parallel = false;
    let other = additional_publisher(root, &pm, &key);
    let initial = pm.enqueue_install(package(root, &old, &key)).unwrap();
    let done = pm.tasks().wait_for(&initial.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    pm.toggle_plugin(ID, false, false).await.unwrap();
    let mut new = old.clone();
    new.version = "1.1.0".into();
    new.runtime.parallel = true;
    new.permissions.required.push(DOCUMENT.into());
    let candidate = package(root, &new, &other);
    let inspect = || pm.inspect_spec(&candidate.spec);
    let review = inspect().await.unwrap().update_review.unwrap();
    assert_ne!(review.signer_key_id, review.previous_signer_key_id);
    assert_eq!(review.missing_permissions, [DOCUMENT]);
    let request = PluginUpdateRequest {
        expected_sha256: Some(review.expected_sha256.clone()),
        ..Default::default()
    };
    for i in 0..3 {
        let mut invalid = review.clone();
        match i {
            0 => invalid.missing_permissions.push("sandbox:exec".into()),
            1 => invalid.missing_permissions.clear(),
            _ => invalid.signer_key_id = "other".into(),
        }
        assert!(pm
            .enqueue_confirmed_update(ID, request.clone(), invalid)
            .is_err());
    }
    pm.update_plugin_permissions(ID, Vec::new()).await.unwrap();
    let revoked = inspect().await.unwrap().update_review.unwrap();
    assert_eq!(revoked.missing_permissions, ["storage:kv:self", DOCUMENT]);
    pm.update_plugin_permissions(ID, old.permissions.required.clone())
        .await
        .unwrap();
    assert!(pm
        .enqueue_confirmed_update(ID, request.clone(), review)
        .is_err());
    let confirmed = inspect().await.unwrap().update_review.unwrap();
    let job = pm.enqueue_confirmed_update(ID, request, confirmed).unwrap();
    let saved = pm.tasks().wait_for(&job.id, 10000).await.unwrap();
    assert_eq!(saved.status, PluginTaskStatus::Done, "{saved:?}");
    assert_eq!(pm.manifest_for(ID).unwrap(), new);
    let patch = pm.patch.read().unwrap();
    assert!(!patch.is_enabled(ID, true));
    assert_eq!(
        patch.granted_permissions_for(ID, &new.permissions.required),
        new.permissions.required
    );
}

#[tokio::test]
async fn rollback_requires_explicit_consent_for_removed_grants_and_pins_both_revisions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let new_grant = "event:request:demo.previous";
    let mut old = paired_manifest("storage:kv:self");
    old.permissions.required.push(new_grant.into());
    let pm = paired_manager(root, &Durable(old.clone(), Default::default()));
    let key = publisher(root, &pm);
    let install = |m| pm.enqueue_install(package(root, m, &key)).unwrap();
    let first = pm.tasks().wait_for(&install(&old).id, 10000).await.unwrap();
    assert_eq!(first.status, PluginTaskStatus::Done, "{first:?}");
    let original = pm.parallel_entry(ID).unwrap();
    let mut new = old.clone();
    new.version = "1.1.0".into();
    new.permissions.required.pop();
    let next = pm.tasks().wait_for(&install(&new).id, 10000).await.unwrap();
    assert_eq!(next.status, PluginTaskStatus::Done, "{next:?}");
    let current = pm.parallel_entry(ID).unwrap();
    let revision = current.1;
    let unapproved = pm.enqueue_rollback(ID, revision).unwrap();
    let denied = pm.tasks().wait_for(&unapproved.id, 10000).await.unwrap();
    assert_eq!(denied.status, PluginTaskStatus::Failed);
    assert!(denied.error.unwrap().contains("additional permissions"));
    assert_eq!(pm.parallel_entry(ID).unwrap(), current);

    assert!(pm.rollback_review(ID, original.1).is_err());
    let review = pm.rollback_review(ID, revision).unwrap().unwrap();
    assert_eq!(review.missing_permissions, [new_grant]);
    assert_eq!(review.target_version, old.version);
    let confirm = |r| pm.enqueue_confirmed_rollback(ID, revision, r);
    let mut changed = review.clone();
    changed.missing_permissions.push("sandbox:exec".into());
    assert!(confirm(changed).is_err());
    let mut changed = review.clone();
    changed.expected_sha256 = "a".repeat(64);
    assert!(confirm(changed).is_err());
    let forward = PluginUpdateRequest {
        expected_sha256: Some(review.expected_sha256.clone()),
        ..Default::default()
    };
    assert!(pm
        .enqueue_confirmed_update(ID, forward, review.clone())
        .is_err());
    pm.toggle_plugin(ID, false, false).await.unwrap();
    pm.toggle_plugin(ID, true, false).await.unwrap();
    assert!(confirm(review).is_err());
    let fresh = pm.rollback_review(ID, revision).unwrap().unwrap();
    let job = confirm(fresh.clone()).unwrap();
    let done = pm.tasks().wait_for(&job.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    let restored = pm.parallel_entry(ID).unwrap();
    assert_eq!(original.0, restored.0);
    assert!(restored.1 > revision);
    assert!(confirm(fresh).is_err());
    assert!(pm.rollback_review(ID, restored.1).unwrap().is_none());
    assert_eq!(
        pm.patch
            .read()
            .unwrap()
            .granted_permissions_for(ID, &old.permissions.required),
        old.permissions.required
    );
}

fn additional_publisher(root: &Path, pm: &PluginManager, key: &Path) -> std::path::PathBuf {
    let other = root.join("other.key");
    agipkg::keygen(&other).unwrap();
    fs::write(
        pm.profile_dir.join("trusted_publishers.json"),
        serde_json::json!(
            [key, &other].map(|p| fs::read_to_string(p.with_extension("pub"))
                .unwrap()
                .trim()
                .to_string())
        )
        .to_string(),
    )
    .unwrap();
    other
}

#[tokio::test]
async fn rollback_to_another_trusted_signer_requires_a_separate_review() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let manifest = paired_manifest("storage:kv:self");
    let pm = paired_manager(root, &Durable(manifest.clone(), Default::default()));
    let key = publisher(root, &pm);
    let other = additional_publisher(root, &pm, &key);
    for publisher in [&key, &other] {
        let install = pm
            .enqueue_install(package(root, &manifest, publisher))
            .unwrap();
        let done = pm.tasks().wait_for(&install.id, 10000).await.unwrap();
        assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
    }
    let current = pm.parallel_entry(ID).unwrap();
    let review = pm.rollback_review(ID, current.1).unwrap().unwrap();
    assert!(review.missing_permissions.is_empty());
    assert_ne!(review.signer_key_id, review.previous_signer_key_id);
    let unapproved = pm.enqueue_rollback(ID, current.1).unwrap();
    let denied = pm.tasks().wait_for(&unapproved.id, 10000).await.unwrap();
    assert_eq!(denied.status, PluginTaskStatus::Failed);
    assert_eq!(pm.parallel_entry(ID).unwrap(), current);
    let job = pm
        .enqueue_confirmed_rollback(ID, current.1, review)
        .unwrap();
    let done = pm.tasks().wait_for(&job.id, 10000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{done:?}");
}
