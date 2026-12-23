//! Shared EventBus & state-service mounting helpers for snapshot tests.

use std::sync::Arc;

use agistack_core::agent::tool_pipeline::{
    PreExecutePolicy, PreToolDecision, ToolExecutionView, ToolRiskMetadata,
};
use agistack_core::ports::CoreResult;
use agistack_deliverables::{DeliverableItem, DeliverableStore, DeliverablesService};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_SESSION_DELETED, TOPIC_PROMPT_ASSEMBLE, TOPIC_TOOLS_PIPELINE,
};
use agistack_harness::StatePersistencePort;
use agistack_orchestration_plugin::GoalService;
use agistack_plan_todo::{
    PersistedPlanState, PlanModePolicy, PlanPersistencePort, PlanService, TodoItem, TodoService,
};
use agistack_runtime::{EffectStack, HostEventBus};
use agistack_workflows_plugin::WorkflowService;
use serde_json::{json, Value};

#[allow(dead_code)]
pub fn mount_plan_mode_policy(bus: &HostEventBus, plans: PlanService, effects: &EffectStack) {
    let pol = Arc::new(PlanModePolicy::new(plans));
    bus.intercept(
        TOPIC_TOOLS_PIPELINE,
        10,
        Arc::new(move |mut env, next| {
            let pol = Arc::clone(&pol);
            Box::pin(async move {
                let view = ToolExecutionView {
                    session_id: env.payload["session_id"].as_str().unwrap_or("").to_string(),
                    call_id: env.payload["call_id"].as_str().unwrap_or("").to_string(),
                    root_call_id: String::new(),
                    name: env.payload["tool"].as_str().unwrap_or("").to_string(),
                    risk: ToolRiskMetadata {
                        read_only: env.payload["read_only"].as_bool().unwrap_or(false),
                        mutating: env.payload["mutating"].as_bool().unwrap_or(true),
                        elevated: env.payload["elevated"].as_bool().unwrap_or(true),
                        host_consent_surface: false,
                    },
                    arguments: Arc::new(env.payload["arguments"].clone()),
                    parent_token: None,
                    token: agistack_core::ToolExecutionToken(1),
                    cancel: None,
                };
                if let PreToolDecision::Deny { code, reason } = pol.evaluate(&view).await {
                    env.payload["denied_code"] = json!(code);
                    env.payload["denied_reason"] = json!(reason);
                    return Ok(env.payload);
                }
                next(env).await
            })
        }),
        effects,
    );
}

#[allow(dead_code)]
pub fn mount_prompt_provider<F>(
    bus: &HostEventBus,
    target_phase: &'static str,
    render: F,
    effects: &EffectStack,
) where
    F: Fn() -> Option<String> + Send + Sync + 'static,
{
    let render = Arc::new(render);
    bus.intercept(
        TOPIC_PROMPT_ASSEMBLE,
        15,
        Arc::new(move |mut env, next| {
            let f = Arc::clone(&render);
            Box::pin(async move {
                if env.payload["phase"].as_str() == Some(target_phase) {
                    if let Some(sec) = f() {
                        let mut secs = env.payload["sections"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        secs.push(json!(sec));
                        env.payload["sections"] = Value::Array(secs);
                    }
                }
                next(env).await
            })
        }),
        effects,
    );
}

#[allow(dead_code)]
pub struct HydratedStateServices {
    pub plans: PlanService,
    pub todos: TodoService,
    pub deliverables: DeliverablesService,
    pub goals: GoalService,
    pub workflows: WorkflowService,
}

#[allow(dead_code)]
impl HydratedStateServices {
    pub fn open(store: Arc<dyn StatePersistencePort>) -> Self {
        let plan_store: Arc<dyn PlanPersistencePort> = Arc::new(PlanStore(Arc::clone(&store)));
        let plans = PlanService::new();
        plans.attach_persistence(Arc::clone(&plan_store)).unwrap();
        let todos = TodoService::new();
        todos.attach_persistence(plan_store).unwrap();
        let deliverables = DeliverablesService::new();
        deliverables
            .attach_persistence(Arc::new(CardStore(Arc::clone(&store))))
            .unwrap();
        let goals = GoalService::new();
        goals
            .attach_persistence(agistack_harness::state_ports::goal_storage(Arc::clone(
                &store,
            )))
            .unwrap();
        let workflows = WorkflowService::new();
        workflows
            .attach_persistence(agistack_harness::state_ports::workflow_storage(store))
            .unwrap();
        Self {
            plans,
            todos,
            deliverables,
            goals,
            workflows,
        }
    }

    pub fn subscribe_session_deleted(&self, bus: &HostEventBus, effects: &EffectStack) {
        let (p, t, d, g) = (
            self.plans.clone(),
            self.todos.clone(),
            self.deliverables.clone(),
            self.goals.clone(),
        );
        bus.subscribe(
            "test.cleanup",
            TOPIC_AGENT_SESSION_DELETED,
            "*",
            Arc::new(move |env| {
                let sid = env.payload["session_id"].as_str().unwrap_or("").to_string();
                let (p, t, d, g) = (p.clone(), t.clone(), d.clone(), g.clone());
                Box::pin(async move {
                    p.remove_session(&sid);
                    t.remove_session(&sid);
                    d.remove_session(&sid);
                    g.clear_goal(&sid);
                })
            }),
            effects,
        );
    }
}

struct PlanStore(Arc<dyn StatePersistencePort>);

impl PlanPersistencePort for PlanStore {
    fn load_plan_states(&self) -> CoreResult<Vec<PersistedPlanState>> {
        self.0.load_plan_states()
    }
    fn save_plan_state(&self, state: &PersistedPlanState) -> CoreResult<()> {
        self.0.save_plan_state(state)
    }
    fn save_plan_state_for_tenant(
        &self,
        state: &PersistedPlanState,
        tenant: &str,
    ) -> CoreResult<bool> {
        self.0.save_plan_state_for_tenant(state, tenant)
    }
    fn delete_plan_state(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_plan_state(session_id)
    }
    fn load_todos(&self) -> CoreResult<Vec<(String, Vec<TodoItem>)>> {
        self.0.load_todos()
    }
    fn save_todos(&self, session_id: &str, items: &[TodoItem]) -> CoreResult<()> {
        self.0.save_todos(session_id, items)
    }
    fn save_todos_for_tenant(
        &self,
        session_id: &str,
        tenant: &str,
        items: &[TodoItem],
    ) -> CoreResult<bool> {
        self.0.save_todos_for_tenant(session_id, tenant, items)
    }
    fn delete_todos(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_todos(session_id)
    }
}

struct CardStore(Arc<dyn StatePersistencePort>);

impl DeliverableStore for CardStore {
    fn save_deliverable(&self, item: &DeliverableItem) -> CoreResult<()> {
        self.0.save_deliverable(item)
    }
    fn save_deliverable_for_tenant(
        &self,
        item: &DeliverableItem,
        tenant: &str,
    ) -> CoreResult<bool> {
        self.0.save_deliverable_for_tenant(item, tenant)
    }
    fn load_deliverables(&self) -> CoreResult<Vec<DeliverableItem>> {
        self.0.load_deliverables()
    }
    fn delete_deliverables(&self, session_id: &str) -> CoreResult<()> {
        self.0.delete_deliverables(session_id)
    }
}
