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
    let other = root.join("other.key");
    agipkg::keygen(&other).unwrap();
    fs::write(
        pm.profile_dir.join("trusted_publishers.json"),
        serde_json::json!(
            [&key, &other].map(|p| fs::read_to_string(p.with_extension("pub"))
                .unwrap()
                .trim()
                .to_string())
        )
        .to_string(),
    )
    .unwrap();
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
