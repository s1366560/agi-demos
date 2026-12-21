//! Desktop restarts replace the renderer's random scopes but keep panel pins.
use super::test_support::*;
use super::*;
use serde_json::json;
use std::fs;
use uuid::Uuid;

const PROJECT: &str = "desktop-project";

fn page() -> String {
    format!("page-{}", Uuid::new_v4())
}

#[tokio::test]
async fn restart_frees_sixty_renderer_slots_and_preserves_four_signed_panels() {
    let root = tempfile::tempdir().unwrap();
    let pm = manager(root.path(), "desktop");
    let owner = UiLeaseOwner::new(PROJECT, &PrincipalContext::local_desktop(), "");
    trust_publisher(root.path(), &pm);
    install(root.path(), &pm, "1.0.0").await;
    for tab in 0..4 {
        acquire(&pm, &owner, &format!("tab-{tab:064x}"))
            .await
            .unwrap();
    }
    let panels = pm.ui_leases.read().unwrap();
    assert_eq!(panels.len(), 4);
    let mut full = panels.clone();
    // Recreate the persisted shape left by repeated exits without pagehide.
    for i in 0..60 {
        let mut row = panels.values().next().unwrap().clone();
        row.scope = page();
        if i >= 56 {
            row.scope = format!("session-{}", Uuid::new_v4());
            row.session = Some(
                serde_json::from_value(json!({
                    "id":format!("work-{i}"), "incarnation":"old"
                }))
                .unwrap(),
            );
        }
        full.insert(Uuid::new_v4().to_string(), row);
    }
    pm.ui_leases.save(&full).unwrap();
    assert!(matches!(
        acquire(&pm, &owner, &page()).await,
        Err(UiLeaseError::Capacity)
    ));
    drop(pm);

    let pm = manager(root.path(), "desktop");
    pm.bootstrap_all(&[]).await;
    assert_eq!(
        pm.reclaim_desktop_renderer_leases(PROJECT).await.unwrap(),
        60
    );
    let remaining = pm.ui_leases.read().unwrap();
    assert_eq!(json!(remaining), json!(panels));
    for (key, panel) in panels {
        let renewed = pm
            .ui_lease(&owner, &key, Some(&PrincipalContext::local_desktop()))
            .await
            .unwrap();
        assert_eq!(renewed.scope, panel.scope);
        assert_eq!(renewed.lease_id, key);
    }
    let one = page();
    let two = page();
    let (a, b) = tokio::join!(acquire(&pm, &owner, &one), acquire(&pm, &owner, &two));
    let a = a.unwrap();
    let b = b.unwrap();
    assert_ne!(a.lease_id, b.lease_id);
    assert_eq!(pm.list_ui_leases(&owner).await.unwrap().len(), 6);
}

#[tokio::test]
async fn cleanup_matches_only_exact_renderer_scopes_and_the_local_ipc_owner() {
    let root = tempfile::tempdir().unwrap();
    let pm = manager(root.path(), "desktop");
    let principal = PrincipalContext::local_desktop();
    let owner = UiLeaseOwner::new(PROJECT, &principal, "");
    let row = Lease {
        session: None,
        owner: owner.clone(),
        plugin_id: ID.into(),
        scope: page(),
        entry: "ui/main.mjs".into(),
        generation: Uuid::new_v4().to_string(),
        expires_at_ms: now_ms().unwrap() + TTL_MS,
        pins: BTreeMap::new(),
        configs: BTreeMap::new(),
    };
    let mut keep = Rows::new();
    for scope in [
        "page-".into(),
        "page-not-a-uuid".into(),
        "page-01234567-89ab-1def-8123-456789abcdef".into(),
        "page-01234567-89ab-4def-0123-456789abcdef".into(),
        "page-01234567-89AB-4DEF-8123-456789ABCDEF".into(),
        format!("page-{}", Uuid::new_v4().simple()),
        format!("{}-tail", page()),
        format!("session-{}", Uuid::new_v4()),
        format!("panel-{}", Uuid::new_v4()),
    ] {
        keep.insert(
            Uuid::new_v4().to_string(),
            Lease {
                scope,
                ..row.clone()
            },
        );
    }
    for other in [
        UiLeaseOwner::new("different-project", &principal, ""),
        UiLeaseOwner::new(PROJECT, &principal, "other-login"),
        UiLeaseOwner::from_parts(PROJECT, "default", "local-owner", "owner", "local_dev", ""),
        UiLeaseOwner::from_parts(PROJECT, "default", "local-owner", "owner", "jwt", "login"),
        UiLeaseOwner::from_parts(PROJECT, "tenant", "local-owner", "owner", "local_ipc", ""),
    ] {
        keep.insert(
            Uuid::new_v4().to_string(),
            Lease {
                owner: other,
                scope: page(),
                ..row.clone()
            },
        );
    }
    let mut rows = keep.clone();
    rows.insert(Uuid::new_v4().to_string(), row);
    let cloud = manager(root.path(), "cloud");
    cloud.ui_leases.save(&rows).unwrap();
    assert_eq!(
        cloud
            .reclaim_desktop_renderer_leases(PROJECT)
            .await
            .unwrap(),
        0
    );
    assert_eq!(json!(cloud.ui_leases.read().unwrap()), json!(rows));
    pm.ui_leases.save(&rows).unwrap();
    assert_eq!(
        pm.reclaim_desktop_renderer_leases(PROJECT).await.unwrap(),
        1
    );
    assert_eq!(json!(pm.ui_leases.read().unwrap()), json!(keep));
}

#[tokio::test]
async fn cleanup_never_replaces_an_unreadable_lease_store() {
    let root = tempfile::tempdir().unwrap();
    let pm = manager(root.path(), "desktop");
    let broken = br#"{"truncated":"#;
    fs::write(&pm.ui_leases.path, broken).unwrap();
    assert!(pm.reclaim_desktop_renderer_leases(PROJECT).await.is_err());
    assert_eq!(fs::read(&pm.ui_leases.path).unwrap(), broken);
}
