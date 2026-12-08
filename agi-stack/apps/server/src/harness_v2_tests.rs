use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use agistack_adapters_mem::StubLlm;
use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, TokenUsage, ToolCallSpec,
};
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolCardView};
use agistack_core::agent::{CompactionPolicy, CostBudget};
use agistack_core::ports::{CoreError, CoreResult, ToolHost};
use agistack_core::tool_definition::ToolDefinition;
use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

use super::{AuthorizedHarnessScope, HarnessV2CutoverConfig, ServerHarnessV2, RUN_CODE_TOOL_NAME};

struct ScriptedModel {
    steps: Mutex<VecDeque<CoreResult<ModelStepOutput>>>,
}

impl ScriptedModel {
    fn from_results(steps: Vec<CoreResult<ModelStepOutput>>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        _messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.steps
            .lock()
            .expect("scripted model lock")
            .pop_front()
            .expect("scripted step available")
    }
}

struct MockToolHost;

#[async_trait]
impl ToolHost for MockToolHost {
    fn list_tools(&self) -> Vec<String> {
        vec!["read_file".to_string(), "search".to_string()]
    }

    fn tool_definition(&self, tool: &str) -> Option<ToolDefinition> {
        Some(ToolDefinition::new(tool, "mock tool", json!({})))
    }

    async fn call(&self, tool: &str, input_json: &str) -> CoreResult<String> {
        let args: Value = serde_json::from_str(input_json).unwrap_or(Value::Null);
        match tool {
            "read_file" => {
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                Ok(json!({ "path": path, "content": format!("file:{path}") }).to_string())
            }
            "search" => {
                let q = args.get("query").and_then(Value::as_str).unwrap_or("");
                Ok(json!({ "query": q, "matches": ["a.rs", "b.rs"] }).to_string())
            }
            _ => Err(CoreError::Tool(format!("unknown tool: {tool}"))),
        }
    }
}

fn test_header() -> EpochHeader {
    EpochHeader {
        provider: "test".into(),
        model: "test-model".into(),
        reasoning_effort: None,
        max_tokens: None,
        tool_names: vec!["read_file".into(), "search".into()],
    }
}

#[test]
fn cutover_config_parses_disabled_all_and_allowlist() {
    assert_eq!(
        HarnessV2CutoverConfig::from_raw(None),
        HarnessV2CutoverConfig::Disabled
    );
    assert_eq!(
        HarnessV2CutoverConfig::from_raw(Some("false")),
        HarnessV2CutoverConfig::Disabled
    );
    assert!(!HarnessV2CutoverConfig::Disabled.is_enabled_for_tenant("t-1"));

    let all = HarnessV2CutoverConfig::from_raw(Some("true"));
    assert_eq!(all, HarnessV2CutoverConfig::AllTenants);
    assert!(all.is_enabled_for_tenant("any-tenant"));

    let allow = HarnessV2CutoverConfig::from_raw(Some("tenant-a, tenant-b"));
    assert!(allow.is_enabled_for_tenant("tenant-a"));
    assert!(allow.is_enabled_for_tenant("tenant-b"));
    assert!(!allow.is_enabled_for_tenant("tenant-c"));
}

#[tokio::test]
async fn server_harness_v2_runs_quickjs_ptc_and_projects_ws_and_snapshot() {
    let tools: Arc<dyn ToolHost> = Arc::new(MockToolHost);
    let harness = ServerHarnessV2::new(
        None,
        Arc::new(StubLlm),
        Arc::clone(&tools),
        HarnessV2CutoverConfig::AllTenants,
    );
    let scope = AuthorizedHarnessScope::new("tenant-1", "project-1", "user-1").expect("scope");

    let model = ScriptedModel::from_results(vec![
        Ok(ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "call-ptc-1".into(),
                name: RUN_CODE_TOOL_NAME.into(),
                raw_arguments: json!({
                    "source": r#"
                        const [a, b] = await Promise.all([
                            tools.read_file({ path: "src/lib.rs" }),
                            tools.search({ query: "ServerHarnessV2" })
                        ]);
                        return {
                            first: a.content,
                            hits: b.matches.length
                        };
                    "#,
                    "allowed_tools": ["read_file", "search"]
                })
                .to_string(),
            }],
            stream: vec![],
            usage: Some(TokenUsage::default()),
        }),
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "QuickJS PTC batch succeeded".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: Some(TokenUsage::default()),
        }),
    ]);

    let (result, ws_envelopes) = harness
        .run_turn_with_model(
            &scope,
            "conv-ptc-1",
            "Run parallel read + search",
            Some("msg-1"),
            &model,
            tools,
            test_header(),
            CostBudget::default(),
            SpillPolicyConfig::default(),
        )
        .await
        .expect("turn must succeed");

    assert_eq!(result.turn, 1);
    assert_eq!(result.steps_executed, 2);
    assert_eq!(
        result.final_text.as_deref(),
        Some("QuickJS PTC batch succeeded")
    );
    assert!(
        result.projection.tool_cards.iter().any(|t| {
            t.name == RUN_CODE_TOOL_NAME
                && t.ptc_dispatches.len() == 2
                && matches!(
                    t.view,
                    Some(ToolCardView::Generic { ref title, .. })
                        if title.contains("quickjs-ng")
                )
        }),
        "projection must contain QuickJS-NG run_code tool card with nested PTC dispatches"
    );
    assert!(
        ws_envelopes.iter().any(|e| e.event_type == "start")
            && ws_envelopes.iter().any(|e| e.event_type == "act")
            && ws_envelopes.iter().any(|e| e.event_type == "observe")
            && ws_envelopes.iter().any(|e| e.event_type == "complete"),
        "ws_compat projection must cover start/act/observe/complete"
    );

    // Tenant isolation: another tenant querying the same conversation_id sees an empty session.
    let other_scope =
        AuthorizedHarnessScope::new("tenant-2", "project-1", "user-1").expect("other scope");
    let other_proj = harness
        .load_projection(&other_scope, "conv-ptc-1")
        .await
        .expect("load other projection");
    assert_eq!(other_proj.current_turn, 0);
    assert!(other_proj.tool_cards.is_empty());
}

#[tokio::test]
async fn server_harness_v2_recovers_from_context_overflow_via_compaction() {
    let tools: Arc<dyn ToolHost> = Arc::new(MockToolHost);
    let policy = CompactionPolicy {
        max_context_tokens: 100_000,
        pressure_threshold_tokens: 100_000,
        target_tokens: 40,
        protect_recent_nodes: 0,
        stage1_inline_bytes: 120,
    };
    let harness = ServerHarnessV2::new(
        None,
        Arc::new(StubLlm),
        Arc::clone(&tools),
        HarnessV2CutoverConfig::AllTenants,
    )
    .with_compaction_policy(policy);
    let scope = AuthorizedHarnessScope::new("tenant-c", "project-c", "user-c").expect("scope");

    // Seed two turns so compaction has an older balanced prefix to summarize.
    for (idx, prompt) in ["turn one", "turn two"].iter().enumerate() {
        let model = ScriptedModel::from_results(vec![Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("answer {}", idx + 1),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: Some(TokenUsage::default()),
        })]);
        harness
            .run_turn_with_model(
                &scope,
                "conv-compact",
                prompt,
                None,
                &model,
                Arc::clone(&tools),
                test_header(),
                CostBudget::default(),
                SpillPolicyConfig::default(),
            )
            .await
            .expect("seed turn");
    }

    let overflow_model = ScriptedModel::from_results(vec![
        Err(CoreError::Llm(
            "400 context_length_exceeded: prompt too long".into(),
        )),
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "recovered after server compaction".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: Some(TokenUsage::default()),
        }),
    ]);

    let (result, _) = harness
        .run_turn_with_model(
            &scope,
            "conv-compact",
            "trigger overflow recovery",
            None,
            &overflow_model,
            tools,
            test_header(),
            CostBudget::default(),
            SpillPolicyConfig::default(),
        )
        .await
        .expect("compaction recovery must succeed");

    assert_eq!(result.turn, 3);
    assert_eq!(
        result.final_text.as_deref(),
        Some("recovered after server compaction")
    );
}

#[tokio::test]
async fn server_harness_v2_http_routes_execute_turn_and_return_projection() {
    let state = crate::prod_api::unit::test_state();
    let app = crate::demo_api::router(state.clone());

    // Unauthorized project fails closed with 403.
    let denied = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/agent/conversations/conv-http-1/projection?project_id=unauthorized-proj")
                .header("authorization", "Bearer ms_sk_dev_test_token")
                .body(Body::empty())
                .expect("denied request"),
        )
        .await
        .expect("denied response");
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let post_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent/conversations/conv-http-1/v2-turn")
                .header("authorization", "Bearer ms_sk_dev_test_token")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "project_id": "dev-project",
                        "prompt": "hello from server v2 route",
                        "message_id": "msg-http-1"
                    })
                    .to_string(),
                ))
                .expect("request"),
        )
        .await
        .expect("post response");
    assert_eq!(post_resp.status(), StatusCode::OK);
    let post_bytes = axum::body::to_bytes(post_resp.into_body(), 1024 * 1024)
        .await
        .expect("post body");
    let post_json: Value = serde_json::from_slice(&post_bytes).expect("post json");
    assert_eq!(post_json["turn"], 1);
    assert!(
        post_json["ws_events_emitted"].as_u64().unwrap_or(0) >= 3,
        "expected ws_compat envelopes to be emitted to EventStream"
    );

    let get_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/agent/conversations/conv-http-1/projection?project_id=dev-project")
                .header("authorization", "Bearer ms_sk_dev_test_token")
                .body(Body::empty())
                .expect("get request"),
        )
        .await
        .expect("get response");
    assert_eq!(get_resp.status(), StatusCode::OK);
    let get_bytes = axum::body::to_bytes(get_resp.into_body(), 1024 * 1024)
        .await
        .expect("get body");
    let get_json: Value = serde_json::from_slice(&get_bytes).expect("get json");
    assert_eq!(get_json["session_id"], "conv-http-1");
    assert_eq!(get_json["current_turn"], 1);
    // `write_scope_warnings` omits empty Vec via `skip_serializing_if`.
    assert!(get_json.get("write_scope_warnings").is_none());
}
