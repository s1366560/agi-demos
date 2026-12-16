//! Legacy grant rows can be pinned even when the UI originally showed only
//! default permissions. Missing grants never imply permission to subscribe.
use super::{
    boot_packaged_profile_with_agent, call_plugin_json, HostProfile, DEV_WORKSPACE_PLUGIN_ID,
};
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_plugins::PluginManager;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const RELOAD: &str = "event:subscribe:workspace.reload";

async fn reload(manager: &PluginManager) -> u64 {
    let (status, response) = call_plugin_json(
        manager.kernel(),
        DEV_WORKSPACE_PLUGIN_ID,
        "POST",
        "/workspace/reload",
        None,
    )
    .await;
    assert_eq!(status, 200);
    response["notified"].as_u64().unwrap()
}

#[tokio::test]
async fn default_and_pinned_workspace_grants_survive_profile_upgrades() {
    let affected = [AGENT_RUNTIME_PLUGIN_ID];
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let fresh = boot_packaged_profile_with_agent(HostProfile::Desktop, &root).await;
    fresh.register_native_plugin(std::sync::Arc::new(
        super::super::dev_workspace::DevWorkspaceFactory::new(root.join("workspace")),
    ));
    fresh
        .toggle_plugin(DEV_WORKSPACE_PLUGIN_ID, true, false)
        .await
        .unwrap();
    let mut old = BTreeMap::new();
    let (rows, _) = fresh.list_plugins_versioned().await.unwrap();
    for id in affected {
        let row = rows.iter().find(|r| r.id == id).unwrap();
        assert!(row.enabled, "{id}");
        let mut granted = row.permissions_granted.clone();
        assert!(granted.iter().any(|p| p == RELOAD));
        granted.retain(|p| p != RELOAD);
        old.insert(id, granted);
    }
    let fresh_count = reload(&fresh).await;
    fresh.kernel().dispose().await;

    for (name, explicit) in [
        ("v1-default", false),
        ("v1-pinned", true),
        ("v2-pinned", true),
    ] {
        let dir = root.join(name);
        let profile = dir.join("profiles/desktop");
        std::fs::create_dir_all(&profile).unwrap();
        let overrides: BTreeMap<_, Value> = old
            .iter()
            .map(|(id, grants)| {
                let row = if explicit {
                    json!({"granted_permissions":grants})
                } else {
                    json!({"enabled":true})
                };
                (*id, row)
            })
            .collect();
        let patch = if name == "v2-pinned" {
            json!({"version":2,"revision":1,"rows":overrides})
        } else {
            json!({"version":1,"plugins":overrides})
        };
        std::fs::write(
            profile.join("profile.patch.yaml"),
            serde_json::to_vec(&patch).unwrap(),
        )
        .unwrap();

        let upgraded = boot_packaged_profile_with_agent(HostProfile::Desktop, &dir).await;
        upgraded.register_native_plugin(std::sync::Arc::new(
            super::super::dev_workspace::DevWorkspaceFactory::new(dir.join("workspace")),
        ));
        upgraded
            .toggle_plugin(DEV_WORKSPACE_PLUGIN_ID, true, false)
            .await
            .unwrap();
        let (rows, revision) = upgraded.list_plugins_versioned().await.unwrap();
        for id in affected {
            let row = rows.iter().find(|r| r.id == id).unwrap();
            assert!(row.enabled, "{name}: {id} failed to activate");
            if explicit {
                assert_eq!(row.permissions_granted, old[id]);
            } else {
                assert!(row.permissions_granted.iter().any(|p| p == RELOAD));
            }
        }
        let omitted = if explicit { affected.len() as u64 } else { 0 };
        assert_eq!(reload(&upgraded).await + omitted, fresh_count);
        // Loss of an existing required subscription still prevents activation.
        let mut denied = old[AGENT_RUNTIME_PLUGIN_ID].clone();
        denied.retain(|p| p != "event:subscribe:workspace.switched");
        assert!(upgraded
            .update_plugin_permissions_at_revision(AGENT_RUNTIME_PLUGIN_ID, denied, Some(revision))
            .await
            .is_err());
        assert_eq!(upgraded.list_plugins_versioned().await.unwrap().1, revision);
        upgraded.kernel().dispose().await;
    }
}
