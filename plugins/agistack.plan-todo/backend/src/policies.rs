use agistack_core::agent::tool_pipeline::{PreExecutePolicy, PreToolDecision, ToolExecutionView};
use async_trait::async_trait;

pub(crate) use crate::catalog::blocks_tool;
use crate::{PlanService, SUBMIT_PLAN_TOOL};

/// Pre-execution policy enforcing read-only workspace boundaries while a session
/// is in `ExecutionMode::Plan`.
pub struct PlanModePolicy {
    plans: PlanService,
}

impl PlanModePolicy {
    pub fn new(plans: PlanService) -> Self {
        Self { plans }
    }
}

#[async_trait]
impl PreExecutePolicy for PlanModePolicy {
    async fn evaluate(&self, exec: &ToolExecutionView) -> PreToolDecision {
        if blocks_tool(
            self.plans.mode(&exec.session_id),
            &exec.name,
            exec.risk.mutating,
            exec.risk.elevated,
        ) {
            return PreToolDecision::Deny {
                code: "PLAN_MODE_READ_ONLY".into(),
                reason: format!(
                    "tool '{}' is blocked while session is in Plan Mode; call '{}' to propose changes for user approval",
                    exec.name, SUBMIT_PLAN_TOOL
                ),
            };
        }
        PreToolDecision::Allow
    }
}
