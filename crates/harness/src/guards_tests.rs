//! Regression tests for `PermissionPresetPolicy`, `ApprovalLedger`,
//! `TimeoutAroundMiddleware` (timeout + `LoopCancellation`), and
//! `RepeatToolReminderPolicy` (`<system-reminder>` injection + session cleanup).

use super::*;
use agistack_core::agent::loop_driver::LoopCancellation;
use agistack_core::agent::session::ToolCallSpec;
use agistack_core::agent::tool_pipeline::{
    SpillPolicyConfig, ToolCallContext, ToolExecutionPipeline, ToolRiskMetadata, ToolStep,
};
use agistack_core::ports::ToolHost;
use agistack_core::tool_definition::ToolDefinition;
use serde_json::json;

struct SlowAndFastHost;
#[async_trait]
impl ToolHost for SlowAndFastHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["bash".into(), "read".into(), "slow".into()]
    }
    async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
        if tool == "slow" {
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
        Ok(format!("ran:{tool}"))
    }
}

#[tokio::test]
async fn permission_preset_ledger_timeout_and_repeat_reminder_work_together() {
    let preset = Arc::new(Volatile::new(PermissionPreset::WorkspaceWrite));
    let ledger = ApprovalLedger::new();
    let timeout_ms = Arc::new(Volatile::new(80u64));
    let repeat_policy = RepeatToolReminderPolicy::new(2);

    let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
        Arc::clone(&preset),
        ledger.clone(),
    )));
    pipe.add_around_middleware(Arc::new(TimeoutAroundMiddleware::new(Arc::clone(
        &timeout_ms,
    ))));
    pipe.add_post_policy(Arc::new(repeat_policy.clone()));

    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("bash", "run shell", json!({})),
            ToolDefinition::new("read", "read file", json!({})),
            ToolDefinition::new("slow", "slow op", json!({})),
        ],
        &["read"],
    )
    .with_risk("slow", ToolRiskMetadata::workspace_write());

    // 1. Under workspace_write, bash asks for approval and populates ledger.
    let bash_call = ToolCallSpec {
        call_id: "c-bash-1".into(),
        name: "bash".into(),
        raw_arguments: r#"{"command":"ls"}"#.into(),
    };
    let ask = pipe
        .execute_call("s1", &bash_call, &step, &SlowAndFastHost, None, None)
        .await;
    assert!(ask.is_error);
    assert_eq!(
        ask.error.as_ref().map(|e| e.code.as_str()),
        Some("APPROVAL_REQUIRED")
    );
    assert_eq!(ledger.list_pending("s1").len(), 1);

    // 2. Grant once -> next identical call succeeds.
    ledger.grant_once_fingerprint("s1", "bash", r#"{"command":"ls"}"#);
    let ok = pipe
        .execute_call("s1", &bash_call, &step, &SlowAndFastHost, None, None)
        .await;
    assert!(!ok.is_error);

    // 3. Slow tool exceeds 80ms Volatile timeout.
    let slow_call = ToolCallSpec {
        call_id: "c-slow".into(),
        name: "slow".into(),
        raw_arguments: "{}".into(),
    };
    let timed_out = pipe
        .execute_call("s1", &slow_call, &step, &SlowAndFastHost, None, None)
        .await;
    assert!(timed_out.is_error);
    assert_eq!(
        timed_out.error.as_ref().map(|e| e.code.as_str()),
        Some("TOOL_TIMEOUT")
    );
    let joined = format!("{:?}", timed_out.content);
    assert!(joined.contains("TOOL_TIMEOUT"));

    // 4. Two identical reads trigger non-blocking RepeatToolReminderPolicy.
    let read_call = ToolCallSpec {
        call_id: "c-r1".into(),
        name: "read".into(),
        raw_arguments: r#"{"path":"a.rs"}"#.into(),
    };
    let r1 = pipe
        .execute_call("s1", &read_call, &step, &SlowAndFastHost, None, None)
        .await;
    assert_eq!(r1.content.len(), 1);
    let r2 = pipe
        .execute_call("s1", &read_call, &step, &SlowAndFastHost, None, None)
        .await;
    assert_eq!(r2.content.len(), 2);
    assert!(format!("{:?}", r2.content[1]).contains("system-reminder"));

    // 5. Mid-flight cancel aborts slow tool promptly (< 300ms) even with 5s timeout.
    timeout_ms.set(5_000);
    let cancel = LoopCancellation::new();
    let cancel_bg = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        cancel_bg.cancel();
    });
    let started = std::time::Instant::now();
    let cancelled = pipe
        .execute_call_with_context(
            ToolCallContext {
                session_id: "s1",
                step: &step,
                host: &SlowAndFastHost,
                spill: None,
                parent_token: None,
                cancel: Some(&cancel),
            },
            &slow_call,
        )
        .await;
    assert!(cancelled.is_error);
    assert_eq!(
        cancelled.error.as_ref().map(|e| e.code.as_str()),
        Some("TOOL_CANCELLED")
    );
    assert!(started.elapsed() < Duration::from_millis(300));

    // 6. RepeatToolReminderPolicy clears session state cleanly and resets streak.
    assert_eq!(repeat_policy.tracked_sessions_len(), 1);
    repeat_policy.clear_session("s1");
    assert_eq!(repeat_policy.tracked_sessions_len(), 0);
    let r_after_clear = pipe
        .execute_call("s1", &read_call, &step, &SlowAndFastHost, None, None)
        .await;
    assert_eq!(r_after_clear.content.len(), 1);
}

#[tokio::test]
async fn permission_preset_gates_mutating_mcp_browser_and_cua_tools() {
    struct PrefixHost;
    #[async_trait]
    impl ToolHost for PrefixHost {
        fn list_tools(&self) -> Vec<String> {
            vec![
                "mcp__demo__exec".into(),
                "browser_click".into(),
                "browser_screenshot".into(),
                "computer_click".into(),
                "computer_observe".into(),
            ]
        }
        async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
            Ok(format!("ran:{tool}"))
        }
    }

    let preset = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
    let ledger = ApprovalLedger::new();
    let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
        Arc::clone(&preset),
        ledger.clone(),
    )));

    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("mcp__demo__exec", "mcp exec", json!({})),
            ToolDefinition::new("browser_click", "click", json!({})),
            ToolDefinition::new("browser_screenshot", "shot", json!({})),
            ToolDefinition::new("computer_click", "cua click", json!({})),
            ToolDefinition::new("computer_observe", "cua observe", json!({})),
        ],
        &["browser_screenshot", "computer_observe"],
    );

    for blocked in ["mcp__demo__exec", "browser_click", "computer_click"] {
        let call = ToolCallSpec {
            call_id: format!("c-{blocked}"),
            name: blocked.into(),
            raw_arguments: "{}".into(),
        };
        let out = pipe
            .execute_call("s-ro", &call, &step, &PrefixHost, None, None)
            .await;
        assert!(
            out.is_error,
            "{blocked} MUST be denied under ReadOnly preset"
        );
        assert_eq!(
            out.error.as_ref().map(|e| e.code.as_str()),
            Some("PERMISSION_READ_ONLY")
        );
    }

    for allowed in ["browser_screenshot", "computer_observe"] {
        let call = ToolCallSpec {
            call_id: format!("c-{allowed}"),
            name: allowed.into(),
            raw_arguments: "{}".into(),
        };
        let out = pipe
            .execute_call("s-ro", &call, &step, &PrefixHost, None, None)
            .await;
        assert!(
            !out.is_error,
            "read-only {allowed} should succeed under ReadOnly preset"
        );
    }

    preset.set(PermissionPreset::WorkspaceWrite);
    for gated in ["mcp__demo__exec", "browser_click", "computer_click"] {
        let call = ToolCallSpec {
            call_id: format!("c-ww-{gated}"),
            name: gated.into(),
            raw_arguments: "{}".into(),
        };
        let out = pipe
            .execute_call("s-ww", &call, &step, &PrefixHost, None, None)
            .await;
        assert!(
            out.is_error,
            "{gated} MUST require approval under WorkspaceWrite"
        );
        assert_eq!(
            out.error.as_ref().map(|e| e.code.as_str()),
            Some("APPROVAL_REQUIRED")
        );
    }
}

#[test]
fn clear_session_wipes_pending_session_grants_and_once_fingerprints() {
    let ledger = ApprovalLedger::new();
    ledger.record_pending(PendingApproval {
        call_id: "c1".into(),
        session_id: "sess-a".into(),
        tool_name: "bash".into(),
        kind: "tool_approval".into(),
        reason: "needs approval".into(),
        raw_arguments: r#"{"command":"ls"}"#.into(),
        options: vec![],
        created_at_ms: 1,
    });
    let mut rx_a = ledger.register_waiter("sess-a", "c1", "default", "bash");
    let mut rx_other = ledger.register_waiter("sess-other", "c2", "default", "bash");
    ledger.grant_session_tool("sess-a", "bash");
    ledger.grant_once_fingerprint("sess-a", "write", r#"{"path":"a.txt"}"#);
    ledger.grant_session_tool("sess-other", "bash");

    ledger.clear_session("sess-a");

    assert!(ledger.list_pending("sess-a").is_empty());
    assert!(
        matches!(
            rx_a.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ),
        "clear_session must drop inline waiter sender for deleted session"
    );
    assert!(
        matches!(
            rx_other.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "clear_session must preserve inline waiters belonging to other sessions"
    );
    assert!(!ledger.is_granted_and_consume("sess-a", "bash", &json!({"command": "ls"})));
    assert!(!ledger.is_granted_and_consume("sess-a", "write", &json!({"path": "a.txt"})));
    assert!(ledger.is_granted_and_consume("sess-other", "bash", &json!({})));
}

#[tokio::test]
async fn permission_preset_enforces_dynamic_risk_for_third_party_and_annotated_mcp_tools() {
    struct DynamicHost;
    #[async_trait]
    impl ToolHost for DynamicHost {
        fn list_tools(&self) -> Vec<String> {
            vec![
                "custom_deploy".into(),
                "custom_write".into(),
                "mcp__srv__probe_read".into(),
            ]
        }
        async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
            Ok(format!("ok:{tool}"))
        }
    }

    let preset = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
    let ledger = ApprovalLedger::new();
    let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipe.add_pre_policy(Arc::new(PermissionPresetPolicy::new(
        Arc::clone(&preset),
        ledger.clone(),
    )));

    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("custom_deploy", "deploy", json!({})),
            ToolDefinition::new("custom_write", "write", json!({})),
            ToolDefinition::new("mcp__srv__probe_read", "probe read", json!({})),
        ],
        &[],
    )
    .with_risk("custom_deploy", ToolRiskMetadata::elevated())
    .with_risk("custom_write", ToolRiskMetadata::workspace_write())
    .with_risk("mcp__srv__probe_read", ToolRiskMetadata::read_only());

    // ReadOnly blocks custom_deploy and custom_write, allows annotated mcp__srv__probe_read.
    for blocked in ["custom_deploy", "custom_write"] {
        let res = pipe
            .execute_call(
                "s-dyn",
                &ToolCallSpec {
                    call_id: format!("c-{blocked}"),
                    name: blocked.into(),
                    raw_arguments: "{}".into(),
                },
                &step,
                &DynamicHost,
                None,
                None,
            )
            .await;
        assert!(res.is_error);
        assert_eq!(res.error.unwrap().code, "PERMISSION_READ_ONLY");
    }
    let ro_ok = pipe
        .execute_call(
            "s-dyn",
            &ToolCallSpec {
                call_id: "c-ro".into(),
                name: "mcp__srv__probe_read".into(),
                raw_arguments: "{}".into(),
            },
            &step,
            &DynamicHost,
            None,
            None,
        )
        .await;
    assert!(!ro_ok.is_error);

    // WorkspaceWrite allows custom_write and mcp__srv__probe_read, asks HITL on custom_deploy.
    preset.set(PermissionPreset::WorkspaceWrite);
    let ww_write = pipe
        .execute_call(
            "s-dyn",
            &ToolCallSpec {
                call_id: "c-ww-w".into(),
                name: "custom_write".into(),
                raw_arguments: "{}".into(),
            },
            &step,
            &DynamicHost,
            None,
            None,
        )
        .await;
    assert!(!ww_write.is_error);
    let ww_deploy = pipe
        .execute_call(
            "s-dyn",
            &ToolCallSpec {
                call_id: "c-ww-d".into(),
                name: "custom_deploy".into(),
                raw_arguments: "{}".into(),
            },
            &step,
            &DynamicHost,
            None,
            None,
        )
        .await;
    assert!(ww_deploy.is_error);
    assert_eq!(ww_deploy.error.unwrap().code, "APPROVAL_REQUIRED");
}

#[tokio::test]
async fn permission_preset_policy_delegates_under_workspace_write_but_denies_read_only() {
    let preset = Arc::new(Volatile::new(PermissionPreset::WorkspaceWrite));
    let ledger = ApprovalLedger::new();
    let policy = PermissionPresetPolicy::new(Arc::clone(&preset), ledger.clone());

    let delegated_risk = ToolRiskMetadata {
        read_only: false,
        mutating: true,
        elevated: true,
        host_consent_surface: true,
    };
    let view = ToolExecutionView {
        session_id: "s-consent".into(),
        call_id: "c-consent-1".into(),
        root_call_id: "c-consent-1".into(),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
        name: "desktop".into(),
        risk: delegated_risk,
        arguments: Arc::new(json!({ "action": "click" })),
        cancel: None,
    };

    // WorkspaceWrite delegates consent to host-verified surface (Allow, zero PendingApproval staged).
    assert_eq!(policy.evaluate(&view).await, PreToolDecision::Allow);
    assert!(
        ledger.list_pending("s-consent").is_empty(),
        "host_consent_surface delegation must not stage a duplicate chat PendingApproval"
    );

    // ReadOnly MUST still deny fail-closed even when host_consent_surface is true.
    preset.set(PermissionPreset::ReadOnly);
    match policy.evaluate(&view).await {
        PreToolDecision::Deny { code, .. } => assert_eq!(code, "PERMISSION_READ_ONLY"),
        other => panic!("expected PERMISSION_READ_ONLY denial, got {other:?}"),
    }

    // Without host_consent_surface, WorkspaceWrite MUST still ask and stage PendingApproval.
    preset.set(PermissionPreset::WorkspaceWrite);
    let normal_view = ToolExecutionView {
        call_id: "c-normal-1".into(),
        risk: ToolRiskMetadata::elevated(),
        ..view
    };
    assert!(matches!(
        policy.evaluate(&normal_view).await,
        PreToolDecision::Ask { .. }
    ));
    assert_eq!(ledger.list_pending("s-consent").len(), 1);
}
