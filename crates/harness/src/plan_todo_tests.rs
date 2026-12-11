use super::*;
use agistack_core::agent::session::ToolCallSpec;
use agistack_core::agent::tool_pipeline::{
    SpillPolicyConfig, ToolExecutionPipeline, ToolRiskMetadata, ToolStep,
};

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
    use crate::deliverables::DeliverableItem;
    use crate::orchestration::SessionGoal;
    use crate::state_ports::{PersistedPlanState, StatePersistencePort};
    use crate::workflows::{WorkflowDefinition, WorkflowRunResult};
    use std::sync::Mutex;

    struct MockStatePort {
        owner: Mutex<Option<String>>,
        deleted_plans: Mutex<Vec<String>>,
    }
    impl StatePersistencePort for MockStatePort {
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
        fn save_deliverable(&self, _: &DeliverableItem) -> CoreResult<()> {
            Ok(())
        }
        fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>> {
            Ok(vec![])
        }
        fn save_goal(&self, _: &str, _: &SessionGoal) -> CoreResult<()> {
            Ok(())
        }
        fn delete_goal(&self, _: &str) -> CoreResult<()> {
            Ok(())
        }
        fn load_goals(&self) -> CoreResult<Vec<(String, SessionGoal)>> {
            Ok(vec![])
        }
        fn save_workflow(&self, _: &WorkflowDefinition) -> CoreResult<()> {
            Ok(())
        }
        fn load_workflows(&self) -> CoreResult<Vec<WorkflowDefinition>> {
            Ok(vec![])
        }
        fn save_workflow_run(&self, _: &WorkflowRunResult, _: i64) -> CoreResult<()> {
            Ok(())
        }
        fn load_workflow_runs(&self, _: usize) -> CoreResult<Vec<WorkflowRunResult>> {
            Ok(vec![])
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
            .settle_plan_for_tenant("s1", "tenant-a", true)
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
            .settle_plan_for_tenant("s1", "tenant-a", true)
            .unwrap(),
        SettlePlanOutcome::SessionOwnershipMismatch
    );

    // remove_session wipes memory AND invokes delete_plan_state.
    plans.remove_session("s1");
    assert_eq!(plans.mode("s1"), ExecutionMode::Execute);
    assert!(plans.get_plan("s1").is_none());
    assert_eq!(*port.deleted_plans.lock().unwrap(), vec!["s1".to_string()]);
}
