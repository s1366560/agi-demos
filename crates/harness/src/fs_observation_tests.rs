use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agistack_core::agent::session::{ContentBlock, ToolCallSpec};
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{
    SpillPolicyConfig, ToolExecutionPipeline, ToolRiskMetadata, ToolStep,
};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::Volatile;
use async_trait::async_trait;
use serde_json::{json, Value};

use super::*;
use crate::guards::{ApprovalLedger, PermissionPreset, PermissionPresetPolicy};
use agistack_plan_todo::{ExecutionMode, PlanModePolicy, PlanService};

struct LocalDiskToolHost {
    ws: PathBuf,
}

#[async_trait]
impl ToolHost for LocalDiskToolHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["read".into(), "write".into(), "edit".into(), "patch".into()]
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let v: Value = serde_json::from_str(input_json).unwrap();
        let path = v["path"].as_str().unwrap();
        let target = local_resolve_target(&self.ws, path)?;
        match tool {
            "read" => {
                let bytes = fs::read(&target.target_key)
                    .map_err(|e| CoreError::Tool(format!("FS_NOT_FOUND: {e}")))?;
                let info = local_stat_target(&target)?.unwrap();
                Ok(json!({
                    "path": path,
                    "resolved": target.target_key,
                    "fs_version": info.version.as_str(),
                    "content": String::from_utf8_lossy(&bytes),
                })
                .to_string())
            }
            "write" => {
                let content = v["content"].as_str().unwrap();
                fs::write(&target.target_key, content).unwrap();
                let info = local_stat_target(&target)?.unwrap();
                Ok(json!({
                    "path": path,
                    "resolved": target.target_key,
                    "fs_version": info.version.as_str(),
                })
                .to_string())
            }
            "edit" => {
                let old = v["old_text"].as_str().unwrap();
                let new = v["new_text"].as_str().unwrap();
                let orig = fs::read_to_string(&target.target_key).unwrap();
                let updated = orig.replacen(old, new, 1);
                fs::write(&target.target_key, updated).unwrap();
                let info = local_stat_target(&target)?.unwrap();
                Ok(json!({
                    "path": path,
                    "resolved": target.target_key,
                    "fs_version": info.version.as_str(),
                })
                .to_string())
            }
            _ => Err(CoreError::Tool("unsupported".into())),
        }
    }
}

struct MemSpill(Mutex<BTreeMap<(String, String), String>>);

#[async_trait]
impl SpillStorePort for MemSpill {
    async fn save(&self, sid: &str, id: &str, content: &str) -> CoreResult<()> {
        self.0
            .lock()
            .unwrap()
            .insert((sid.into(), id.into()), content.into());
        Ok(())
    }
    async fn load(&self, sid: &str, id: &str) -> CoreResult<Option<Arc<str>>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .get(&(sid.into(), id.into()))
            .map(|s| Arc::<str>::from(s.as_str())))
    }
}

fn make_step() -> ToolStep {
    ToolStep::from_definitions(
        vec![
            ToolDefinition::new("read", "read", json!({})),
            ToolDefinition::new("write", "write", json!({})),
            ToolDefinition::new("edit", "edit", json!({})),
            ToolDefinition::new("patch", "patch", json!({})),
        ],
        &["read"],
    )
    .with_risk("write", ToolRiskMetadata::workspace_write())
    .with_risk("edit", ToolRiskMetadata::workspace_write())
    .with_risk("patch", ToolRiskMetadata::workspace_write())
}

#[tokio::test]
async fn enforces_read_before_write_stale_cas_aliases_spill_capture_and_session_isolation() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    fs::write(dir_a.path().join("exist.txt"), "aaaa\n").unwrap();
    fs::write(dir_b.path().join("exist.txt"), "bbbb\n").unwrap();

    let policy = FsObservationPolicy::new(None);
    policy.set_session_workspace("sess-a", dir_a.path().to_path_buf());
    policy.set_session_workspace("sess-b", dir_b.path().to_path_buf());

    let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig {
        max_inline_bytes: 256,
    });
    pipe.add_pre_policy(Arc::new(policy.clone()));
    pipe.add_around_middleware(Arc::new(policy.clone()));
    let step = make_step();
    let host_a = LocalDiskToolHost {
        ws: dir_a.path().to_path_buf(),
    };
    let host_b = LocalDiskToolHost {
        ws: dir_b.path().to_path_buf(),
    };
    let spill = MemSpill(Mutex::new(BTreeMap::new()));

    // 1. Unread edit and unread overwrite on existing file are both denied (FS_NOT_OBSERVED).
    let unread_edit = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c1".into(),
                name: "edit".into(),
                raw_arguments: json!({"path":"exist.txt","old_text":"aaaa","new_text":"zzzz"})
                    .to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(unread_edit.is_error);
    assert_eq!(unread_edit.error.unwrap().code, "FS_NOT_OBSERVED");

    let unread_write = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c2".into(),
                name: "write".into(),
                raw_arguments: json!({"path":"exist.txt","content":"overwrite"}).to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(unread_write.is_error);
    assert_eq!(unread_write.error.unwrap().code, "FS_NOT_OBSERVED");

    // 2. Writing a brand-new unseen file succeeds (CreateIfAbsent) and records Present(v1).
    let create_new = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c3".into(),
                name: "write".into(),
                raw_arguments: json!({"path":"brand_new.txt","content":"v1\n"}).to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(!create_new.is_error);

    // Follow-up edit on the newly created file succeeds without an extra read.
    let edit_new = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c4".into(),
                name: "edit".into(),
                raw_arguments: json!({"path":"./brand_new.txt","old_text":"v1","new_text":"v2"})
                    .to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(!edit_new.is_error);
    assert_eq!(
        fs::read_to_string(dir_a.path().join("brand_new.txt")).unwrap(),
        "v2\n"
    );

    // 3. Large read (> max_inline_bytes, spilled!) STILL captures fs_version before spill.
    let big_content = "X".repeat(1024);
    fs::write(dir_a.path().join("big.txt"), &big_content).unwrap();
    let big_read = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c-big".into(),
                name: "read".into(),
                raw_arguments: json!({"path":"./big.txt"}).to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(!big_read.is_error);
    assert!(matches!(
        big_read.content[0],
        ContentBlock::SpillPreview { .. }
    ));

    // Edit via normalized alias ("big.txt" after reading "./big.txt") succeeds!
    let edit_big = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c-big-edit".into(),
                name: "edit".into(),
                raw_arguments: json!({"path":"big.txt","old_text":"XXXX","new_text":"YYYY"})
                    .to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(!edit_big.is_error);

    // 4. Read -> same-length external mutation -> stale edit/write rejected without clobbering.
    let read_a = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c-ra".into(),
                name: "read".into(),
                raw_arguments: json!({"path":"exist.txt"}).to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(!read_a.is_error);
    fs::write(dir_a.path().join("exist.txt"), "cccc\n").unwrap();

    let stale = pipe
        .execute_call(
            "sess-a",
            &ToolCallSpec {
                call_id: "c-stale".into(),
                name: "edit".into(),
                raw_arguments: json!({"path":"exist.txt","old_text":"cccc","new_text":"dddd"})
                    .to_string(),
            },
            &step,
            &host_a,
            Some(&spill),
            None,
        )
        .await;
    assert!(stale.is_error);
    assert_eq!(stale.error.unwrap().code, "FS_STALE_VERSION");
    assert_eq!(
        fs::read_to_string(dir_a.path().join("exist.txt")).unwrap(),
        "cccc\n"
    );

    // 5. Concurrent session B with distinct workspace root does not collide with session A.
    let read_b = pipe
        .execute_call(
            "sess-b",
            &ToolCallSpec {
                call_id: "c-rb".into(),
                name: "read".into(),
                raw_arguments: json!({"path":"exist.txt"}).to_string(),
            },
            &step,
            &host_b,
            Some(&spill),
            None,
        )
        .await;
    assert!(!read_b.is_error);
    let edit_b = pipe
        .execute_call(
            "sess-b",
            &ToolCallSpec {
                call_id: "c-eb".into(),
                name: "edit".into(),
                raw_arguments: json!({"path":"exist.txt","old_text":"bbbb","new_text":"BETA"})
                    .to_string(),
            },
            &step,
            &host_b,
            Some(&spill),
            None,
        )
        .await;
    assert!(!edit_b.is_error);

    // 6. clear_session wipes sess-a observations while preserving sess-b.
    let key_a = local_resolve_target(dir_a.path(), "exist.txt")
        .unwrap()
        .target_key;
    let key_b = local_resolve_target(dir_b.path(), "exist.txt")
        .unwrap()
        .target_key;
    assert!(policy.observation("sess-a", &key_a).is_some());
    assert!(policy.observation("sess-b", &key_b).is_some());
    policy.clear_session("sess-a");
    assert!(policy.observation("sess-a", &key_a).is_none());
    assert!(policy.observation("sess-b", &key_b).is_some());
}

#[tokio::test]
async fn plan_mode_and_read_only_preset_run_before_fs_observation_policy() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("exist.txt"), "hello").unwrap();

    let plans = PlanService::new();
    plans.set_mode("s-order", ExecutionMode::Plan);
    let preset = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
    let fs_obs = FsObservationPolicy::new(Some(dir.path().to_path_buf()));

    let mut pipe = ToolExecutionPipeline::default();
    pipe.add_pre_policy(Arc::new(PlanModePolicy::new(plans.clone())));
    pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
        Arc::clone(&preset),
        ApprovalLedger::new(),
    )));
    pipe.add_pre_policy(Arc::new(fs_obs));

    let step = make_step();
    let host = LocalDiskToolHost {
        ws: dir.path().to_path_buf(),
    };
    let call = ToolCallSpec {
        call_id: "c-w".into(),
        name: "write".into(),
        raw_arguments: json!({"path":"exist.txt","content":"new"}).to_string(),
    };

    // Plan Mode must fire FIRST.
    let plan_res = pipe
        .execute_call("s-order", &call, &step, &host, None, None)
        .await;
    assert_eq!(plan_res.error.unwrap().code, "PLAN_MODE_READ_ONLY");

    // Disable Plan Mode -> ReadOnly preset must fire BEFORE FS_NOT_OBSERVED.
    plans.set_mode("s-order", ExecutionMode::Execute);
    let ro_res = pipe
        .execute_call("s-order", &call, &step, &host, None, None)
        .await;
    assert_eq!(ro_res.error.unwrap().code, "PERMISSION_READ_ONLY");

    // FullAccess -> now FsObservationPolicy fires FS_NOT_OBSERVED!
    preset.set(PermissionPreset::FullAccess);
    let fs_res = pipe
        .execute_call("s-order", &call, &step, &host, None, None)
        .await;
    assert_eq!(fs_res.error.unwrap().code, "FS_NOT_OBSERVED");
}

#[tokio::test]
async fn unauthorized_workspace_validator_denies_without_stat_or_file_existence_oracle() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let allowed = tempfile::tempdir().unwrap();
    let forbidden = tempfile::tempdir().unwrap();
    fs::write(forbidden.path().join("existing.txt"), "SECRET").unwrap();

    let allowed_canon = fs::canonicalize(allowed.path()).unwrap();
    let factory_calls = Arc::new(AtomicUsize::new(0));
    let factory_calls_c = Arc::clone(&factory_calls);

    struct CountingStubFs;
    #[async_trait]
    impl FileSystemPort for CountingStubFs {
        async fn resolve(&self, _path: &str, _cwd: Option<&str>) -> FsResult<FsTarget> {
            panic!("FsPort must never be called for an unauthorized workspace");
        }
        async fn stat(&self, _target: &FsTarget) -> FsResult<Option<FsInfo>> {
            panic!("FsPort::stat must never be called for an unauthorized workspace");
        }
        async fn read(&self, _target: &FsTarget) -> FsResult<(Vec<u8>, FsVersion)> {
            unreachable!()
        }
        async fn write_atomic(
            &self,
            _target: &FsTarget,
            _bytes: &[u8],
            _intent: FsWriteIntent,
        ) -> FsResult<agistack_core::fs_port::FsWriteOutcome> {
            unreachable!()
        }
        async fn edit(
            &self,
            _target: &FsTarget,
            _req: &agistack_core::fs_port::FsEditRequest,
            _expected_version: Option<&FsVersion>,
        ) -> FsResult<agistack_core::fs_port::FsEditOutcome> {
            unreachable!()
        }
        async fn patch(
            &self,
            _target: &FsTarget,
            _unified_diff: &str,
            _expected_version: Option<&FsVersion>,
        ) -> FsResult<agistack_core::fs_port::FsPatchOutcome> {
            unreachable!()
        }
        async fn list(
            &self,
            _target: &FsTarget,
            _max_depth: usize,
        ) -> FsResult<Vec<agistack_core::fs_port::FsDirEntry>> {
            unreachable!()
        }
        async fn glob(&self, _pattern: &str, _cwd: Option<&str>) -> FsResult<Vec<String>> {
            unreachable!()
        }
        async fn grep(
            &self,
            _pattern: &str,
            _target: &FsTarget,
            _max_matches: usize,
        ) -> FsResult<Vec<agistack_core::fs_port::FsGrepHit>> {
            unreachable!()
        }
    }

    let policy = FsObservationPolicy::new(Some(allowed_canon.clone()));
    policy.set_fs_factory(Arc::new(move |_ws| {
        factory_calls_c.fetch_add(1, Ordering::SeqCst);
        Arc::new(CountingStubFs)
    }));
    let allowed_for_val = allowed_canon.clone();
    policy.set_workspace_validator(Arc::new(move |ws, _default_ws, is_superadmin| {
        let canon = fs::canonicalize(ws).map_err(|e| e.to_string())?;
        if !is_superadmin && !canon.starts_with(&allowed_for_val) {
            return Err("escapes cloud tenant default workspace".into());
        }
        Ok(canon)
    }));
    policy.set_session_workspace("s-oracle", forbidden.path().to_path_buf());

    let mk_view = |name: &str, path: &str| ToolExecutionView {
        session_id: "s-oracle".into(),
        call_id: "c1".into(),
        root_call_id: "c1".into(),
        name: name.into(),
        risk: ToolRiskMetadata::workspace_write(),
        arguments: Arc::new(json!({ "path": path, "content": "x" })),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    };

    // Both existing and nonexistent files produce identical WORKSPACE_ROOT_DENIED with 0 stat calls!
    let d_exist = policy.evaluate(&mk_view("write", "existing.txt")).await;
    let d_missing = policy.evaluate(&mk_view("write", "nonexistent.txt")).await;
    let d_read = policy.evaluate(&mk_view("read", "existing.txt")).await;
    assert_eq!(d_exist, d_missing);
    match d_exist {
        PreToolDecision::Deny { code, reason } => {
            assert_eq!(code, "FS_PERMISSION_DENIED");
            assert!(reason.contains("WORKSPACE_ROOT_DENIED"));
        }
        other => panic!("expected WORKSPACE_ROOT_DENIED, got {other:?}"),
    }
    assert!(matches!(
        d_read,
        PreToolDecision::Deny { ref code, ref reason }
            if code == "FS_PERMISSION_DENIED" && reason.contains("WORKSPACE_ROOT_DENIED")
    ));
    assert_eq!(
        factory_calls.load(Ordering::SeqCst),
        0,
        "unauthorized workspace must trigger 0 FsPort calls"
    );

    // Superadmin session is authorized by validator; clear_session resets superadmin back to false.
    policy.set_session_superadmin("s-oracle", true);
    let super_read = policy.evaluate(&mk_view("read", "existing.txt")).await;
    assert_eq!(super_read, PreToolDecision::Allow);

    policy.clear_session("s-oracle");
    policy.set_session_workspace("s-oracle", forbidden.path().to_path_buf());
    let after_clear = policy.evaluate(&mk_view("read", "existing.txt")).await;
    assert!(matches!(
        after_clear,
        PreToolDecision::Deny { ref code, .. } if code == "FS_PERMISSION_DENIED"
    ));
}

#[test]
fn set_session_workspace_clears_stale_relative_aliases_on_switch() {
    let policy = FsObservationPolicy::new(None);
    policy.set_session_workspace("s-alias", PathBuf::from("/virtual/ws-a"));
    policy.record_alias("s-alias", "note.txt", "/virtual/ws-a/note.txt".into());
    assert_eq!(
        policy.resolve_alias_key("s-alias", "note.txt"),
        "/virtual/ws-a/note.txt"
    );

    // Re-setting the SAME workspace preserves aliases.
    policy.set_session_workspace("s-alias", PathBuf::from("/virtual/ws-a"));
    assert_eq!(
        policy.resolve_alias_key("s-alias", "note.txt"),
        "/virtual/ws-a/note.txt"
    );

    // Switching to a DIFFERENT workspace clears stale relative aliases.
    policy.set_session_workspace("s-alias", PathBuf::from("/virtual/ws-b"));
    assert_eq!(policy.resolve_alias_key("s-alias", "note.txt"), "note.txt");
}

#[tokio::test]
async fn derive_write_intent_returns_create_if_absent_for_unobserved_edit_and_patch() {
    let dir = tempfile::tempdir().unwrap();
    let policy = FsObservationPolicy::new(Some(dir.path().to_path_buf()));
    let args = json!({ "path": "target.txt" });

    for tool in ["write", "edit", "patch"] {
        assert_eq!(
            policy
                .derive_write_intent("s-intent", None, tool, &args)
                .await,
            Some(FsWriteIntent::CreateIfAbsent),
            "{tool} with no observation must fail closed to CreateIfAbsent"
        );
    }

    let target = local_resolve_target(dir.path(), "target.txt").unwrap();
    policy.record_absent("s-intent", target.target_key.clone());
    for tool in ["write", "edit", "patch"] {
        assert_eq!(
            policy
                .derive_write_intent("s-intent", None, tool, &args)
                .await,
            Some(FsWriteIntent::CreateIfAbsent),
            "{tool} with Absent observation must fail closed to CreateIfAbsent"
        );
    }

    let v1 = FsVersion::new("v1-hash");
    policy.record_present("s-intent", target.target_key, v1.clone());
    for tool in ["write", "edit", "patch"] {
        assert_eq!(
            policy
                .derive_write_intent("s-intent", None, tool, &args)
                .await,
            Some(FsWriteIntent::ReplaceIfVersion {
                version: v1.clone()
            })
        );
    }
}

#[tokio::test]
async fn evaluate_fails_closed_on_io_and_permission_errors_while_passing_through_path_escape() {
    #[derive(Clone, Copy)]
    enum StubErr {
        Io,
        PermissionDenied,
        PathEscape,
    }

    struct ErrFs(StubErr);

    #[async_trait]
    impl FileSystemPort for ErrFs {
        async fn resolve(&self, path: &str, _cwd: Option<&str>) -> FsResult<FsTarget> {
            match self.0 {
                StubErr::Io => Err(FsError::Io {
                    path: path.into(),
                    message: "disk io error".into(),
                }),
                StubErr::PermissionDenied => Err(FsError::PermissionDenied {
                    path: path.into(),
                    message: "chmod 000 denied".into(),
                }),
                StubErr::PathEscape => Err(FsError::PathEscape {
                    path: path.into(),
                    message: "PATH_ESCAPE_DENIED".into(),
                }),
            }
        }
        async fn stat(&self, _target: &FsTarget) -> FsResult<Option<FsInfo>> {
            unreachable!()
        }
        async fn read(&self, _target: &FsTarget) -> FsResult<(Vec<u8>, FsVersion)> {
            unreachable!()
        }
        async fn write_atomic(
            &self,
            _target: &FsTarget,
            _bytes: &[u8],
            _intent: FsWriteIntent,
        ) -> FsResult<agistack_core::fs_port::FsWriteOutcome> {
            unreachable!()
        }
        async fn edit(
            &self,
            _target: &FsTarget,
            _req: &agistack_core::fs_port::FsEditRequest,
            _expected_version: Option<&FsVersion>,
        ) -> FsResult<agistack_core::fs_port::FsEditOutcome> {
            unreachable!()
        }
        async fn patch(
            &self,
            _target: &FsTarget,
            _unified_diff: &str,
            _expected_version: Option<&FsVersion>,
        ) -> FsResult<agistack_core::fs_port::FsPatchOutcome> {
            unreachable!()
        }
        async fn list(
            &self,
            _target: &FsTarget,
            _max_depth: usize,
        ) -> FsResult<Vec<agistack_core::fs_port::FsDirEntry>> {
            unreachable!()
        }
        async fn glob(&self, _pattern: &str, _cwd: Option<&str>) -> FsResult<Vec<String>> {
            unreachable!()
        }
        async fn grep(
            &self,
            _pattern: &str,
            _target: &FsTarget,
            _max_matches: usize,
        ) -> FsResult<Vec<agistack_core::fs_port::FsGrepHit>> {
            unreachable!()
        }
    }

    let dir = tempfile::tempdir().unwrap();
    let mk_view = || ToolExecutionView {
        session_id: "s-err".into(),
        call_id: "c1".into(),
        root_call_id: "c1".into(),
        name: "write".into(),
        risk: ToolRiskMetadata::workspace_write(),
        arguments: Arc::new(json!({ "path": "x.txt", "content": "hi" })),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    };

    let p_io = FsObservationPolicy::new(Some(dir.path().to_path_buf()));
    p_io.set_fs_factory(Arc::new(|_| Arc::new(ErrFs(StubErr::Io))));
    assert!(matches!(
        p_io.evaluate(&mk_view()).await,
        PreToolDecision::Deny { ref code, .. } if code == "FS_IO_ERROR"
    ));

    let p_perm = FsObservationPolicy::new(Some(dir.path().to_path_buf()));
    p_perm.set_fs_factory(Arc::new(|_| Arc::new(ErrFs(StubErr::PermissionDenied))));
    assert!(matches!(
        p_perm.evaluate(&mk_view()).await,
        PreToolDecision::Deny { ref code, .. } if code == "FS_PERMISSION_DENIED"
    ));

    let p_esc = FsObservationPolicy::new(Some(dir.path().to_path_buf()));
    p_esc.set_fs_factory(Arc::new(|_| Arc::new(ErrFs(StubErr::PathEscape))));
    assert_eq!(p_esc.evaluate(&mk_view()).await, PreToolDecision::Allow);
}

#[cfg(unix)]
#[tokio::test]
async fn unread_intra_workspace_symlink_returns_symlink_write_denied_while_external_and_dangling_preserve_escape(
) {
    let ws = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir_all(ws.path().join("sub")).unwrap();
    fs::write(ws.path().join("real.txt"), "SAFE\n").unwrap();
    fs::write(outside.path().join("secret.txt"), "OUTSIDE\n").unwrap();

    std::os::unix::fs::symlink(ws.path().join("real.txt"), ws.path().join("link.txt")).unwrap();
    std::os::unix::fs::symlink(
        ws.path().join("missing.txt"),
        ws.path().join("dangling.txt"),
    )
    .unwrap();
    std::os::unix::fs::symlink(outside.path().join("secret.txt"), ws.path().join("esc.txt"))
        .unwrap();

    let policy = FsObservationPolicy::new(Some(ws.path().to_path_buf()));
    let mk_view = |tool: &str, path: &str| ToolExecutionView {
        session_id: "s-sym".into(),
        call_id: "c1".into(),
        root_call_id: "c1".into(),
        name: tool.into(),
        risk: ToolRiskMetadata::workspace_write(),
        arguments: Arc::new(json!({ "path": path, "content": "pwn" })),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        cancel: None,
    };

    for tool in ["write", "edit", "patch"] {
        for raw in ["link.txt", "sub/../link.txt"] {
            match policy.evaluate(&mk_view(tool, raw)).await {
                PreToolDecision::Deny { code, reason } => {
                    assert_eq!(code, "FS_PERMISSION_DENIED");
                    assert!(
                        reason.contains("SYMLINK_WRITE_DENIED"),
                        "expected SYMLINK_WRITE_DENIED for {tool} {raw}, got {reason}"
                    );
                }
                other => panic!("expected SYMLINK_WRITE_DENIED for {tool} {raw}, got {other:?}"),
            }
        }
    }
    assert_eq!(
        fs::read_to_string(ws.path().join("real.txt")).unwrap(),
        "SAFE\n"
    );

    // External and dangling symlinks pass through so LocalFileSystemAdapter emits FS_PATH_ESCAPE.
    assert_eq!(
        policy.evaluate(&mk_view("write", "esc.txt")).await,
        PreToolDecision::Allow
    );
    assert_eq!(
        policy.evaluate(&mk_view("write", "dangling.txt")).await,
        PreToolDecision::Allow
    );
}
