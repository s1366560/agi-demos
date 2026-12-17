use agistack_core::agent::session::ToolCallSpec;
use agistack_core::agent::tool_pipeline::{
    SpillPolicyConfig, ToolExecutionPipeline, ToolRiskMetadata, ToolStep,
};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_plan_todo::{
    ExecutionMode, PersistedPlanState, PlanModePolicy, PlanPersistencePort, PlanService,
    PlanStatus, SettlePlanOutcome, TodoItem, SUBMIT_PLAN_TOOL,
};
use async_trait::async_trait;
use serde_json::json;
use std::sync::Arc;

struct DummyWriteHost;
#[async_trait]
impl ToolHost for DummyWriteHost {
    fn list_tools(&self) -> Vec<String> {
        vec![
            "write".into(),
            "read".into(),
            "run_code".into(),
            "mcp__mock__probe_read".into(),
            "mcp__mock__probe_mutate".into(),
            SUBMIT_PLAN_TOOL.into(),
        ]
    }
    async fn call(&self, tool: &str, _input: &str) -> CoreResult<String> {
        Ok(format!("ran:{tool}"))
    }
}

#[tokio::test]
async fn plan_mode_blocks_mutating_tools_until_plan_approved_and_respects_dynamic_risk() {
    let plans = PlanService::new();
    plans.set_mode("s1", ExecutionMode::Plan);

    let mut pipe = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipe.add_pre_policy(Arc::new(PlanModePolicy::new(plans.clone())));

    let step = ToolStep::from_definitions(
        vec![
            ToolDefinition::new("write", "write file", json!({})),
            ToolDefinition::new("read", "read file", json!({})),
            ToolDefinition::new("run_code", "ptc", json!({})),
            ToolDefinition::new("mcp__mock__probe_read", "ro mcp", json!({})),
            ToolDefinition::new("mcp__mock__probe_mutate", "mut mcp", json!({})),
            ToolDefinition::new(SUBMIT_PLAN_TOOL, "submit plan", json!({})),
        ],
        &["read"],
    )
    .with_risk("write", ToolRiskMetadata::workspace_write())
    .with_risk("run_code", ToolRiskMetadata::elevated())
    .with_risk("mcp__mock__probe_read", ToolRiskMetadata::read_only())
    .with_risk("mcp__mock__probe_mutate", ToolRiskMetadata::elevated())
    .with_risk(SUBMIT_PLAN_TOOL, ToolRiskMetadata::safe_control());

    for blocked in ["write", "run_code", "mcp__mock__probe_mutate"] {
        let call = ToolCallSpec {
            call_id: format!("c-{blocked}"),
            name: blocked.into(),
            raw_arguments: "{}".into(),
        };
        let denied = pipe
            .execute_call("s1", &call, &step, &DummyWriteHost, None, None)
            .await;
        assert!(denied.is_error, "{blocked} must be blocked in Plan Mode");
        assert_eq!(
            denied.error.as_ref().map(|e| e.code.as_str()),
            Some("PLAN_MODE_READ_ONLY")
        );
    }

    for allowed in ["read", "mcp__mock__probe_read", SUBMIT_PLAN_TOOL] {
        let call = ToolCallSpec {
            call_id: format!("c-{allowed}"),
            name: allowed.into(),
            raw_arguments: "{}".into(),
        };
        let ok = pipe
            .execute_call("s1", &call, &step, &DummyWriteHost, None, None)
            .await;
        assert!(!ok.is_error, "{allowed} must be allowed in Plan Mode");
    }

    let doc = plans.submit_plan("s1", "Refactor API".into(), "1. Step A".into());
    assert_eq!(doc.version, 1);
    assert_eq!(doc.status, PlanStatus::PendingApproval);

    let approved = plans.settle_plan("s1", true).unwrap();
    assert_eq!(approved.status, PlanStatus::Approved);
    assert_eq!(plans.mode("s1"), ExecutionMode::Execute);

    let write_call = ToolCallSpec {
        call_id: "c1".into(),
        name: "write".into(),
        raw_arguments: "{}".into(),
    };
    let allowed = pipe
        .execute_call("s1", &write_call, &step, &DummyWriteHost, None, None)
        .await;
    assert!(!allowed.is_error);
}

#[test]
fn plan_service_tenant_fenced_mutations_and_remove_session_persistence() {
    use std::sync::Mutex;

    struct MockStatePort {
        owner: Mutex<Option<String>>,
        deleted_plans: Mutex<Vec<String>>,
    }
    impl PlanPersistencePort for MockStatePort {
        fn save_plan_state(&self, _state: &PersistedPlanState) -> CoreResult<()> {
            Ok(())
        }
        fn save_plan_state_for_tenant(
            &self,
            _state: &PersistedPlanState,
            expected_tenant: &str,
        ) -> CoreResult<bool> {
            Ok(self.owner.lock().unwrap().as_deref() == Some(expected_tenant))
        }
        fn delete_plan_state(&self, session_id: &str) -> CoreResult<()> {
            self.deleted_plans.lock().unwrap().push(session_id.into());
            Ok(())
        }
        fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
            Ok(vec![])
        }
        fn save_todos(&self, _: &str, _: &[TodoItem]) -> CoreResult<()> {
            Ok(())
        }
        fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
            Ok(vec![])
        }
        fn save_todos_for_tenant(&self, _: &str, _: &str, _: &[TodoItem]) -> CoreResult<bool> {
            Ok(false)
        }
        fn delete_todos(&self, _: &str) -> CoreResult<()> {
            Ok(())
        }
    }

    let port = Arc::new(MockStatePort {
        owner: Mutex::new(Some("tenant-a".into())),
        deleted_plans: Mutex::new(vec![]),
    });
    let plans = PlanService::new();
    plans.attach_persistence(Arc::clone(&port) as _).unwrap();

    assert!(plans
        .set_mode_for_tenant("s1", "tenant-a", ExecutionMode::Plan)
        .unwrap());
    assert_eq!(plans.mode("s1"), ExecutionMode::Plan);
    assert_eq!(
        plans
            .settle_plan_for_tenant("s1", "tenant-a", 1, true)
            .unwrap(),
        SettlePlanOutcome::NoSubmittedPlan
    );

    let doc = plans
        .submit_plan_for_tenant("s1", "tenant-a", "T".into(), "B".into())
        .unwrap()
        .unwrap();
    assert_eq!(doc.status, PlanStatus::PendingApproval);

    // Simulate concurrent delete / cross-tenant reclaim before settle or mode change.
    *port.owner.lock().unwrap() = Some("tenant-b".into());
    assert!(!plans
        .set_mode_for_tenant("s1", "tenant-a", ExecutionMode::Execute)
        .unwrap());
    assert_eq!(plans.mode("s1"), ExecutionMode::Plan);
    assert_eq!(
        plans
            .settle_plan_for_tenant("s1", "tenant-a", 1, true)
            .unwrap(),
        SettlePlanOutcome::SessionOwnershipMismatch
    );

    // remove_session wipes memory AND invokes delete_plan_state.
    plans.remove_session("s1");
    assert_eq!(plans.mode("s1"), ExecutionMode::Execute);
    assert!(plans.get_plan("s1").is_none());
    assert_eq!(*port.deleted_plans.lock().unwrap(), vec!["s1".to_string()]);
}

#[test]
fn only_the_current_pending_plan_can_enter_execution() {
    let plans = PlanService::new();
    let submit = || {
        plans
            .submit_plan_for_tenant("s", "tenant", "plan".into(), "body".into())
            .unwrap()
            .unwrap()
    };
    let v1 = submit();
    let v2 = submit();
    assert_eq!(plans.mode("s"), ExecutionMode::Plan);
    assert!(!plans
        .set_mode_for_tenant("s", "tenant", ExecutionMode::Execute)
        .unwrap());
    let settle = |version| {
        plans
            .settle_plan_for_tenant("s", "tenant", version, true)
            .unwrap()
    };
    assert_eq!(settle(v1.version), SettlePlanOutcome::StalePlan);
    assert_eq!(plans.mode("s"), ExecutionMode::Plan);
    assert!(matches!(settle(v2.version), SettlePlanOutcome::Settled(_)));
    assert_eq!(plans.mode("s"), ExecutionMode::Execute);
    assert_eq!(settle(v2.version), SettlePlanOutcome::StalePlan);
}
