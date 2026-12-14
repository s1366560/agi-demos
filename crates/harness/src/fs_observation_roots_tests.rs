use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use serde_json::json;
use std::fs;

use super::*;

fn request(path: &str) -> ToolExecutionView {
    ToolExecutionView {
        session_id: "multi".into(),
        call_id: "call".into(),
        root_call_id: "call".into(),
        name: "write".into(),
        arguments: Arc::new(json!({"path":path,"content":"verified"})),
        risk: ToolRiskMetadata::workspace_write(),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    }
}

#[tokio::test]
async fn labeled_writes_only_accept_the_observation_of_the_selected_root() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let web = base.join("web");
    let api = base.join("api");
    fs::create_dir_all(web.join("api")).unwrap();
    fs::create_dir_all(&api).unwrap();
    // The primary contains a directory shadowed by the secondary root's label.
    fs::write(web.join("api/lib.rs"), "primary").unwrap();
    fs::write(api.join("lib.rs"), "worker").unwrap();
    let policy = FsObservationPolicy::new(Some(web.clone()));
    policy.set_session_workspaces("multi", vec![web.clone(), api.clone()]);
    let primary = local_resolve_target(&web, "api/lib.rs").unwrap();
    let version = local_stat_target(&primary).unwrap().unwrap().version;
    policy.record_present("multi", primary.target_key, version);
    let view = request("api/lib.rs");
    assert!(
        matches!(policy.evaluate(&view).await,PreToolDecision::Deny{code,..} if code=="FS_NOT_OBSERVED")
    );
    let target = local_resolve_target(&api, "lib.rs").unwrap();
    let version = local_stat_target(&target).unwrap().unwrap().version;
    policy.record_present("multi", target.target_key.clone(), version.clone());
    assert_eq!(policy.evaluate(&view).await, PreToolDecision::Allow);
    assert_eq!(
        policy
            .derive_write_intent("multi", web.to_str(), "write", &view.arguments)
            .await,
        Some(FsWriteIntent::ReplaceIfVersion { version })
    );
    fs::write(api.join("lib.rs"), "change").unwrap();
    assert!(
        matches!(policy.evaluate(&view).await,PreToolDecision::Deny{code,..} if code=="FS_STALE_VERSION")
    );
    policy.set_session_workspace("multi", web);
    assert!(policy.observation("multi", &target.target_key).is_none());
    assert!(
        matches!(policy.evaluate(&view).await,PreToolDecision::Deny{code,..} if code=="FS_NOT_OBSERVED")
    );
}

#[tokio::test]
async fn revoked_or_missing_folder_never_rebinds_a_pending_write_to_primary() {
    let temp = tempfile::tempdir().unwrap();
    let web = temp.path().canonicalize().unwrap();
    let api = web.join("api");
    fs::create_dir_all(&api).unwrap();
    let policy = FsObservationPolicy::new(Some(web.clone()));
    policy.set_session_workspaces("multi", vec![web.clone(), api.clone()]);
    let view = request("api/new.txt");
    fs::remove_dir(&api).unwrap();
    assert!(
        matches!(policy.evaluate(&view).await,PreToolDecision::Deny{code,..} if code=="FS_PERMISSION_DENIED")
    );
    fs::create_dir(&api).unwrap();
    policy.set_workspace_validator(Arc::new(move |path, _, _| {
        if path == api {
            Err("revoked".to_owned())
        } else {
            Ok(path.to_path_buf())
        }
    }));
    assert!(
        matches!(policy.evaluate(&view).await,PreToolDecision::Deny{code,..} if code=="FS_PERMISSION_DENIED")
    );
}

#[tokio::test]
async fn empty_snapshot_distinguishes_unmounted_host_from_standalone_tool_bus() {
    let policy = FsObservationPolicy::new(None);
    policy.set_session_workspaces("multi", Vec::new());
    let view = request("new.txt");
    assert_eq!(policy.evaluate(&view).await, PreToolDecision::Allow);
    policy.set_workspace_validator(Arc::new(|_, _, _| panic!("no root to validate")));
    assert!(
        matches!(policy.evaluate(&view).await, PreToolDecision::Deny { code, .. } if code == "FS_PERMISSION_DENIED")
    );
}
