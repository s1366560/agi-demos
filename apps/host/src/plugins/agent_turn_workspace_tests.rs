//! Exercise actual Agent -> EventBus -> workspace-tool requests across mounted roots.
use super::*;
use agistack_harness::event_bridge::session_tool_principal;
use agistack_harness::event_contracts::tool_invoke_topic;
use agistack_workspace_policy::workspace_snapshot_digest;

fn call(id: &str, name: &str, args: Value) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![],
        tool_calls: vec![ToolCallSpec {
            call_id: id.into(),
            name: name.into(),
            raw_arguments: args.to_string(),
        }],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    }
}

async fn mount_tools(kernel: &HostKernel, primary: &std::path::Path) {
    kernel
        .mount_plugin(
            Arc::new(WorkspaceToolsPlugin::from_config(
                std::sync::Arc::new(crate::plugins::workspace_sync::WorkspaceAdapter),
                primary.into(),
                "local".into(),
                SandboxMode::WorkspaceWrite,
                false,
                30_000,
                DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
            )),
            None,
            None,
        )
        .await
        .unwrap();
}

async fn switch(kernel: &HostKernel, roots: &[PathBuf]) {
    kernel
        .events()
        .publish(EventEnvelope::new(
            TOPIC_WORKSPACE_SWITCHED,
            "agistack.dev-workspace",
            &PrincipalContext::local_desktop(),
            json!({ "root": roots[0], "roots":roots }),
        ))
        .await;
}

#[tokio::test]
async fn default_agent_uses_secondary_mount_while_explicit_primary_is_isolated() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let primary = base.join("frontend");
    let extra = base.join("backend");
    fs::create_dir(&primary).unwrap();
    fs::create_dir(&extra).unwrap();
    fs::write(extra.join("note.txt"), "original").unwrap();
    let kernel = HostKernel::new("desktop");
    mount_tools(&kernel, &primary).await;
    let sqlite = SqliteStore::open_in_memory().unwrap();
    let model = ScriptedModel::new(vec![
        call("read-extra", "read", json!({"path":"backend/note.txt"})),
        call(
            "write-extra",
            "write",
            json!({"path":"backend/note.txt","content":"updated"}),
        ),
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "done".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        },
        call("read-pinned", "read", json!({"path":"backend/note.txt"})),
    ]);
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::FullAccess,
            default_workspace_root: Some(primary.clone()),
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::new(model),
    )
    .with_event_bus(kernel.events().clone())
    .with_fs_factory(Arc::new(|ws| Arc::new(LocalFileSystemAdapter::new(ws))))
    .into_arc();
    kernel
        .mount_plugin(
            Arc::new(test_agent(harness.clone(), "full_access".into())),
            None,
            None,
        )
        .await
        .unwrap();
    switch(&kernel, &[primary.clone(), extra.clone()]).await;
    for (session_id, root) in [
        ("default-roots", None),
        ("pinned", Some(primary.display().to_string())),
    ] {
        harness
            .create_session_header_if_absent_for_tenant(session_id, "default", None, None, root)
            .await
            .unwrap();
        harness
            .send_message(session_id, "verify workspace", None)
            .await
            .unwrap();
        let log = harness.load_session(session_id).await.unwrap();
        let results: Vec<bool> = log
            .events()
            .iter()
            .filter_map(|event| match &event.payload {
                SessionEventPayload::ToolResult { is_error, .. } => Some(*is_error),
                _ => None,
            })
            .collect();
        if session_id == "pinned" {
            assert_eq!(results, vec![true]);
        } else {
            assert_eq!(results, vec![false, false], "{log:?}");
        }
    }
    assert_eq!(
        fs::read_to_string(extra.join("note.txt")).unwrap(),
        "updated"
    );
    assert!(!primary.join("backend/note.txt").exists());
    kernel.dispose().await;
}

#[tokio::test]
async fn stale_snapshot_or_untrusted_overrides_deny_writes_before_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let primary = base.join("primary");
    let extra = base.join("secondary");
    fs::create_dir(&primary).unwrap();
    fs::create_dir(&extra).unwrap();
    let kernel = HostKernel::new("desktop");
    mount_tools(&kernel, &primary).await;
    let roots = vec![primary.clone(), extra.clone()];
    switch(&kernel, &roots).await;
    let event = |source: &str, root: &std::path::Path, snapshot: Option<&[PathBuf]>| {
        let mut body = json!({"session_id":"test", "workspace_root":root,
                              "arguments":{"path":"note.txt", "content":"forbidden"}});
        if let Some(snapshot) = snapshot {
            body["workspace_snapshot"] = json!(workspace_snapshot_digest(snapshot).unwrap());
        }
        EventEnvelope::new(
            tool_invoke_topic("write"),
            source,
            &session_tool_principal("default", "test"),
            body,
        )
    };
    assert!(kernel
        .events()
        .request(event("plugin.other", &primary, Some(&roots)))
        .await
        .is_err());
    assert!(kernel
        .events()
        .request(event("plugin.other", &extra, None))
        .await
        .is_err());
    // Inserting or reordering a secondary mount can change path labels even
    // if all previous folders are still present.
    let another = base.join("another");
    fs::create_dir(&another).unwrap();
    let expanded = [primary.clone(), extra.clone(), another.clone()];
    switch(&kernel, &expanded).await;
    assert!(kernel
        .events()
        .request(event(AGENT_RUNTIME_PLUGIN_ID, &primary, Some(&roots)))
        .await
        .is_err());
    switch(&kernel, &[primary.clone(), another, extra.clone()]).await;
    assert!(kernel
        .events()
        .request(event(AGENT_RUNTIME_PLUGIN_ID, &primary, Some(&expanded)))
        .await
        .is_err());
    switch(&kernel, std::slice::from_ref(&primary)).await;
    assert!(kernel
        .events()
        .request(event(AGENT_RUNTIME_PLUGIN_ID, &primary, Some(&roots)))
        .await
        .is_err());
    assert!(!primary.join("note.txt").exists());
    assert!(!extra.join("note.txt").exists());
    kernel.dispose().await;
}

#[cfg(unix)]
#[test]
fn pinned_session_rejects_a_directory_replaced_by_a_symlink() {
    let tmp = tempfile::tempdir().unwrap();
    let granted = tmp.path().join("pinned");
    let other = tmp.path().join("other");
    fs::create_dir(&granted).unwrap();
    fs::create_dir(&other).unwrap();
    let pinned =
        authorize_workspace_root_for_execution_with_env(&granted, None, false, false, None)
            .unwrap();
    fs::remove_dir(&pinned).unwrap();
    std::os::unix::fs::symlink(&other, &pinned).unwrap();
    assert!(
        authorize_workspace_root_for_execution_with_env(&pinned, None, false, false, None).is_err()
    );
}
