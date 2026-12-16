//! Exercise the packaged registry and embedded profiles together. Persisted
//! observations are replayed through fresh kernels, never synthetic handlers.

use std::time::Duration;

use agistack_harness::event_contracts::TOPIC_AGENT_CMD_AUTHORIZE;
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext, RuntimeError};
use serde_json::{json, Value};

use super::cloud_hardening_tests::call_plugin_json;
use super::dev_workspace::DEV_WORKSPACE_PLUGIN_ID;
use super::test_support::boot_packaged_profile;
use crate::cli::HostProfile;

#[tokio::test]
async fn snapshot_packaged_profiles_keep_their_own_scopes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut observations = json!({});
    for profile in [
        HostProfile::Cloud,
        HostProfile::Desktop,
        HostProfile::Headless,
        HostProfile::Acp,
    ] {
        let manager = boot_packaged_profile(profile, &root).await;
        let kernel = manager.kernel();
        let events = kernel.events();
        observations[profile.as_str()] = json!({
            "ptc_seam":events.has_handler("host.ptc.eval"),
            "fs_catalog_seam":events.has_handler("host.fs.catalog"),
            "sandbox_seam":events.has_handler("host.sandbox.tool_exec"),
            "mcp_seam":events.has_handler("host.mcp.op"),
            "dev_workspace_seam":events.has_handler("host.dev_workspace.op"),
        });
        // ACP shares the headless YAML, but not its persisted override.
        if profile == HostProfile::Headless {
            manager
                .toggle_plugin("agistack.agent-runtime", false, false)
                .await
                .unwrap();
            assert!(!events.has_handler("agent.command.authorize"));
        }
        kernel.dispose().await;
    }
    assert_eq!(
        observations,
        json!({
            "cloud":{"ptc_seam":true,"fs_catalog_seam":true,"sandbox_seam":true,"mcp_seam":true,"dev_workspace_seam":true},
            "desktop":{"ptc_seam":true,"fs_catalog_seam":true,"sandbox_seam":true,"mcp_seam":true,"dev_workspace_seam":true},
            "headless":{"ptc_seam":true,"fs_catalog_seam":true,"sandbox_seam":true,"mcp_seam":true,"dev_workspace_seam":true},
            "acp":{"ptc_seam":true,"fs_catalog_seam":true,"sandbox_seam":true,"mcp_seam":true,"dev_workspace_seam":true},
        })
    );
    let reopened = boot_packaged_profile(HostProfile::Headless, &root).await;
    assert!(!reopened
        .kernel()
        .events()
        .has_handler("agent.command.authorize"));
    reopened.kernel().dispose().await;
}

#[tokio::test]
async fn snapshot_desktop_switch_survives_restart_and_rejects_stale_write() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let next = root.join("second");
    std::fs::create_dir(&next).unwrap();
    let switched = {
        let manager = boot_packaged_profile(HostProfile::Desktop, &root).await;
        manager.register_native_plugin(std::sync::Arc::new(
            super::dev_workspace::DevWorkspaceFactory::new(root.join("workspace")),
        ));
        manager
            .toggle_plugin(DEV_WORKSPACE_PLUGIN_ID, true, false)
            .await
            .unwrap();
        let kernel = manager.kernel();
        let (status, prior) =
            call_plugin_json(kernel, DEV_WORKSPACE_PLUGIN_ID, "GET", "/workspace", None).await;
        assert_eq!(status, 200);
        assert_eq!(prior["current_root"], json!(root.join("workspace")));
        let (status, switched) = call_plugin_json(
            kernel,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/workspace/switch",
            Some(json!({"path":next,"revision":prior["revision"]})),
        )
        .await;
        assert_eq!(status, 200);
        assert_eq!(switched["current_root"], json!(next));
        assert!(switched["revision"].as_u64().unwrap() > prior["revision"].as_u64().unwrap());
        kernel.dispose().await;
        switched
    };

    let reopened = boot_packaged_profile(HostProfile::Desktop, &root).await;
    reopened.register_native_plugin(std::sync::Arc::new(
        super::dev_workspace::DevWorkspaceFactory::new(root.join("workspace")),
    ));
    reopened
        .toggle_plugin(DEV_WORKSPACE_PLUGIN_ID, true, false)
        .await
        .unwrap();
    let kernel = reopened.kernel();
    let (stale, _) = call_plugin_json(
        kernel,
        DEV_WORKSPACE_PLUGIN_ID,
        "POST",
        "/workspace/switch",
        Some(json!({"path":root.join("workspace"),"revision":switched["revision"]})),
    )
    .await;
    assert_eq!(stale, 409);
    let active = kernel
        .events()
        .request_to(
            DEV_WORKSPACE_PLUGIN_ID,
            EventEnvelope::new(
                "workspace.snapshot",
                "agistack.tools-workspace",
                &PrincipalContext::system(),
                json!({}),
            ),
        )
        .await
        .unwrap();
    assert_eq!(active["roots"], json!([next]));
    assert!(active["revision"].as_u64().unwrap() > switched["revision"].as_u64().unwrap());
    kernel.dispose().await;
}

async fn delegate(kernel: &HostKernel, who: &PrincipalContext, action: &str) -> Value {
    kernel
        .events()
        .request_to(
            "agistack.bot-agent-bridge",
            EventEnvelope::new(
                "bot.agent.v1",
                "agistack.bot",
                who,
                json!({
                    "task_id":"recover-private-task","target":"agent:default",
                    "action":action,"message":"private-payload",
                }),
            ),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn snapshot_cloud_delegation_replays_only_for_the_originating_tenant() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let alice = PrincipalContext {
        tenant_id: "alpha".into(),
        user_id: "shared-id".into(),
        role: "member".into(),
        auth_method: "jwt".into(),
        permissions: Default::default(),
        email: String::new(),
    };
    let other = PrincipalContext {
        tenant_id: "beta".into(),
        ..alice.clone()
    };
    let answer = {
        let manager = boot_packaged_profile(HostProfile::Cloud, &root).await;
        manager.register_native_plugin(std::sync::Arc::new(agistack_bot_agent_bridge::AgentBridge));
        manager
            .toggle_plugin("agistack.bot-agent-bridge", true, false)
            .await
            .unwrap();
        let kernel = manager.kernel();
        let authorize = |who: &PrincipalContext| {
            EventEnvelope::new(
                TOPIC_AGENT_CMD_AUTHORIZE,
                "agistack.plan-todo",
                who,
                json!({"session_id":"tenant-private","create_if_missing":true}),
            )
        };
        let owner = kernel.events().request(authorize(&alice)).await.unwrap();
        assert_eq!(owner["tenant_id"], "alpha");
        assert!(matches!(
            kernel.events().request(authorize(&other)).await,
            Err(RuntimeError::PermissionDenied { .. })
        ));
        assert_eq!(delegate(kernel, &alice, "start").await["status"], "running");
        let answer = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let update = delegate(kernel, &alice, "poll").await;
                if update["status"] != "running" {
                    break update;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(answer["status"], "completed", "{answer}");
        assert!(answer["text"].as_str().unwrap().contains("private-payload"));
        kernel.dispose().await;
        answer
    };
    let reopened = boot_packaged_profile(HostProfile::Cloud, &root).await;
    reopened.register_native_plugin(std::sync::Arc::new(agistack_bot_agent_bridge::AgentBridge));
    reopened
        .toggle_plugin("agistack.bot-agent-bridge", true, false)
        .await
        .unwrap();
    let kernel = reopened.kernel();
    let foreign = delegate(kernel, &other, "poll").await;
    assert_eq!(foreign["status"], "unknown");
    assert!(!foreign.to_string().contains("private-payload"));
    assert_eq!(delegate(kernel, &alice, "poll").await, answer);
    kernel.dispose().await;
}

/// Drive every packaged factory through the same mutation and version checks
/// as the plugin manager UI. Dependency order comes from live provider edges,
/// including capability-based injection and adapters outside the default set.
#[tokio::test]
async fn every_packaged_factory_survives_ordered_shutdown_and_reassembly() {
    use crate::wiring::load_runtime_profile;
    use agistack_plugins::PluginManager;
    use std::collections::BTreeSet;

    async fn set_enabled(manager: &PluginManager, id: &str, enabled: bool) {
        let (_, revision) = manager.list_plugins_versioned().await.unwrap();
        let result = manager
            .toggle_plugin_at_revision(id, enabled, false, Some(revision))
            .await
            .unwrap_or_else(|error| panic!("toggle {id} to {enabled}: {error}"));
        assert_eq!(result.enabled, enabled, "{id}");
        let (rows, updated) = manager.list_plugins_versioned().await.unwrap();
        assert_eq!(updated, revision + 1);
        let row = rows.iter().find(|p| p.id == id).unwrap();
        assert_eq!(row.enabled, enabled, "{id}");
        let kernel = manager.kernel();
        assert_eq!(
            kernel.context().plugin_registry().is_active(id),
            enabled,
            "{id}"
        );
        assert_eq!(
            manager
                .ui_assembly()
                .await
                .active_plugins
                .iter()
                .any(|p| p == id),
            enabled,
            "{id}"
        );
        if !enabled {
            assert!(
                kernel.routes().list_for_plugin(id).is_empty(),
                "stale route for {id}"
            );
            assert!(
                kernel.ws_port().list_ws_for_plugin(id).is_empty(),
                "stale websocket for {id}"
            );
            assert!(
                !kernel
                    .events()
                    .catalog()
                    .iter()
                    .any(|entry| entry.owner_plugin == id),
                "stale topic for {id}"
            );
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let manager = boot_packaged_profile(HostProfile::Desktop, &root).await;
    let (rows, _) = manager.list_plugins_versioned().await.unwrap();
    let mut ids = BTreeSet::new();
    let mut dormant = Vec::new();
    for row in rows {
        assert_eq!(row.source, "packaged");
        assert!(ids.insert(row.id.clone()));
        if row.config.get("sidecar_bin").is_some() {
            // Never resolve browser or desktop helpers from the developer's PATH.
            let mut config = row.config;
            config["sidecar_bin"] = json!(root.join("unavailable-helper"));
            manager.update_plugin_config(&row.id, config).await.unwrap();
        }
        if !row.enabled {
            dormant.push((row.id, true));
        }
    }
    if !dormant.is_empty() {
        let (_, revision) = manager.list_plugins_versioned().await.unwrap();
        manager
            .toggle_plugins_at_revision(dormant, revision)
            .await
            .unwrap();
    }
    let assembly = manager.ui_assembly().await;
    assert_eq!(
        assembly
            .active_plugins
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>(),
        ids
    );
    let registry = manager.kernel().context().plugin_registry();
    let mut seen = BTreeSet::new();
    let order: Vec<_> = ids
        .iter()
        .flat_map(|id| registry.teardown_order(id))
        .filter(|id| seen.insert(id.clone()))
        .collect();
    assert_eq!(seen, ids);
    for id in &order {
        set_enabled(&manager, id, false).await;
    }
    assert!(manager.ui_assembly().await == Default::default());
    manager.kernel().dispose().await;
    drop(manager);

    let restarted = boot_packaged_profile(HostProfile::Desktop, &root).await;
    let (rows, _) = restarted.list_plugins_versioned().await.unwrap();
    assert_eq!(rows.len(), ids.len());
    assert!(rows.iter().all(|row| !row.enabled));
    for id in order.iter().rev() {
        set_enabled(&restarted, id, true).await;
    }
    assert!(
        restarted.ui_assembly().await == assembly,
        "hot assembly changed"
    );
    restarted.kernel().dispose().await;
    drop(restarted);

    let restored = boot_packaged_profile(HostProfile::Desktop, &root).await;
    assert!(
        restored.ui_assembly().await == assembly,
        "restored assembly changed"
    );
    restored.kernel().dispose().await;
    drop(restored);

    // Profile-local decisions must not expose desktop powers in Cloud.
    let cloud = boot_packaged_profile(HostProfile::Cloud, &root).await;
    let expected: BTreeSet<_> = load_runtime_profile(HostProfile::Cloud)
        .unwrap()
        .plugins
        .into_iter()
        .collect();
    let (rows, revision) = cloud.list_plugins_versioned().await.unwrap();
    let enabled: BTreeSet<_> = rows
        .iter()
        .filter(|row| row.enabled)
        .map(|row| row.id.clone())
        .collect();
    assert_eq!(enabled, expected);
    assert!(!rows.iter().any(|row| row.id == "agistack.plugin-tools"));
    for denied in ["agistack.plugin-tools", DEV_WORKSPACE_PLUGIN_ID] {
        assert!(cloud
            .toggle_plugin_at_revision(denied, true, false, Some(revision))
            .await
            .is_err());
        assert!(cloud.kernel().routes().list_for_plugin(denied).is_empty());
    }
    assert_eq!(cloud.list_plugins_versioned().await.unwrap().1, revision);
    cloud.kernel().dispose().await;
}

mod agent_lifecycle;

mod workspace_grants;
