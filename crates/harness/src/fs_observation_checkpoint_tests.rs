use super::*;
use serde_json::json;
use std::fs;

fn successful(log: &mut SessionLog, id: &str, path: &str, result: Value) {
    log.append(
        Event::ToolCall {
            turn: 1,
            step: 1,
            call_id: id.into(),
            name: "write".into(),
            raw_arguments: json!({"path":path}).to_string(),
        },
        1,
        None,
        vec![],
        "g",
        false,
    )
    .unwrap();
    log.append(
        Event::ToolResult {
            turn: 1,
            step: 1,
            call_id: id.into(),
            is_error: false,
            content: vec![ContentBlock::Text {
                text: result.to_string(),
            }],
            error: None,
            meta: None,
        },
        2,
        Some(agistack_core::agent::session::SurfaceOp::Append),
        vec![],
        "g",
        false,
    )
    .unwrap();
}

fn result(root: &Path) -> Value {
    let target = local_resolve_target(root, "test.txt").unwrap();
    let info = local_stat_target(&target).unwrap().unwrap();
    json!({"resolved":target.target_key,"fs_version":info.version})
}

#[tokio::test]
async fn checkpoint_uses_last_version_across_aliases_and_rechecks_all_resume_ancestors() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("test.txt");
    let mut log = SessionLog::new("s");
    fs::write(&file, "old").unwrap();
    successful(&mut log, "a", "test.txt", result(dir.path()));
    fs::write(&file, "new").unwrap();
    successful(&mut log, "b", "./test.txt", result(dir.path()));
    log.append(
        Event::PluginCustom {
            plugin_id: "agistack.agent-runtime".into(),
            event_type: "operation.bound.v1".into(),
            payload: json!({"turn":2,"parent":{"turn":1}}),
        },
        3,
        None,
        vec![],
        "g",
        false,
    )
    .unwrap();

    let policy = FsObservationPolicy::default();
    policy.set_session_workspace("s", dir.path().to_path_buf());
    policy.verify_checkpoint(&log, 2).await.unwrap();
    fs::write(&file, "modified externally").unwrap();
    let error = policy.verify_checkpoint(&log, 2).await.unwrap_err();
    assert!(!error.to_string().contains("test.txt"));
    fs::remove_file(&file).unwrap();
    assert!(policy.verify_checkpoint(&log, 2).await.is_err());
}

#[tokio::test]
async fn checkpoint_rejects_forged_target_missing_version_and_revoked_workspace() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("test.txt"), "ok").unwrap();
    let policy = FsObservationPolicy::default();
    policy.set_session_workspace("s", dir.path().to_path_buf());
    let mut log = SessionLog::new("s");
    successful(&mut log, "a", "different.txt", result(dir.path()));
    assert!(policy.verify_checkpoint(&log, 1).await.is_err());
    let mut log = SessionLog::new("s");
    successful(&mut log, "b", "test.txt", json!({}));
    assert!(policy.verify_checkpoint(&log, 1).await.is_err());

    let mut log = SessionLog::new("s");
    successful(&mut log, "c", "test.txt", result(dir.path()));
    policy.set_workspace_validator(Arc::new(|_, _, _| Err("private reason".into())));
    policy.set_fs_factory(Arc::new(|_| panic!("must not access revoked filesystem")));
    assert!(!policy
        .verify_checkpoint(&log, 1)
        .await
        .unwrap_err()
        .to_string()
        .contains("private reason"));
}
