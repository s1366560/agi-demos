use async_trait::async_trait;

use super::*;
use crate::agent::doom_loop::CostBudget;
use crate::agent::loop_driver::SurfaceModelPort;
use crate::agent::projections::fold_session_inbox;
use crate::agent::session::{EpochHeader, SurfaceOp, TurnEndReason};
use crate::agent::tool_pipeline::ToolExecutionPipeline;
use crate::ports::{Clock, ToolHost};

#[test]
fn subagent_tree_supports_fork_slash_paths_cold_resume_and_settlement() {
    let mut parent = SessionLog::new("lead-1");
    parent
        .append(
            SessionEventPayload::UserMessage {
                message_id: "u1".into(),
                content: vec![ContentBlock::Text {
                    text: "audit crate".into(),
                }],
                source: MessageSource::User,
            },
            1,
            Some(SurfaceOp::Append),
            vec![],
            "",
            false,
        )
        .unwrap();
    let boundary = parent
        .append(
            SessionEventPayload::TurnEnd {
                turn: 1,
                reason: TurnEndReason::Completed,
            },
            2,
            None,
            vec![],
            "",
            false,
        )
        .unwrap();

    let mut tree = SubagentTree::new("lead-1");
    let planner = tree
        .spawn(
            &mut parent,
            SubagentActivationSpec {
                name: "planner".into(),
                label: "Planner".into(),
                mode: SubagentMode::Spawn,
                parent_path: None,
                preset_id: Some("architect".into()),
                boundary_seq: None,
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            3,
        )
        .unwrap();
    assert_eq!(planner, "lead/planner");

    let boundary_seq = boundary.seq;
    let coder = tree
        .fork(
            &mut parent,
            SubagentActivationSpec {
                name: "coder-1".into(),
                label: "Coder".into(),
                mode: SubagentMode::Fork,
                parent_path: Some("lead/planner".into()),
                preset_id: None,
                boundary_seq: Some(boundary_seq),
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            boundary_seq,
            4,
        )
        .unwrap();
    assert_eq!(coder, "lead/planner/coder-1");
    assert_eq!(tree.resolve(&coder).unwrap().inherited_event_count, 2);

    tree.mark_idle(&coder).unwrap();
    let resumed = tree
        .send_message(
            "lead/planner",
            &coder,
            "m-resume",
            vec![ContentBlock::Text {
                text: "continue task".into(),
            }],
            5,
        )
        .unwrap();
    assert!(resumed);
    assert_eq!(tree.resolve(&coder).unwrap().status, SubagentStatus::Active);

    let settled = tree
        .settle(
            &mut parent,
            SubagentSettleRequest {
                target_path: &coder,
                message_id: "m-done".into(),
                summary: "patched module".into(),
                stop_reason: "completed".into(),
                failed: false,
                timestamp_ms: 6,
            },
        )
        .unwrap();
    assert_eq!(settled.parent_path, "lead/planner");
    assert_eq!(
        tree.resolve(&coder).unwrap().status,
        SubagentStatus::Settled
    );
    let inbox = fold_session_inbox(&parent).unwrap();
    assert!(matches!(
        inbox.next_turn[0].source,
        MessageSource::SubagentSettled { .. }
    ));
    assert_eq!(tree.catalog().len(), 2);
}

struct ChildModel;
#[async_trait]
impl SurfaceModelPort for ChildModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[crate::agent::session::DerivedModelMessage],
    ) -> CoreResult<crate::agent::loop_driver::ModelStepOutput> {
        Ok(crate::agent::loop_driver::ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "child loop completed audit".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: None,
            resolved_route: None,
        })
    }
}

struct EmptyTools;
#[async_trait]
impl ToolHost for EmptyTools {
    fn list_tools(&self) -> Vec<String> {
        vec![]
    }
    async fn call(&self, tool: &str, _input_json: &str) -> CoreResult<String> {
        Err(CoreError::Tool(format!("unexpected tool {tool}")))
    }
}

struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        100
    }
}

struct MockExternalProvider;
#[async_trait]
impl SubagentProvider for MockExternalProvider {
    fn provider_name(&self) -> &str {
        "mock-acp"
    }
    async fn run_external(
        &self,
        child_session_id: &str,
        _prompt: &[ContentBlock],
        _capabilities: &SubagentCapabilities,
    ) -> CoreResult<(String, String)> {
        Ok((
            format!("external finished {child_session_id}"),
            "completed".into(),
        ))
    }
}

#[test]
fn subagent_runtime_enforces_ancestor_authority_and_executes_child_loop_and_external() {
    assert!(SubagentTree::is_ancestor_of("lead", "lead/a"));
    assert!(SubagentTree::is_ancestor_of("lead/a", "lead/a/b"));
    assert!(!SubagentTree::is_ancestor_of("lead/a", "lead/ab"));
    assert!(!SubagentTree::is_ancestor_of("lead/a", "lead/b"));
    assert!(!SubagentTree::is_ancestor_of("lead/a", "lead/a"));

    let mut parent = SessionLog::new("lead-rt");
    let mut tree = SubagentTree::new("lead-rt").with_capacity_limit(2);
    let worker = tree
        .spawn(
            &mut parent,
            SubagentActivationSpec {
                name: "worker".into(),
                label: "Worker".into(),
                mode: SubagentMode::Spawn,
                parent_path: None,
                preset_id: None,
                boundary_seq: None,
                external_backend: None,
                capabilities: SubagentCapabilities {
                    allowed_tools: vec![],
                    max_steps: 4,
                    writable_scopes: vec!["src/".into()],
                },
            },
            10,
        )
        .unwrap();
    let ext = tree
        .register_external(
            &mut parent,
            SubagentActivationSpec {
                name: "acp".into(),
                label: "ACP".into(),
                mode: SubagentMode::External,
                parent_path: None,
                preset_id: None,
                boundary_seq: None,
                external_backend: Some("mock-acp".into()),
                capabilities: SubagentCapabilities::default(),
            },
            11,
        )
        .unwrap();

    // Sibling cross-control denied fail-closed.
    assert!(tree.require_ancestor_authority(&ext, &worker).is_err());

    let header = EpochHeader {
        provider: "test".into(),
        model: "m".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec![],
    };
    let pipeline = ToolExecutionPipeline::new(Default::default());
    let step = ToolStep::default();

    // Real child AgentLoopDriver execution settles into parent inbox.
    let settled = futures::executor::block_on(tree.execute_child_turn(
        &mut parent,
        ChildTurnRequest {
            caller_path: "lead",
            target_path: &worker,
            prompt: vec![ContentBlock::Text {
                text: "run audit".into(),
            }],
            header: &header,
            model: &ChildModel,
            tools: &EmptyTools,
            pipeline: &pipeline,
            base_tool_step: &step,
            spill: None,
            external_provider: None,
            clock: &FixedClock,
            budget: CostBudget::rounds(4),
        },
    ))
    .unwrap();
    assert!(!settled.failed);
    assert_eq!(settled.summary, "child loop completed audit");
    assert_eq!(
        tree.resolve(&worker).unwrap().status,
        SubagentStatus::Settled
    );

    // External provider execution settles cleanly.
    let ext_settled = futures::executor::block_on(tree.execute_child_turn(
        &mut parent,
        ChildTurnRequest {
            caller_path: "lead",
            target_path: &ext,
            prompt: vec![ContentBlock::Text {
                text: "delegate".into(),
            }],
            header: &header,
            model: &ChildModel,
            tools: &EmptyTools,
            pipeline: &pipeline,
            base_tool_step: &step,
            spill: None,
            external_provider: Some(&MockExternalProvider),
            clock: &FixedClock,
            budget: CostBudget::rounds(4),
        },
    ))
    .unwrap();
    assert!(!ext_settled.failed);
    assert!(ext_settled.summary.starts_with("external finished"));
}

#[test]
fn subagent_tree_enforces_max_depth_rollback_detached_settle_and_subtree_cascade_cancel() {
    let mut tree = SubagentTree::new("lead-1")
        .with_capacity_limit(3)
        .with_max_depth(2);
    let root_turn_cancel = LoopCancellation::new();

    let (p1, _entry1, c1) = tree
        .activate_managed(
            "lead-1",
            "sub-111111111111",
            SubagentActivationSpec {
                name: "planner".into(),
                label: "Planner".into(),
                mode: SubagentMode::Spawn,
                parent_path: None,
                preset_id: None,
                boundary_seq: None,
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            0,
            Some(&root_turn_cancel),
        )
        .unwrap();
    assert_eq!(p1, "lead/planner");
    assert_eq!(
        tree.path_for_session_id("sub-111111111111"),
        Some("lead/planner")
    );

    let (p2, _entry2, c2) = tree
        .activate_managed(
            "sub-111111111111",
            "sub-222222222222",
            SubagentActivationSpec {
                name: "worker".into(),
                label: "Worker".into(),
                mode: SubagentMode::Spawn,
                parent_path: Some(p1.clone()),
                preset_id: None,
                boundary_seq: None,
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            0,
            None,
        )
        .unwrap();
    assert_eq!(p2, "lead/planner/worker");
    assert_eq!(SubagentTree::depth_of_path(&p2), 2);

    // Depth 3 must be rejected when max_depth == 2.
    let err = tree
        .activate_managed(
            "sub-222222222222",
            "sub-333333333333",
            SubagentActivationSpec {
                name: "too-deep".into(),
                label: "Deep".into(),
                mode: SubagentMode::Spawn,
                parent_path: Some(p2.clone()),
                preset_id: None,
                boundary_seq: None,
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            0,
            None,
        )
        .unwrap_err();
    assert!(err.to_string().contains("depth limit exceeded"));

    // Rollback releases capacity and cancels the rolled-back handle.
    let (p_tmp, _, c_tmp) = tree
        .activate_managed(
            "lead-1",
            "sub-444444444444",
            SubagentActivationSpec {
                name: "temp".into(),
                label: "Temp".into(),
                mode: SubagentMode::Spawn,
                parent_path: None,
                preset_id: None,
                boundary_seq: None,
                external_backend: None,
                capabilities: SubagentCapabilities::default(),
            },
            0,
            None,
        )
        .unwrap();
    assert_eq!(tree.capacity().running, 3);
    assert!(tree.rollback_activation(&p_tmp));
    assert!(c_tmp.is_cancelled());
    assert_eq!(tree.capacity().running, 2);

    // Subtree cancel cascades from planner to worker; sibling cancel denied.
    let cancelled = tree.cancel_subtree("lead", &p1).unwrap();
    assert_eq!(cancelled.len(), 2);
    assert!(c1.is_cancelled());
    assert!(c2.is_cancelled());
    assert!(!root_turn_cancel.is_cancelled());

    // Detached settle releases capacity slot.
    let settled = tree
        .settle_detached(&p2, "cancelled", "aborted", true)
        .unwrap();
    assert!(settled.failed);
    assert_eq!(tree.capacity().running, 1);
}
