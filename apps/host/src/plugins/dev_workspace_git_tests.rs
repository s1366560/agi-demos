//! Integration from saved profile through Git preparation and scoped file access.
use super::{DevWorkspacePlugin, DEV_WORKSPACE_PLUGIN_ID as WORKSPACE};
use crate::plugins::cloud_hardening_tests::call_plugin_json;
use agistack_agent_runtime_contracts::AGENT_RUNTIME_PLUGIN_ID;
use agistack_dev_workspace_contracts::TOPIC_WORKSPACE_SNAPSHOT;
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use serde_json::{json, Value};
use std::{fs, sync::Arc};

async fn get(kernel: &HostKernel, path: &str, params: &[(&str, &str)]) -> (u16, Value) {
    let route = kernel.routes().match_route(WORKSPACE, "GET", path).unwrap();
    let resp = (route.handler)(PluginHttpRequest {
        method: "GET".to_owned(),
        plugin_id: WORKSPACE.to_owned(),
        relative_path: path.to_owned(),
        full_path: route.info.full_path,
        path_params: route.path_params,
        query: params
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        headers: Default::default(),
        body: Vec::new(),
        principal: PrincipalContext::local_desktop(),
        trace_id: "git-test".into(),
    })
    .await;
    (
        resp.status,
        serde_json::from_slice(resp.body_bytes()).unwrap(),
    )
}

#[tokio::test]
async fn inactive_workspace_git_selection_is_verified_without_switching_global_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let primary = base.join("docs");
    let repo = base.join("server");
    let active = base.join("active");
    for dir in [&primary, &repo, &active] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(repo.join("hello.txt"), "initial").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Tester"],
        &["config", "user.email", "test@example.com"],
        &["add", "hello.txt"],
        &["commit", "-q", "-m", "initial"],
    ] {
        let status = agistack_workspace_policy::git::command(&repo)
            .args(args)
            .status()
            .unwrap();
        assert!(status.success());
    }
    let kernel = HostKernel::new("desktop");
    kernel
        .mount_plugin(
            Arc::new(DevWorkspacePlugin::new(primary.clone())),
            None,
            None,
        )
        .await
        .unwrap();
    let (status, profile) = call_plugin_json(
        &kernel,
        WORKSPACE,
        "PUT",
        "/workspace/folders",
        Some(json!({"name":"Server and docs","folders":[primary,repo]})),
    )
    .await;
    assert_eq!(status, 200, "{profile}");
    assert_eq!(profile["workspaces"][0]["name"], "Server and docs");
    let (status, current) = call_plugin_json(
        &kernel,
        WORKSPACE,
        "POST",
        "/workspace/switch",
        Some(json!({"path":active,"revision":profile["revision"]})),
    )
    .await;
    assert_eq!(status, 200, "{current}");
    let id = profile["workspace_id"].as_str().unwrap();
    let revision = current["revision"].to_string();
    let params = [
        ("view", "options"),
        ("workspace_id", id),
        ("folder_root", repo.to_str().unwrap()),
        ("revision", &revision),
    ];
    let (status, options) = get(&kernel, "/worktrees", &params).await;
    assert_eq!(status, 200, "{options}");
    assert_eq!(options["branches"], json!(["main"]));
    assert_eq!(options["worktrees"][0]["path"], json!(repo));
    let create = |revision: Value, root: Value| {
        call_plugin_json(
            &kernel,
            WORKSPACE,
            "POST",
            "/worktrees",
            Some(
                json!({"workspace_id":id,"revision":revision,"folder_root":root,
            "mode":"new", "branch":"topic/xyz","base_ref":"refs/heads/main"}),
            ),
        )
    };
    assert_eq!(
        create(profile["revision"].clone(), json!(repo)).await.0,
        409
    );
    assert_eq!(
        create(current["revision"].clone(), json!(active)).await.0,
        403
    );
    let (status, tree) = create(current["revision"].clone(), json!(repo)).await;
    assert_eq!(status, 200, "{tree}");
    assert_eq!(tree["branch"], "topic/xyz");
    assert_eq!(tree["head"], options["worktrees"][0]["head"]);
    let selection = json!({"workspace_id":id, "revision":current["revision"],"folders":[
        {"source_root":repo, "path":tree["path"],"branch":"topic/xyz","head":null},
        {"source_root":primary,"path":primary,"branch":null,"head":null}
    ]});
    let event = EventEnvelope::new(
        TOPIC_WORKSPACE_SNAPSHOT,
        AGENT_RUNTIME_PLUGIN_ID,
        &PrincipalContext::local_desktop(),
        json!({"selection":selection}),
    );
    let verified = kernel.events().request_to(WORKSPACE, event).await.unwrap();
    assert_eq!(verified["binding"]["folders"][0]["head"], tree["head"]);
    let (status, listing) = get(
        &kernel,
        "/fs/list",
        &[
            ("selection", &selection.to_string()),
            ("folder_root", tree["path"].as_str().unwrap()),
        ],
    )
    .await;
    assert_eq!(status, 200, "{listing}");
    assert!(listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["path"] == "hello.txt"));
    let mut stale = selection.clone();
    stale["folders"][0]["branch"] = json!("main");
    assert_eq!(
        get(&kernel, "/files", &[("selection", &stale.to_string())])
            .await
            .0,
        409
    );
    let (_, final_profile) = get(&kernel, "/workspace", &[]).await;
    assert_eq!(final_profile["current_root"], json!(active));
    assert_eq!(final_profile["revision"], current["revision"]);
    kernel.dispose().await;
}
