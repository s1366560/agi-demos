//! Signed installs, updates and rollbacks respect the user's notification choice.
use super::*;
use agistack_runtime::manifest::PluginNotificationSpec;

fn notifications(version: &str) -> PluginManifestV2 {
    let mut m = paired_manifest("storage:kv:self");
    m.version = version.into();
    m.permissions.optional = vec![PERM_UI_NOTIFY.into()];
    m.ui.isolation = Some("sandbox".into());
    m.ui.notifications = Some(PluginNotificationSpec {
        types: vec!["notice".into()],
        actions: vec![],
        reasons: vec![],
        pending_source: None,
    });
    m
}

async fn done(pm: &PluginManager, job: crate::PluginTaskSnapshot) {
    let saved = pm.tasks().wait_for(&job.id, 10000).await.unwrap();
    assert_eq!(saved.status, PluginTaskStatus::Done, "{saved:?}");
}

#[tokio::test]
async fn explicit_notification_grant_is_bound_to_signed_package_and_revocable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let m = notifications("1.0.0");
    let pm = paired_manager(root, &Durable(m.clone(), Default::default()));
    let key = publisher(root, &pm);
    let req = package(root, &m, &key);
    let preview = pm.inspect_spec(&req.spec).await.unwrap();
    assert_eq!(preview.permissions_optional, [PERM_UI_NOTIFY]);
    let install =
        |digest| pm.enqueue_install_with_notifications(req.clone(), digest, None, None, Some(true));
    assert!(install(None).is_err());
    let job = install(Some("0".repeat(64))).unwrap();
    assert_eq!(
        pm.tasks().wait_for(&job.id, 10000).await.unwrap().status,
        PluginTaskStatus::Failed
    );
    assert!(pm.manifest_for(ID).is_none());
    done(&pm, install(preview.package_sha256).unwrap()).await;
    let assembly = pm.ui_assembly().await;
    assert_eq!(assembly.sandbox_plugins, [ID]);
    assert!(assembly.notification_policies[ID].0);
    pm.update_plugin_permissions(ID, m.permissions.required.clone())
        .await
        .unwrap();
    assert!(!pm.notifications_granted(ID));
    let next = package(root, &notifications("1.1.0"), &key);
    done(&pm, pm.enqueue_install(next).unwrap()).await;
    assert!(!pm.ui_assembly().await.notification_policies[ID].0);
    let (_, rev) = pm.parallel_entry(ID).unwrap();
    done(&pm, pm.enqueue_rollback(ID, rev).unwrap()).await;
    assert!(!pm.notifications_granted(ID));
}

#[tokio::test]
async fn adding_notification_support_preserves_existing_backend_and_requires_consent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let old = paired_manifest("storage:kv:self");
    let pm = paired_manager(root, &Durable(old.clone(), Default::default()));
    let key = publisher(root, &pm);
    done(&pm, pm.enqueue_install(package(root, &old, &key)).unwrap()).await;
    assert!(pm.ui_assembly().await.notification_policies.is_empty());
    let next = package(root, &notifications("1.1.0"), &key);
    let mut review = pm
        .inspect_spec(&next.spec)
        .await
        .unwrap()
        .update_review
        .unwrap();
    assert_eq!(review.notification_granted, Some(false));
    assert!(review.missing_permissions.is_empty());
    let request = PluginUpdateRequest {
        expected_sha256: Some(review.expected_sha256.clone()),
        ..Default::default()
    };
    review.allow_notifications = Some(true);
    assert!(review.requires_consent());
    let mut forged = review.clone();
    forged.notification_granted = Some(true);
    assert!(pm
        .enqueue_confirmed_update(ID, request.clone(), forged)
        .is_err());
    done(
        &pm,
        pm.enqueue_confirmed_update(ID, request, review).unwrap(),
    )
    .await;
    assert!(pm.notifications_granted(ID));
    let next = package(root, &notifications("1.2.0"), &key);
    let mut review = pm
        .inspect_spec(&next.spec)
        .await
        .unwrap()
        .update_review
        .unwrap();
    assert_eq!(review.notification_granted, Some(true));
    review.allow_notifications = Some(false);
    let request = PluginUpdateRequest {
        expected_sha256: Some(review.expected_sha256.clone()),
        ..Default::default()
    };
    done(
        &pm,
        pm.enqueue_confirmed_update(ID, request, review).unwrap(),
    )
    .await;
    assert!(!pm.notifications_granted(ID));
    assert!(pm.kernel.active_manifest(ID).is_some());
}

#[tokio::test]
async fn a_wildcard_is_not_notification_consent() {
    let dir = tempfile::tempdir().unwrap();
    let pm = paired_manager(
        dir.path(),
        &Durable(notifications("1.0.0"), Default::default()),
    );
    let mut patch = ProfilePatchFile::default();
    patch.set_granted_permissions(ID, vec!["*".into()], &[]);
    let m = notifications("1.0.0");
    let intent = pm
        .install_intent(&m, &mut patch, &[], None, None)
        .await
        .unwrap();
    assert_eq!(intent.grants, m.permissions.required);
    assert_eq!(
        patch.granted_permissions_for(ID, &m.permissions.required),
        m.permissions.required
    );
}
