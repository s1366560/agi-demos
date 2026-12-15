//! Regression tests for streaming ACP (`crates/harness/src/acp.rs`):
//! 1. Live `HarnessEvent::Projection` -> `sessionUpdate: "approval_required"` eliminates
//!    inline `ApprovalBroker` deadlock and emits zero duplicate approval frames.
//! 2. EventBus-backed Plan Mode (`session/set_mode` -> `plan.mode.set`, `session/load` ->
//!    `plan.mode.get`, post-prompt `plan.get`) gates mutating tools via `EventBusToolPolicy`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agistack_adapters_mem::InMemorySessionPersistence;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::agent::tool_pipeline::ToolRiskMetadata;
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{EffectStack, HostEventBus};
use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::run_acp_io;
use crate::event_contracts::{
    TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET, TOPIC_TOOLS_PIPELINE,
};
use crate::guards::PermissionPreset;
use crate::runtime_types::HarnessConfig;
use crate::session_actor::HarnessRuntime;
use agistack_plan_todo::{ExecutionMode, PlanService};

async fn read_json_line<R: tokio::io::AsyncBufRead + Unpin>(reader: &mut R) -> Value {
    let mut line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .expect("ACP response line timed out")
        .expect("read line");
    assert!(n > 0, "ACP stream closed unexpectedly");
    serde_json::from_str(line.trim()).expect("valid JSON-RPC frame")
}

#[tokio::test]
async fn acp_live_inline_approval_emits_approval_required_and_resumes_without_deadlock() {
    struct ElevatedHost(Arc<AtomicUsize>);
    #[async_trait]
    impl ToolHost for ElevatedHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["deploy_prod".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "deploy_prod").then(|| ToolDefinition::new("deploy_prod", "deploy", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::elevated()
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(r#"{"deployed":true}"#.into())
        }
    }

    struct ApprovalModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for ApprovalModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-acp-hitl-1".into(),
                        name: "deploy_prod".into(),
                        raw_arguments: r#"{"env":"prod"}"#.into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                let saw_ok = messages
                    .iter()
                    .any(|m| m.call_id.as_deref() == Some("c-acp-hitl-1") && !m.is_error);
                assert!(saw_ok, "model step 2 must see approved tool output");
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "ACP inline deploy finished.".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let exec_count = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(InMemorySessionPersistence::new());
    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::WorkspaceWrite,
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, store, Arc::new(ApprovalModel(AtomicUsize::new(0))))
        .with_tool_provider(Arc::new(ElevatedHost(Arc::clone(&exec_count))))
        .into_arc();

    let (mut client_w, server_r) = tokio::io::duplex(64 * 1024);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let h_srv = Arc::clone(&harness);
    let server = tokio::spawn(async move {
        run_acp_io(&h_srv, BufReader::new(server_r), server_w)
            .await
            .unwrap();
    });
    let mut reader = BufReader::new(client_r);

    // 1. Create session (persists header so fail-closed ApprovalBroker resolves tenant).
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/new\",\"params\":{\"sessionId\":\"acp-hitl-1\"}}\n",
        )
        .await
        .unwrap();
    let new_resp = read_json_line(&mut reader).await;
    assert_eq!(new_resp["id"], 1);
    assert_eq!(new_resp["result"]["sessionId"], "acp-hitl-1");

    // 2. Send prompt that suspends inline on `deploy_prod`.
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"acp-hitl-1\",\"prompt\":\"ship it\"}}\n",
        )
        .await
        .unwrap();

    // 3. Receive live `sessionUpdate == "approval_required"` BEFORE `session/prompt` finishes!
    let mut approval_frames = 0usize;
    loop {
        let frame = read_json_line(&mut reader).await;
        if frame.get("id") == Some(&json!(2)) {
            panic!("session/prompt returned before live approval_required was resolved: {frame}");
        }
        if frame.get("method").and_then(Value::as_str) == Some("session/update")
            && frame["params"]["update"]["sessionUpdate"] == "approval_required"
        {
            assert_eq!(frame["params"]["update"]["callId"], "c-acp-hitl-1");
            assert_eq!(frame["params"]["update"]["toolName"], "deploy_prod");
            approval_frames += 1;
            break;
        }
    }
    assert_eq!(exec_count.load(Ordering::SeqCst), 0);

    // 4. Resolve approval live via JSON-RPC `session/resolve_approval`.
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/resolve_approval\",\"params\":{\"sessionId\":\"acp-hitl-1\",\"callId\":\"c-acp-hitl-1\",\"decision\":\"approve_once\"}}\n",
        )
        .await
        .unwrap();

    let mut saw_resolve_resp = false;
    let mut prompt_resp = None;
    while !saw_resolve_resp || prompt_resp.is_none() {
        let frame = read_json_line(&mut reader).await;
        if frame.get("method").and_then(Value::as_str) == Some("session/update")
            && frame["params"]["update"]["sessionUpdate"] == "approval_required"
        {
            approval_frames += 1;
        } else if frame.get("id") == Some(&json!(3)) {
            saw_resolve_resp = true;
        } else if frame.get("id") == Some(&json!(2)) {
            prompt_resp = Some(frame);
        }
    }

    let prompt_resp = prompt_resp.unwrap();
    assert_eq!(prompt_resp["result"]["stopReason"], "completed");
    assert_eq!(prompt_resp["result"]["turn"], 1);
    assert_eq!(prompt_resp["result"]["text"], "ACP inline deploy finished.");
    assert_eq!(exec_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        approval_frames, 1,
        "must emit approval_required strictly once with zero duplicates"
    );

    drop(client_w);
    server.await.unwrap();
}

#[tokio::test]
async fn acp_plan_mode_routes_through_event_bus_and_gates_mutating_tools() {
    struct WriteHost(Arc<AtomicUsize>);
    #[async_trait]
    impl ToolHost for WriteHost {
        fn list_tools(&self) -> Vec<String> {
            vec!["write_file".into()]
        }
        fn tool_definition(&self, name: &str) -> Option<ToolDefinition> {
            (name == "write_file")
                .then(|| ToolDefinition::new("write_file", "write file", json!({})))
        }
        fn tool_risk(&self, _name: &str) -> ToolRiskMetadata {
            ToolRiskMetadata::workspace_write()
        }
        async fn call(&self, _tool: &str, _input: &str) -> CoreResult<String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("wrote".into())
        }
    }

    struct MutatingModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for MutatingModel {
        async fn generate_step(
            &self,
            _header: &EpochHeader,
            messages: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            if self.0.fetch_add(1, Ordering::SeqCst) == 0 {
                Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-plan-write".into(),
                        name: "write_file".into(),
                        raw_arguments: r#"{"path":"a.txt"}"#.into(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                })
            } else {
                let blocked = messages.iter().any(|m| {
                    m.call_id.as_deref() == Some("c-plan-write")
                        && m.is_error
                        && m.content.iter().any(|b| {
                            matches!(b, ContentBlock::Text { text } if text.contains("PLAN_MODE_ACTIVE"))
                        })
                });
                assert!(
                    blocked,
                    "mutating tool MUST be blocked with PLAN_MODE_ACTIVE when ACP sets plan mode"
                );
                Ok(ModelStepOutput {
                    content: vec![ContentBlock::Text {
                        text: "Blocked by plan mode.".into(),
                    }],
                    tool_calls: vec![],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::EndTurn),
                    resolved_route: None,
                })
            }
        }
    }

    let bus = HostEventBus::new();
    let effects = EffectStack::new();
    let plans = PlanService::new();

    // Wire EventBus plan handlers + tools.pipeline interceptor mirroring `agistack.plan-todo`.
    {
        let p = plans.clone();
        bus.handle(
            "agistack.plan-todo",
            TOPIC_PLAN_MODE_GET,
            Arc::new(move |env| {
                let p = p.clone();
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "mode": p.mode(sid).as_str() }))
                })
            }),
            &effects,
        )
        .unwrap();
    }
    {
        let p = plans.clone();
        bus.handle(
            "agistack.plan-todo",
            TOPIC_PLAN_MODE_SET,
            Arc::new(move |env| {
                let p = p.clone();
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    let mode = ExecutionMode::parse(env.payload["mode"].as_str().unwrap_or(""))
                        .unwrap_or(ExecutionMode::Execute);
                    p.set_mode(sid, mode);
                    Ok(json!({ "session_id": sid, "mode": mode.as_str() }))
                })
            }),
            &effects,
        )
        .unwrap();
    }
    {
        let p = plans.clone();
        bus.handle(
            "agistack.plan-todo",
            TOPIC_PLAN_GET,
            Arc::new(move |env| {
                let p = p.clone();
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    Ok(json!({ "session_id": sid, "plan": p.get_plan(sid) }))
                })
            }),
            &effects,
        )
        .unwrap();
    }
    {
        let p = plans.clone();
        bus.intercept(
            TOPIC_TOOLS_PIPELINE,
            10,
            Arc::new(move |mut env, next| {
                let p = p.clone();
                Box::pin(async move {
                    let sid = env.payload["session_id"].as_str().unwrap_or("");
                    let mutating = env.payload["mutating"].as_bool().unwrap_or(true);
                    if p.mode(sid) == ExecutionMode::Plan && mutating {
                        env.payload["denied_code"] = json!("PLAN_MODE_ACTIVE");
                        env.payload["denied_reason"] =
                            json!("PLAN_MODE_ACTIVE: Plan Mode blocks mutating tools");
                        return Ok(env.payload);
                    }
                    next(env).await
                })
            }),
            &effects,
        );
    }

    let write_count = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(InMemorySessionPersistence::new());
    let cfg = HarnessConfig {
        default_permission_preset: PermissionPreset::FullAccess,
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, store, Arc::new(MutatingModel(AtomicUsize::new(0))))
        .with_event_bus(bus)
        .with_tool_provider(Arc::new(WriteHost(Arc::clone(&write_count))))
        .into_arc();

    let (mut client_w, server_r) = tokio::io::duplex(64 * 1024);
    let (server_w, client_r) = tokio::io::duplex(64 * 1024);
    let h_srv = Arc::clone(&harness);
    let server = tokio::spawn(async move {
        run_acp_io(&h_srv, BufReader::new(server_r), server_w)
            .await
            .unwrap();
    });
    let mut reader = BufReader::new(client_r);

    // 1. session/new -> session/set_mode("plan")
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"session/new\",\"params\":{\"sessionId\":\"acp-plan-1\"}}\n",
        )
        .await
        .unwrap();
    let _ = read_json_line(&mut reader).await;

    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/set_mode\",\"params\":{\"sessionId\":\"acp-plan-1\",\"mode\":\"plan\"}}\n",
        )
        .await
        .unwrap();
    let mode_resp = read_json_line(&mut reader).await;
    assert_eq!(mode_resp["result"]["mode"], "plan");
    assert_eq!(plans.mode("acp-plan-1"), ExecutionMode::Plan);

    // Seed a submitted plan so post-prompt `plan.get` emits `sessionUpdate == "plan"`.
    let _ = plans.submit_plan(
        "acp-plan-1",
        "Rollout Plan".into(),
        "1. Test\n2. Ship".into(),
    );

    // 2. session/prompt attempts mutating tool -> blocked by EventBus Plan Mode!
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session/prompt\",\"params\":{\"sessionId\":\"acp-plan-1\",\"prompt\":\"edit file\"}}\n",
        )
        .await
        .unwrap();

    let mut saw_plan_update = false;
    loop {
        let frame = read_json_line(&mut reader).await;
        if frame.get("method").and_then(Value::as_str) == Some("session/update")
            && frame["params"]["update"]["sessionUpdate"] == "plan"
        {
            assert_eq!(frame["params"]["update"]["title"], "Rollout Plan");
            saw_plan_update = true;
        }
        if frame.get("id") == Some(&json!(3)) {
            assert_eq!(frame["result"]["stopReason"], "completed");
            break;
        }
    }
    assert!(
        saw_plan_update,
        "must emit sessionUpdate == plan via EventBus plan.get"
    );
    assert_eq!(write_count.load(Ordering::SeqCst), 0);

    // 3. session/load reports mode == "plan" from EventBus plan.mode.get.
    client_w
        .write_all(
            b"{\"jsonrpc\":\"2.0\",\"id\":4,\"method\":\"session/load\",\"params\":{\"sessionId\":\"acp-plan-1\"}}\n",
        )
        .await
        .unwrap();
    loop {
        let frame = read_json_line(&mut reader).await;
        if frame.get("id") == Some(&json!(4)) {
            assert_eq!(frame["result"]["mode"], "plan");
            break;
        }
    }

    drop(client_w);
    server.await.unwrap();
}

#[tokio::test]
async fn standalone_acp_modes_are_isolated_without_a_plan_backend() {
    struct NoModel;
    #[async_trait]
    impl SurfaceModelPort for NoModel {
        async fn generate_step(
            &self,
            _: &EpochHeader,
            _: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            panic!("mode changes must never invoke a model")
        }
    }
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(InMemorySessionPersistence::new()),
        Arc::new(NoModel),
    );
    let mut modes = std::collections::BTreeMap::new();
    super::acp_set_mode(&harness, &mut modes, "one", ExecutionMode::Plan)
        .await
        .unwrap();
    assert_eq!(
        super::acp_get_mode(&harness, &modes, "one").await,
        ExecutionMode::Plan
    );
    assert_eq!(
        super::acp_get_mode(&harness, &modes, "two").await,
        ExecutionMode::Execute
    );
    assert!(super::acp_get_plan(&harness, "one").await.is_none());
}
