use std::sync::Mutex;

use super::*;
use crate::ports::CoreResult;

struct DenyDeleteGuard;
impl ToolGuard for DenyDeleteGuard {
    fn check(&self, exec: &ToolExecutionView) -> Option<ToolGuardDenial> {
        (exec.name == "delete_file").then(|| ToolGuardDenial {
            reason: "destructive delete blocked by guard".into(),
            code: "GUARD_DENIED".into(),
        })
    }
}

struct AllowAllPolicy;
#[async_trait]
impl PreExecutePolicy for AllowAllPolicy {
    async fn evaluate(&self, _exec: &ToolExecutionView) -> PreToolDecision {
        PreToolDecision::Allow
    }
}

struct EchoHost;
#[async_trait]
impl ToolHost for EchoHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["read".into(), "write".into()]
    }
    async fn call(&self, _tool: &str, input_json: &str) -> CoreResult<String> {
        Ok(input_json.to_string())
    }
}

#[test]
fn monotonic_guard_denies_even_when_policy_allows_and_partitions_batches() {
    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("read", "read", serde_json::json!({})),
            ToolDefinition::new("grep", "grep", serde_json::json!({})),
            ToolDefinition::new("delete_file", "del", serde_json::json!({})),
        ],
        &["read", "grep"],
    );
    let calls = vec![
        ToolCallSpec {
            call_id: "c1".into(),
            name: "read".into(),
            raw_arguments: "{}".into(),
        },
        ToolCallSpec {
            call_id: "c2".into(),
            name: "grep".into(),
            raw_arguments: "{}".into(),
        },
        ToolCallSpec {
            call_id: "c3".into(),
            name: "delete_file".into(),
            raw_arguments: "{}".into(),
        },
    ];
    let batches = partition_tool_batch(&calls, &step);
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].0, ToolExecutionMode::Parallel);
    assert_eq!(batches[0].1.len(), 2);
    assert_eq!(batches[1].0, ToolExecutionMode::Exclusive);

    let mut pipe = ToolExecutionPipeline::default();
    pipe.add_pre_policy(Arc::new(AllowAllPolicy));
    pipe.add_guard(Arc::new(DenyDeleteGuard));

    let res = futures::executor::block_on(
        pipe.execute_call("s1", &calls[2], &step, &EchoHost, None, None),
    );
    assert!(res.is_error);
    assert_eq!(res.error.unwrap().code, "GUARD_DENIED");
}

#[test]
fn tool_risk_metadata_defaults_fail_closed_and_flows_to_views() {
    assert_eq!(
        ToolRiskMetadata::default(),
        ToolRiskMetadata {
            read_only: false,
            mutating: true,
            elevated: true,
        }
    );

    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("read", "read", serde_json::json!({})),
            ToolDefinition::new("write", "write", serde_json::json!({})),
            ToolDefinition::new("bash", "bash", serde_json::json!({})),
        ],
        &["read"],
    )
    .with_risk("write", ToolRiskMetadata::workspace_write());

    assert_eq!(step.risk_for("read"), ToolRiskMetadata::read_only());
    assert_eq!(step.risk_for("write"), ToolRiskMetadata::workspace_write());
    assert_eq!(step.risk_for("bash"), ToolRiskMetadata::fail_closed());
    assert_eq!(step.risk_for("unknown"), ToolRiskMetadata::fail_closed());

    struct RecordingPolicy(Mutex<Vec<(String, ToolRiskMetadata)>>);
    #[async_trait]
    impl PreExecutePolicy for RecordingPolicy {
        async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
            self.0.lock().unwrap().push((exec.name.clone(), exec.risk));
            PreToolDecision::Allow
        }
    }

    struct ContextCaptureHost(Mutex<Vec<String>>);
    #[async_trait]
    impl ToolHost for ContextCaptureHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["write".into()]
        }
        async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
            Ok("{}".into())
        }
        async fn call_with_context(
            &self,
            call_id: &str,
            _tool: &str,
            _input_json: &str,
        ) -> CoreResult<ToolResult> {
            self.0.lock().unwrap().push(call_id.to_string());
            Ok(ToolResult::text(r#"{"ok":true}"#))
        }
    }

    let rec_policy = Arc::new(RecordingPolicy(Mutex::new(Vec::new())));
    let host = ContextCaptureHost(Mutex::new(Vec::new()));
    let mut pipe = ToolExecutionPipeline::default();
    pipe.add_pre_policy(rec_policy.clone());

    let call = ToolCallSpec {
        call_id: "call-ptc-99".into(),
        name: "write".into(),
        raw_arguments: r#"{"path":"a.txt"}"#.into(),
    };
    let out = futures::executor::block_on(pipe.execute_call("s1", &call, &step, &host, None, None));
    assert!(!out.is_error);
    assert_eq!(
        *rec_policy.0.lock().unwrap(),
        vec![("write".to_string(), ToolRiskMetadata::workspace_write())]
    );
    assert_eq!(*host.0.lock().unwrap(), vec!["call-ptc-99".to_string()]);
}

#[test]
fn structured_tool_error_code_extracts_fs_and_path_codes() {
    assert_eq!(
        extract_structured_tool_error_code("tool error: FS_STALE_VERSION: file changed"),
        Some("FS_STALE_VERSION")
    );
    assert_eq!(
        extract_structured_tool_error_code("runtime error: FS_NOT_OBSERVED: must read first"),
        Some("FS_NOT_OBSERVED")
    );
    assert_eq!(
        extract_structured_tool_error_code("PATH_ESCAPE_DENIED: escapes workspace"),
        Some("PATH_ESCAPE_DENIED")
    );
    assert_eq!(
        extract_structured_tool_error_code("tool error: some generic failure"),
        None
    );

    struct StaleHost;
    #[async_trait]
    impl ToolHost for StaleHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["edit".into()]
        }
        async fn call(&self, _tool: &str, _input_json: &str) -> CoreResult<String> {
            Err(CoreError::Tool(
                "FS_STALE_VERSION: changed externally".into(),
            ))
        }
    }

    let step = ToolStep::from_definitions(
        vec![ToolDefinition::new("edit", "edit", serde_json::json!({}))],
        &[],
    );
    let call = ToolCallSpec {
        call_id: "c-stale".into(),
        name: "edit".into(),
        raw_arguments: "{}".into(),
    };
    let pipe = ToolExecutionPipeline::default();
    let res =
        futures::executor::block_on(pipe.execute_call("s1", &call, &step, &StaleHost, None, None));
    assert!(res.is_error);
    assert_eq!(res.error.unwrap().code, "FS_STALE_VERSION");
}
