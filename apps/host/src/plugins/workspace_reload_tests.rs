use super::*;
use crate::plugins::{
    dev_workspace_registry::WorkspaceRegistryState, skills_workflows::SkillsRulesFactory,
};
use agistack_harness::event_bridge::{collect_event_bus_prompt_sections, session_tool_principal};
use agistack_harness::event_contracts::TOPIC_WORKSPACE_SWITCHED;
use agistack_runtime::PluginFactory;

async fn legacy_workspace(
    kernel: &HostKernel,
    a: &std::path::Path,
    b: &std::path::Path,
) -> DevWorkspaceFactory {
    use agistack_runtime::{InMemoryScopedStorage, ScopedStoragePort};
    let port = Arc::new(InMemoryScopedStorage::new());
    let key = a.display().to_string();
    let saved = json!({"current_root":a,"recent":[a],"workspaces":{key:[a,b]}});
    port.set_value("default", DEV_WORKSPACE_PLUGIN_ID, "workspaces", saved)
        .await
        .unwrap();
    kernel.attach_storage_port(port);
    DevWorkspaceFactory::new(a.to_path_buf())
}

#[tokio::test]
async fn scope_regression_reload_honors_removed_mount() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().canonicalize().unwrap();
    let b = a.join("extra");
    std::fs::create_dir(&b).unwrap();
    let k = HostKernel::new("desktop");
    k.events().set_emit_spawner(|f| {
        tokio::spawn(f);
    });
    let factory = legacy_workspace(&k, &a, &b).await;
    k.mount_plugin(factory.build(), None, None).await.unwrap();
    let (status, prior) = call_plugin_json(
        &k,
        DEV_WORKSPACE_PLUGIN_ID,
        "PUT",
        "/workspace/folders",
        Some(json!({"folders":[a]})),
    )
    .await;
    assert_eq!(status, 200);
    k.unload_plugin(DEV_WORKSPACE_PLUGIN_ID, false)
        .await
        .unwrap();
    k.mount_plugin(factory.build(), None, None).await.unwrap();
    let (_, body) = call_plugin_json(&k, DEV_WORKSPACE_PLUGIN_ID, "GET", "/workspace", None).await;
    assert_eq!(body["folders"].as_array().unwrap().len(), 1);
    assert!(body["revision"].as_u64().unwrap() > prior["revision"].as_u64().unwrap());
    assert_eq!(body["workspace_id"], prior["workspace_id"]);
    let (status, _) = call_plugin_json(
        &k,
        DEV_WORKSPACE_PLUGIN_ID,
        "PUT",
        "/workspace/folders",
        Some(json!({"folders":[a,b],"revision":prior["revision"]})),
    )
    .await;
    assert_eq!(status, 409);
    k.dispose().await;
}

#[test]
fn scope_regression_primary_key_clash_is_atomic() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().canonicalize().unwrap();
    let b = a.join("b");
    std::fs::create_dir(&b).unwrap();
    let mut state =
        WorkspaceRegistryState::new(a.clone(), vec![b.display().to_string()], BTreeMap::new());
    assert!(state
        .replace_folders(b.to_str(), vec![a.clone(), b.clone()])
        .is_err());
    assert_eq!(state.active_roots(), vec![a]);
}

#[tokio::test]
async fn scope_regression_global_rules_never_enter_static_prompt() {
    let d = tempfile::tempdir().unwrap();
    let a = d.path().canonicalize().unwrap();
    let b = a.join("b");
    std::fs::create_dir(&b).unwrap();
    std::fs::write(b.join("AGENTS.md"), "foreign rule").unwrap();
    let k = HostKernel::new("desktop");
    k.mount_plugin(SkillsRulesFactory::new(a.clone()).build(), None, None)
        .await
        .unwrap();
    k.events()
        .publish(EventEnvelope::new(
            TOPIC_WORKSPACE_SWITCHED,
            DEV_WORKSPACE_PLUGIN_ID,
            &PrincipalContext::local_desktop(),
            json!({"root": a, "roots":[a,b]}),
        ))
        .await;
    let p = session_tool_principal("default", "pinned");
    let sections =
        collect_event_bus_prompt_sections(k.events(), "pinned", &p, "static", 0, 0).await;
    assert!(!sections.join("").contains("foreign rule"));
    std::fs::write(a.join("AGENTS.md"), "primary rule").unwrap();
    let a_path = a.to_str().unwrap();
    let b_path = b.to_str().unwrap();
    let digest =
        agistack_workspace_policy::workspace_snapshot_digest(&[a.clone(), b.clone()]).unwrap();
    let prompt = |path, digest| {
        agistack_harness::event_bridge::collect_scoped_prompt_sections(
            k.events(),
            "pinned",
            &p,
            "workspace",
            1,
            1,
            (Some(path), digest),
        )
    };
    let only_a = prompt(a_path, None).await.join("");
    let only_b = prompt(b_path, None).await.join("");
    let both = prompt(a_path, Some(&digest)).await.join("");
    assert!(
        only_a.contains("primary rule") && !only_a.contains("foreign rule"),
        "{only_a}"
    );
    assert!(
        only_b.contains("foreign rule") && !only_b.contains("primary rule"),
        "{only_b}"
    );
    assert!(
        both.contains("primary rule") && both.contains("foreign rule"),
        "{both}"
    );
    k.dispose().await;
}

#[tokio::test]
async fn workspace_snapshot_reconciles_both_boot_orders_and_provider_loss() {
    use agistack_core::SandboxMode;
    use agistack_tools_workspace::{WorkspaceToolsPlugin, TOOLS_PLUGIN_ID};
    for consumer_first in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().canonicalize().unwrap();
        let a = parent.join("cli");
        let b = parent.join("mounted");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let k = HostKernel::new("desktop");
        k.events().set_emit_spawner(|f| {
            tokio::spawn(f);
        });
        let workspace = legacy_workspace(&k, &a, &b).await;
        let tools = || {
            Arc::new(WorkspaceToolsPlugin::from_config(
                std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
                a.clone(),
                "local".into(),
                SandboxMode::WorkspaceWrite,
                false,
                30_000,
                String::new(),
            ))
        };
        let plugin = tools();
        let grants = plugin.clone();
        if consumer_first {
            k.mount_plugin(plugin.clone(), None, None).await.unwrap();
        }
        k.mount_plugin(workspace.build(), None, None).await.unwrap();
        if !consumer_first {
            k.mount_plugin(plugin, None, None).await.unwrap();
        }
        assert_eq!(grants.workspace_roots(), vec![a.clone(), b.clone()]);
        let (status, updated) = call_plugin_json(
            &k,
            DEV_WORKSPACE_PLUGIN_ID,
            "PUT",
            "/workspace/folders",
            Some(json!({"folders":[b],"revision":1})),
        )
        .await;
        assert_eq!(status, 200, "{updated}");
        let (stale, _) = call_plugin_json(
            &k,
            DEV_WORKSPACE_PLUGIN_ID,
            "PUT",
            "/workspace/folders",
            Some(json!({"folders":[a,b],"revision":1})),
        )
        .await;
        assert_eq!(stale, 409);
        k.events()
            .publish(EventEnvelope::new(
                TOPIC_WORKSPACE_SWITCHED,
                DEV_WORKSPACE_PLUGIN_ID,
                &PrincipalContext::local_desktop(),
                json!({"roots":[a,b],"revision":1}),
            ))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(grants.workspace_roots(), vec![b.clone()]);
        // If a mount disappears between notification and snapshot, the
        // invalidation payload cannot grant it. Recover only by asking the
        // live workspace authority, even if the revision has not changed.
        let hidden = parent.join("hidden");
        std::fs::rename(&b, &hidden).unwrap();
        k.events()
            .publish(EventEnvelope::new(
                TOPIC_WORKSPACE_SWITCHED,
                DEV_WORKSPACE_PLUGIN_ID,
                &PrincipalContext::local_desktop(),
                json!({"roots":[a],"revision":updated["revision"].as_u64().unwrap()+1}),
            ))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(grants.workspace_roots().is_empty());
        std::fs::rename(&hidden, &b).unwrap();
        k.events()
            .publish(EventEnvelope::new(
                TOPIC_WORKSPACE_SWITCHED,
                DEV_WORKSPACE_PLUGIN_ID,
                &PrincipalContext::local_desktop(),
                json!({"roots":[a],"revision":updated["revision"]}),
            ))
            .await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(grants.workspace_roots().is_empty());
        let (status, _) = call_plugin_json(
            &k,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/workspace/reload",
            None,
        )
        .await;
        assert_eq!(status, 200);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(grants.workspace_roots(), vec![b.clone()]);
        k.unload_plugin(TOOLS_PLUGIN_ID, false).await.unwrap();
        let fresh = tools();
        let grants = fresh.clone();
        k.mount_plugin(fresh, None, None).await.unwrap();
        assert_eq!(grants.workspace_roots(), vec![b.clone()]);
        k.unload_plugin(DEV_WORKSPACE_PLUGIN_ID, false)
            .await
            .unwrap();
        assert!(grants.workspace_roots().is_empty());
        k.mount_plugin(workspace.build(), None, None).await.unwrap();
        assert_eq!(grants.workspace_roots(), vec![b.clone()]);
        let unauthorized = k
            .events()
            .request_to(
                DEV_WORKSPACE_PLUGIN_ID,
                EventEnvelope::new(
                    "workspace.snapshot",
                    TOOLS_PLUGIN_ID,
                    &session_tool_principal("other", "s"),
                    json!({"caller_superadmin":true}),
                ),
            )
            .await;
        assert!(unauthorized.is_err());
        k.dispose().await;
    }
}

async fn session_get(kernel: &HostKernel, plugin: &str, path: &str, sid: &str) -> (u16, Value) {
    let matched = kernel.routes().match_route(plugin, "GET", path).unwrap();
    let resp = (matched.handler)(PluginHttpRequest {
        method: "GET".into(),
        plugin_id: plugin.into(),
        relative_path: path.into(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::from([("session_id".into(), sid.into())]),
        headers: BTreeMap::new(),
        body: Vec::new(),
        principal: PrincipalContext::local_desktop(),
        trace_id: "workspace-scope".into(),
    })
    .await;
    (
        resp.status,
        serde_json::from_slice(resp.body_bytes()).unwrap(),
    )
}

#[tokio::test]
async fn workspace_autocomplete_obeys_authenticated_session_scope() {
    use crate::mock_model::LocalEchoModel;
    use crate::plugins::agent_runtime::test_agent;
    use crate::plugins::skills_workflows::SKILLS_PLUGIN_ID;
    use agistack_harness::{HarnessConfig, HarnessRuntime};
    use agistack_storage_sqlite::SqliteStore;
    use std::fs;
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let a = base.join("primary");
    let b = base.join("secondary");
    for (root, name) in [(&a, "alpha"), (&b, "beta")] {
        let skill = root.join(".agents/skills").join(name);
        fs::create_dir_all(&skill).unwrap();
        fs::write(root.join(format!("{name}.txt")), name).unwrap();
        let rules = root.join(".agistack/rules");
        fs::create_dir_all(&rules).unwrap();
        fs::write(rules.join(format!("{name}.md")), name).unwrap();
        fs::write(
            skill.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Test\n---\n{name}"),
        )
        .unwrap();
    }
    let k = HostKernel::new("desktop");
    let factory = legacy_workspace(&k, &a, &b).await;
    k.mount_plugin(factory.build(), None, None).await.unwrap();
    k.mount_plugin(SkillsRulesFactory::new(a.clone()).build(), None, None)
        .await
        .unwrap();
    let db = SqliteStore::open_in_memory().unwrap();
    let rt = HarnessRuntime::new(
        HarnessConfig {
            default_workspace_root: Some(a),
            ..HarnessConfig::default()
        },
        Arc::new(db.sessions()),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(k.events().clone())
    .into_arc();
    k.mount_plugin(
        Arc::new(test_agent(rt.clone(), "full_access".into())),
        None,
        None,
    )
    .await
    .unwrap();
    for (sid, root) in [("multi", None), ("single", Some(b.display().to_string()))] {
        rt.create_session_header_if_absent_for_tenant(sid, "default", None, None, root)
            .await
            .unwrap();
    }
    for (plugin, path, needle, excluded) in [
        (DEV_WORKSPACE_PLUGIN_ID, "/files", "beta.txt", "alpha.txt"),
        (SKILLS_PLUGIN_ID, "/rules", "beta.md", "alpha.md"),
        (SKILLS_PLUGIN_ID, "/skills", "beta", "alpha"),
    ] {
        for sid in ["single", "multi"] {
            let (status, data) = session_get(&k, plugin, path, sid).await;
            assert_eq!(status, 200, "{path}: {data}");
            let rows = data.to_string();
            assert!(rows.contains(needle), "{path}: {rows}");
            assert_eq!(rows.contains(excluded), sid == "multi", "{path}: {rows}");
        }
        let (status, _) = session_get(&k, plugin, path, "unknown").await;
        assert_ne!(status, 200);
    }
    k.dispose().await;
}

#[tokio::test]
async fn workspace_mkdir_requires_a_root_except_for_the_explicit_desktop_picker() {
    let d = tempfile::tempdir().unwrap();
    let base = d.path().canonicalize().unwrap();
    let a = base.join("primary");
    let b = base.join("secondary");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let k = HostKernel::new("desktop");
    let factory = legacy_workspace(&k, &a, &b).await;
    k.mount_plugin(factory.build(), None, None).await.unwrap();
    for (input, expected) in [
        (json!({"parent":a,"name":"invalid"}), 400),
        (
            json!({"parent":".","folder_root":b,"revision":3,"name":"stale"}),
            409,
        ),
        (
            json!({"parent":".","folder_root":b,"revision":1,"name":"inside"}),
            200,
        ),
        (
            json!({"parent":base,"picker":true,"revision":1,"name":"outside"}),
            200,
        ),
    ] {
        let (status, data) = call_plugin_json(
            &k,
            DEV_WORKSPACE_PLUGIN_ID,
            "POST",
            "/fs/mkdir",
            Some(input),
        )
        .await;
        assert_eq!(status, expected, "{data}");
    }
    assert!(base.join("outside").exists());
    assert!(b.join("inside").exists());
    assert!(!a.join("invalid").exists());
    assert!(!b.join("stale").exists());
    k.dispose().await;
}
