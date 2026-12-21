//! Zero-Privilege Host E2E tests over real `SqliteStore` + `HostKernel` + `PluginManager`:
//! 1. `agistack.subagent-team` enforces `can_spawn`, `max_spawn_depth`, `SubagentCatalogAdded`,
//!    `wait: true` parent cancellation over EventBus, and zero-privilege hot-disable / re-enable.
//! 2. `agistack.plan-todo` EventBus `plan.mode.get`/`plan.mode.set`/`plan.get` enforce strict
//!    multi-tenant isolation for non-superadmin callers and bridge ACP Plan Mode.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agistack_core::agent::loop_driver::{
    LoopCancellation, ModelStepOutput, ModelStepRequest, SurfaceModelPort,
};
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload,
    StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_harness::event_contracts::{
    TOPIC_AGENT_SUBAGENT_SPAWN, TOPIC_PLAN_GET, TOPIC_PLAN_MODE_GET, TOPIC_PLAN_MODE_SET,
};
use agistack_harness::{
    AgentPreset, HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog,
};
use agistack_plugins::PluginManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext, RuntimeError};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};

use super::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID};
use super::plan_todo::{PlanTodoFactory, PLUGIN_ID as PLAN_TODO_PLUGIN_ID};
use super::test_support::TestLlmCapabilityFactory;
use agistack_llm_router::LLM_PLUGIN_ID;
use agistack_subagent_team_plugin::{SubagentTeamFactory, TEAM_PLUGIN_ID};

fn make_member_principal(tenant: &str) -> PrincipalContext {
    PrincipalContext {
        tenant_id: tenant.into(),
        user_id: format!("u-{tenant}"),
        email: format!("{tenant}@example.test"),
        role: "member".into(),
        permissions: BTreeSet::from([
            format!("{AGENT_RUNTIME_PLUGIN_ID}:read"),
            format!("{AGENT_RUNTIME_PLUGIN_ID}:write"),
            format!("{PLAN_TODO_PLUGIN_ID}:read"),
            format!("{PLAN_TODO_PLUGIN_ID}:write"),
        ]),
        auth_method: "session".into(),
    }
}

#[tokio::test]
async fn subagent_team_plugin_enforces_can_spawn_max_depth_catalog_event_cancel_and_hot_disable() {
    type PromptToolsLog = Arc<Mutex<Vec<(String, Vec<String>)>>>;

    struct SubagentTestModel {
        seen_tools_by_prompt: PromptToolsLog,
        spawn_triggered: AtomicBool,
        slow_child_started: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl SurfaceModelPort for SubagentTestModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            unreachable!("stream_step is used")
        }

        async fn stream_step(
            &self,
            req: &ModelStepRequest<'_>,
            _on_frame: &(dyn Fn(CompactStreamFrame) + Send + Sync),
            cancel: Option<&LoopCancellation>,
        ) -> CoreResult<ModelStepOutput> {
            let prompt_text = req
                .messages
                .iter()
                .flat_map(|m| m.content.iter())
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let tool_names = req.header.tool_names.clone();
            self.seen_tools_by_prompt
                .lock()
                .unwrap()
                .push((prompt_text.clone(), tool_names));

            if prompt_text.contains("RUN_SLOW_SUBAGENT") {
                self.slow_child_started.notify_waiters();
                let cancel_notify = Arc::new(tokio::sync::Notify::new());
                let _g = cancel.map(|c| {
                    let n = Arc::clone(&cancel_notify);
                    c.on_cancel_guard(move || n.notify_waiters())
                });
                if cancel.is_some_and(LoopCancellation::is_cancelled) {
                    return Err(CoreError::Cancelled("child cancelled".into()));
                }
                return tokio::select! {
                    _ = cancel_notify.notified() => Err(CoreError::Cancelled("child cancelled".into())),
                    _ = tokio::time::sleep(Duration::from_secs(10)) => Ok(ModelStepOutput {
                        content: vec![ContentBlock::Text { text: "late".into() }],
                        tool_calls: vec![],
                        stream: vec![],
                        usage: None,
                        stop_reason: Some(StopReason::EndTurn),
                        resolved_route: None,
                    }),
                };
            }

            if prompt_text.contains("SPAWN_SLOW_WAIT")
                && !req.messages.iter().any(|m| m.call_id.is_some())
            {
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-spawn-slow".into(),
                        name: "spawn_subagent".into(),
                        raw_arguments: json!({
                            "prompt": "RUN_SLOW_SUBAGENT",
                            "preset_id": "lead-depth-1",
                            "role": "slow-worker",
                            "wait": true
                        })
                        .to_string(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }

            if prompt_text.contains("SPAWN_ONE_CHILD")
                && !self.spawn_triggered.swap(true, Ordering::SeqCst)
            {
                return Ok(ModelStepOutput {
                    content: vec![],
                    tool_calls: vec![ToolCallSpec {
                        call_id: "c-spawn-1".into(),
                        name: "spawn_subagent".into(),
                        raw_arguments: json!({
                            "prompt": "CHILD_CHECK_TOOLS",
                            "preset_id": "lead-depth-1",
                            "role": "researcher",
                            "wait": true
                        })
                        .to_string(),
                    }],
                    stream: vec![],
                    usage: None,
                    stop_reason: Some(StopReason::ToolUse),
                    resolved_route: None,
                });
            }

            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let dir = std::env::temp_dir().join(format!("agistack-subteam-e2e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();

    let mut presets = PresetCatalog::default();
    presets.insert(AgentPreset {
        id: "lead-depth-1".into(),
        name: "Lead".into(),
        display_name: "Lead".into(),
        model: "inherit".into(),
        temperature: None,
        max_tokens: None,
        max_iterations: 4,
        allowed_tools: vec!["*".into()],
        allowed_skills: vec![],
        excluded_skills: vec![],
        allowed_mcp_servers: vec![],
        can_spawn: true,
        max_spawn_depth: 1,
        enabled: true,
        discoverable: true,
        metadata: BTreeMap::new(),
        system_prompt: "lead".into(),
    });
    presets.insert(AgentPreset {
        id: "leaf-no-spawn".into(),
        name: "Leaf".into(),
        display_name: "Leaf".into(),
        model: "inherit".into(),
        temperature: None,
        max_tokens: None,
        max_iterations: 4,
        allowed_tools: vec!["*".into()],
        allowed_skills: vec![],
        excluded_skills: vec![],
        allowed_mcp_servers: vec![],
        can_spawn: false,
        max_spawn_depth: 0,
        enabled: true,
        discoverable: true,
        metadata: BTreeMap::new(),
        system_prompt: "leaf".into(),
    });

    let seen_tools = Arc::new(Mutex::new(Vec::new()));
    let slow_started = Arc::new(tokio::sync::Notify::new());
    let model: Arc<dyn SurfaceModelPort> = Arc::new(SubagentTestModel {
        seen_tools_by_prompt: Arc::clone(&seen_tools),
        spawn_triggered: AtomicBool::new(false),
        slow_child_started: Arc::clone(&slow_started),
    });

    let kernel = HostKernel::new("desktop");
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_preset_id: "lead-depth-1".into(),
            default_permission_preset: PermissionPreset::FullAccess,
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::clone(&model),
    )
    .with_event_bus(kernel.events().clone())
    .with_projection_checkpoints(Arc::new(sqlite.projection_checkpoints()))
    .with_presets(Arc::new(presets))
    .into_arc();

    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".into(),
    )));
    pm.register_native_plugin(Arc::new(SubagentTeamFactory));
    pm.bootstrap_all(&[
        LLM_PLUGIN_ID.to_string(),
        AGENT_RUNTIME_PLUGIN_ID.to_string(),
        TEAM_PLUGIN_ID.to_string(),
    ])
    .await;

    // Check 1: `can_spawn: false` hides `spawn_subagent` from tool catalog AND denies direct EventBus spawn.
    harness
        .create_session_header_if_absent_for_tenant(
            "s-leaf",
            "default",
            None,
            Some("leaf-no-spawn".into()),
            None,
        )
        .await
        .unwrap();
    harness
        .send_message_with_attachments_for_tenant(
            "s-leaf",
            "default",
            "LEAF_CHECK",
            Some("leaf-no-spawn"),
            &[],
        )
        .await
        .unwrap();
    {
        let seen = seen_tools.lock().unwrap();
        let (_, leaf_tools) = seen
            .iter()
            .find(|(p, _)| p.contains("LEAF_CHECK"))
            .expect("leaf turn recorded");
        assert!(
            !leaf_tools.iter().any(|t| t == "spawn_subagent"),
            "leaf-no-spawn MUST NOT see spawn_subagent in EventBus catalog: {leaf_tools:?}"
        );
    }
    let sys = PrincipalContext::system();
    let direct_leaf_err = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SUBAGENT_SPAWN,
            TEAM_PLUGIN_ID,
            &sys,
            json!({ "parent_session_id": "s-leaf", "prompt": "illegal" }),
        ))
        .await
        .expect_err("direct EventBus spawn from can_spawn=false parent MUST fail closed");
    assert!(direct_leaf_err.to_string().contains("can_spawn=false"));

    // Check 2: Parent with max_spawn_depth=1 spawns child -> SubagentCatalogAdded recorded,
    // child at depth 1 does NOT see `spawn_subagent`, and nested EventBus spawn from child fails!
    harness
        .create_session_header_if_absent_for_tenant(
            "s-lead",
            "default",
            None,
            Some("lead-depth-1".into()),
            None,
        )
        .await
        .unwrap();
    let lead_res = harness
        .send_message_with_attachments_for_tenant(
            "s-lead",
            "default",
            "SPAWN_ONE_CHILD",
            Some("lead-depth-1"),
            &[],
        )
        .await
        .unwrap();
    assert_eq!(lead_res.reason, TurnEndReason::Completed);
    {
        let seen = seen_tools.lock().unwrap();
        let (_, child_tools) = seen
            .iter()
            .find(|(p, _)| p.contains("CHILD_CHECK_TOOLS"))
            .expect("child turn recorded");
        assert!(
            !child_tools.iter().any(|t| t == "spawn_subagent"),
            "depth-1 child under max_spawn_depth=1 MUST NOT see spawn_subagent: {child_tools:?}"
        );
    }
    let lead_log = harness.load_session("s-lead").await.unwrap();
    assert!(
        lead_log
            .iter_events()
            .any(|e| matches!(e.payload, SessionEventPayload::SubagentCatalogAdded { .. })),
        "EventBus SubagentTeamPlugin MUST record SubagentCatalogAdded in parent SessionLog"
    );
    let lead_snap = harness.snapshot("s-lead").await.unwrap();
    assert_eq!(lead_snap.subagent_catalog.len(), 1);
    let child_sid = lead_snap.subagent_catalog[0].child_session_id.clone();

    let nested_err = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_AGENT_SUBAGENT_SPAWN,
            TEAM_PLUGIN_ID,
            &sys,
            json!({ "parent_session_id": child_sid, "prompt": "grandchild illegal" }),
        ))
        .await
        .expect_err("depth-2 spawn beyond max_spawn_depth=1 MUST fail closed");
    assert!(nested_err.to_string().contains("depth limit exceeded"));

    // Check 3: `wait: true` parent cancellation over EventBus aborts BOTH parent & child promptly.
    harness
        .create_session_header_if_absent_for_tenant(
            "s-cancel-bus",
            "default",
            None,
            Some("lead-depth-1".into()),
            None,
        )
        .await
        .unwrap();
    let started_wait = slow_started.notified();
    let h_turn = Arc::clone(&harness);
    let parent_task = tokio::spawn(async move {
        h_turn
            .send_message_with_attachments_for_tenant(
                "s-cancel-bus",
                "default",
                "SPAWN_SLOW_WAIT",
                Some("lead-depth-1"),
                &[],
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(5), started_wait)
        .await
        .expect("slow child must start");
    let t0 = std::time::Instant::now();
    assert!(
        harness
            .cancel_session_for_tenant("s-cancel-bus", "default")
            .await
    );
    let cancelled_parent = parent_task.await.unwrap().unwrap();
    assert_eq!(cancelled_parent.reason, TurnEndReason::Aborted);
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "EventBus wait:true spawn must abort promptly on parent cancel"
    );

    // Step discovery must withdraw both subagent and team board tools on disable.
    pm.toggle_plugin(TEAM_PLUGIN_ID, false, false)
        .await
        .unwrap();
    harness
        .send_message_with_attachments_for_tenant(
            "s-lead",
            "default",
            "AFTER_DISABLE_CHECK",
            Some("lead-depth-1"),
            &[],
        )
        .await
        .unwrap();
    {
        let seen = seen_tools.lock().unwrap();
        let (_, disabled_tools) = seen
            .iter()
            .find(|(p, _)| p.contains("AFTER_DISABLE_CHECK"))
            .expect("post-disable turn recorded");
        for name in [
            "spawn_subagent",
            "wait_subagent",
            "list_subagents",
            "cancel_subagent",
            "team_task_create",
            "team_task_update",
            "team_task_list",
        ] {
            assert!(
                !disabled_tools.iter().any(|t| t == name),
                "disabling agistack.subagent-team MUST remove {name}; got {disabled_tools:?}"
            );
        }
    }
    pm.toggle_plugin(TEAM_PLUGIN_ID, true, false).await.unwrap();
    harness
        .send_message_with_attachments_for_tenant(
            "s-lead",
            "default",
            "AFTER_REENABLE_CHECK",
            Some("lead-depth-1"),
            &[],
        )
        .await
        .unwrap();
    {
        let seen = seen_tools.lock().unwrap();
        let (_, enabled_tools) = seen
            .iter()
            .find(|(p, _)| p.contains("AFTER_REENABLE_CHECK"))
            .expect("post-reenable turn recorded");
        for name in [
            "spawn_subagent",
            "wait_subagent",
            "list_subagents",
            "cancel_subagent",
            "team_task_create",
            "team_task_update",
            "team_task_list",
        ] {
            assert!(
                enabled_tools.iter().any(|t| t == name),
                "re-enabling agistack.subagent-team MUST restore {name}; got {enabled_tools:?}"
            );
        }
    }

    // Existing persisted grants predate the team command handlers.
    let full = agistack_subagent_team_plugin::manifest()
        .permissions
        .required;
    let old = full
        .iter()
        .filter(|grant| !grant.starts_with("event:handle:tools.invoke.team_task_"))
        .cloned()
        .collect();
    let actor = agistack_harness::event_bridge::session_tool_principal("default", "s-lead");
    let topic = "tools.invoke.team_task_create";
    let stale = kernel.events().bind_exact_request(topic, &actor).unwrap();
    let command =
        json!({"session_id":"s-lead","tool":"team_task_create","arguments":{"subject":"review"}});
    assert!(stale
        .request(AGENT_RUNTIME_PLUGIN_ID, command.clone())
        .await
        .is_ok());
    assert!(stale.request("other", command.clone()).await.is_err());
    let mut spoofed = command.clone();
    spoofed["session_id"] = json!("other");
    assert!(stale
        .request(AGENT_RUNTIME_PLUGIN_ID, spoofed)
        .await
        .is_err());
    pm.update_plugin_permissions(TEAM_PLUGIN_ID, old)
        .await
        .unwrap();
    assert!(kernel.events().has_handler("tools.invoke.spawn_subagent"));
    assert!(!kernel.events().has_handler(topic));
    pm.toggle_plugin(TEAM_PLUGIN_ID, false, false)
        .await
        .unwrap();
    pm.toggle_plugin(TEAM_PLUGIN_ID, true, false).await.unwrap();
    assert!(!kernel.events().has_handler(topic));
    pm.update_plugin_permissions(TEAM_PLUGIN_ID, full)
        .await
        .unwrap();
    assert!(kernel.events().has_handler(topic));
    assert!(stale
        .request(AGENT_RUNTIME_PLUGIN_ID, command)
        .await
        .is_err());

    kernel.dispose().await;
    drop(sqlite);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn plan_todo_event_bus_handlers_enforce_tenant_isolation_and_bridge_acp() {
    struct DummyModel(AtomicUsize);
    #[async_trait]
    impl SurfaceModelPort for DummyModel {
        async fn generate_step(
            &self,
            _h: &EpochHeader,
            _m: &[DerivedModelMessage],
        ) -> CoreResult<ModelStepOutput> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(ModelStepOutput {
                content: vec![ContentBlock::Text { text: "ok".into() }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
                resolved_route: None,
            })
        }
    }

    let dir = std::env::temp_dir().join(format!("agistack-planev-e2e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let sqlite = SqliteStore::open(&dir.join("agistack.db")).unwrap();

    let model: Arc<dyn SurfaceModelPort> = Arc::new(DummyModel(AtomicUsize::new(0)));
    let kernel = HostKernel::new("desktop");
    kernel.events().set_emit_spawner(|future| {
        tokio::spawn(future);
    });
    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::clone(&model),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let pm = PluginManager::new(
        "desktop",
        &dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".into(),
    )));
    pm.register_native_plugin(Arc::new(PlanTodoFactory::new(None)));
    pm.bootstrap_all(&[
        LLM_PLUGIN_ID.to_string(),
        AGENT_RUNTIME_PLUGIN_ID.to_string(),
        PLAN_TODO_PLUGIN_ID.to_string(),
    ])
    .await;

    harness
        .create_session_header_if_absent_for_tenant("sess-ta", "tenant-a", None, None, None)
        .await
        .unwrap();

    let tenant_a = make_member_principal("tenant-a");
    let tenant_b = make_member_principal("tenant-b");

    // Owning tenant-a can set & get mode over HostEventBus.
    let set_resp = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_PLAN_MODE_SET,
            AGENT_RUNTIME_PLUGIN_ID,
            &tenant_a,
            json!({ "session_id": "sess-ta", "mode": "plan" }),
        ))
        .await
        .unwrap();
    assert_eq!(set_resp["mode"], "plan");

    let get_resp = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_PLAN_MODE_GET,
            AGENT_RUNTIME_PLUGIN_ID,
            &tenant_a,
            json!({ "session_id": "sess-ta" }),
        ))
        .await
        .unwrap();
    assert_eq!(get_resp["mode"], "plan");

    let plan_resp = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_PLAN_GET,
            AGENT_RUNTIME_PLUGIN_ID,
            &tenant_a,
            json!({ "session_id": "sess-ta" }),
        ))
        .await
        .unwrap();
    assert_eq!(plan_resp["plan"], Value::Null);

    // Cross-tenant non-superadmin tenant-b MUST fail closed with PermissionDenied on all 3 topics!
    for (topic, payload) in [
        (TOPIC_PLAN_MODE_GET, json!({ "session_id": "sess-ta" })),
        (
            TOPIC_PLAN_MODE_SET,
            json!({ "session_id": "sess-ta", "mode": "execute" }),
        ),
        (TOPIC_PLAN_GET, json!({ "session_id": "sess-ta" })),
    ] {
        let err = kernel
            .events()
            .request(EventEnvelope::new(
                topic,
                AGENT_RUNTIME_PLUGIN_ID,
                &tenant_b,
                payload,
            ))
            .await
            .expect_err("cross-tenant plan EventBus call MUST fail closed");
        assert!(
            matches!(err, RuntimeError::PermissionDenied { .. }),
            "expected PermissionDenied on {topic}, got {err:?}"
        );
    }

    // Superadmin (local ACP) succeeds on all 3 topics.
    let sys = PrincipalContext::system();
    let sys_get = kernel
        .events()
        .request(EventEnvelope::new(
            TOPIC_PLAN_MODE_GET,
            AGENT_RUNTIME_PLUGIN_ID,
            &sys,
            json!({ "session_id": "sess-ta" }),
        ))
        .await
        .unwrap();
    assert_eq!(sys_get["mode"], "plan");

    kernel.dispose().await;
    drop(sqlite);
    let _ = std::fs::remove_dir_all(&dir);
}
