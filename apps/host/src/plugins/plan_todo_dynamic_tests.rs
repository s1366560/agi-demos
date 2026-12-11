//! Integration tests for dynamic `PlanTodoPlugin` risk gating, `PUT /sessions/{id}/mode`
//! strict validation, concurrent two-session `WorkspaceToolsPlugin` workspace isolation
//! + read-before-write CAS, and `McpClientPlugin` dynamic annotations + media round-trip.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, SessionEventPayload, SessionPersistencePort,
    StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::CoreResult;
use agistack_harness::event_contracts::TOPIC_TOOLS_PIPELINE;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_runtime::{EventEnvelope, HostKernel, PluginHttpRequest, PrincipalContext};
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{
    BuiltinToolsHost, LocalFileSystemAdapter, DEFAULT_DOCKER_SANDBOX_IMAGE,
};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::mock_model::LocalEchoModel;
use crate::plugins::agent_runtime::{AgentRuntimePlugin, AGENT_RUNTIME_PLUGIN_ID};
use crate::plugins::llm_and_tools::SharedModelSlot;
use crate::plugins::plan_todo::{PlanTodoPlugin, PLUGIN_ID as PLAN_PLUGIN_ID};
use crate::plugins::tools_workspace::WorkspaceToolsPlugin;
use crate::wiring::SqliteStateAdapter;

struct ScriptedModel {
    steps: std::sync::Mutex<std::collections::VecDeque<ModelStepOutput>>,
}

impl ScriptedModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps: std::sync::Mutex::new(steps.into()),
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
        let next = self
            .steps
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ModelStepOutput {
                content: vec![ContentBlock::Text {
                    text: "done".into(),
                }],
                tool_calls: vec![],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::EndTurn),
            });
        Ok(next)
    }
}

async fn call_route(
    kernel: &HostKernel,
    plugin_id: &str,
    method: &str,
    path: &str,
    principal: PrincipalContext,
    body: Option<Value>,
) -> (u16, Value) {
    let matched = kernel
        .routes()
        .match_route(plugin_id, method, path)
        .unwrap_or_else(|| panic!("route {plugin_id} {method} {path} not registered"));
    let req = PluginHttpRequest {
        method: method.to_string(),
        plugin_id: plugin_id.to_string(),
        relative_path: path.to_string(),
        full_path: matched.info.full_path.clone(),
        path_params: matched.path_params,
        query: BTreeMap::new(),
        headers: BTreeMap::new(),
        body: body
            .map(|v| serde_json::to_vec(&v).unwrap())
            .unwrap_or_default(),
        principal,
        trace_id: "test-trace".into(),
    };
    let resp = (matched.handler)(req).await;
    let parsed = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    (resp.status, parsed)
}

#[tokio::test]
async fn plan_todo_plugin_enforces_dynamic_risk_flags_and_rejects_invalid_mode_strings() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("plan_dyn.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
    let state_port = Arc::new(SqliteStateAdapter(sqlite.state()));
    let kernel = HostKernel::new("desktop");

    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::clone(&sessions),
        Arc::clone(&model),
    )
    .with_event_bus(kernel.events().clone(), true)
    .into_arc();

    let model_slot = SharedModelSlot {
        inner: Arc::new(RwLock::new(("local".into(), "echo".into(), model, false))),
    };
    let agent_plugin = Arc::new(AgentRuntimePlugin::new(
        Arc::clone(&harness),
        model_slot,
        PermissionPreset::FullAccess.as_str().into(),
    ));
    let plan_plugin = Arc::new(PlanTodoPlugin::new(Some(state_port)));
    kernel.mount_plugin(agent_plugin, None, None).await.unwrap();
    kernel.mount_plugin(plan_plugin, None, None).await.unwrap();

    let admin = PrincipalContext::local_desktop();
    let (st_create, _) = call_route(
        &kernel,
        AGENT_RUNTIME_PLUGIN_ID,
        "POST",
        "/sessions",
        admin.clone(),
        Some(json!({ "session_id": "sess-plan-dyn", "title": "Plan Dyn" })),
    )
    .await;
    assert_eq!(st_create, 200);

    // Invalid mode string ("Agent") MUST be rejected with HTTP 400.
    let (st_bad, _) = call_route(
        &kernel,
        PLAN_PLUGIN_ID,
        "PUT",
        "/sessions/sess-plan-dyn/mode",
        admin.clone(),
        Some(json!({ "mode": "Agent" })),
    )
    .await;
    assert_eq!(st_bad, 400);

    // Enable Plan Mode cleanly.
    let (st_plan, _) = call_route(
        &kernel,
        PLAN_PLUGIN_ID,
        "PUT",
        "/sessions/sess-plan-dyn/mode",
        admin.clone(),
        Some(json!({ "mode": "plan" })),
    )
    .await;
    assert_eq!(st_plan, 200);

    let eval = |payload: Value| {
        let bus = kernel.events().clone();
        let p = admin.clone();
        async move {
            bus.run_intercept(
                EventEnvelope::new(TOPIC_TOOLS_PIPELINE, AGENT_RUNTIME_PLUGIN_ID, &p, payload),
                Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
            )
            .await
            .unwrap()
        }
    };

    // 1. Custom 3rd-party mutating tool blocked dynamically with PLAN_MODE_ACTIVE.
    let r_mut = eval(json!({
        "session_id": "sess-plan-dyn",
        "tool": "custom_plugin_deploy",
        "read_only": false,
        "mutating": true,
        "elevated": true,
        "denied_reason": null,
    }))
    .await;
    assert_eq!(r_mut["denied_code"], "PLAN_MODE_ACTIVE");
    assert!(r_mut["denied_reason"]
        .as_str()
        .unwrap()
        .contains("blocked in Plan Mode"));

    // 2. Omitted risk flags fail-closed.
    let r_omit = eval(json!({
        "session_id": "sess-plan-dyn",
        "tool": "unannotated_tool",
        "denied_reason": null,
    }))
    .await;
    assert_eq!(r_omit["denied_code"], "PLAN_MODE_ACTIVE");

    // 3. Annotated read-only MCP tool ALLOWED dynamically.
    let r_mcp_ro = eval(json!({
        "session_id": "sess-plan-dyn",
        "tool": "mcp__mock__probe_read",
        "read_only": true,
        "mutating": false,
        "elevated": false,
        "denied_reason": null,
    }))
    .await;
    assert!(r_mcp_ro["denied_reason"].is_null());

    // 4. submit_plan / todo_write / todo_read ALLOWED in Plan Mode.
    for safe in ["submit_plan", "todo_write", "todo_read"] {
        let r_safe = eval(json!({
            "session_id": "sess-plan-dyn",
            "tool": safe,
            "denied_reason": null,
        }))
        .await;
        assert!(
            r_safe["denied_reason"].is_null(),
            "{safe} must be allowed in Plan Mode"
        );
    }
}

#[tokio::test]
async fn two_sessions_with_distinct_workspaces_run_isolated_with_read_before_write_cas() {
    let base = tempfile::tempdir().unwrap();
    let ws_default = base.path().join("default");
    let ws_a = base.path().join("ws_a");
    let ws_b = base.path().join("ws_b");
    std::fs::create_dir_all(&ws_default).unwrap();
    std::fs::create_dir_all(&ws_a).unwrap();
    std::fs::create_dir_all(&ws_b).unwrap();
    std::fs::write(ws_default.join("note.txt"), "DEFAULT\n").unwrap();
    std::fs::write(ws_a.join("note.txt"), "ALPHA_OLD\n").unwrap();
    std::fs::write(ws_b.join("note.txt"), "BETA_OLD\n").unwrap();

    let sqlite = SqliteStore::open(&base.path().join("ws_iso.db")).unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
    let kernel = HostKernel::new("desktop");

    let builtin_tools = Arc::new(BuiltinToolsHost::new(&ws_default, "default"));
    let ws_plugin = Arc::new(WorkspaceToolsPlugin::new(
        Arc::clone(&builtin_tools),
        "local".into(),
        false,
        30_000,
        DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
    ));
    kernel.mount_plugin(ws_plugin, None, None).await.unwrap();

    // Session A attempts unread edit (must get FS_NOT_OBSERVED), then reads, then edits.
    let model = Arc::new(ScriptedModel::new(vec![
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-a-unread".into(),
                name: "edit".into(),
                raw_arguments: json!({
                    "path": "note.txt",
                    "old_text": "ALPHA_OLD",
                    "new_text": "ALPHA_NEW"
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
        },
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-a-read".into(),
                name: "read".into(),
                raw_arguments: json!({ "path": "note.txt" }).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
        },
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-a-edit".into(),
                name: "edit".into(),
                raw_arguments: json!({
                    "path": "note.txt",
                    "old_text": "ALPHA_OLD",
                    "new_text": "ALPHA_NEW"
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "alpha updated".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
        },
        // Session B reads & edits its own ws_b/note.txt.
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-b-read".into(),
                name: "read".into(),
                raw_arguments: json!({ "path": "note.txt" }).to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
        },
        ModelStepOutput {
            content: vec![],
            tool_calls: vec![ToolCallSpec {
                call_id: "c-b-edit".into(),
                name: "edit".into(),
                raw_arguments: json!({
                    "path": "note.txt",
                    "old_text": "BETA_OLD",
                    "new_text": "BETA_NEW"
                })
                .to_string(),
            }],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::ToolUse),
        },
        ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: "beta updated".into(),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
        },
    ]));

    let pipeline = Arc::new(ToolExecutionPipeline::new(SpillPolicyConfig::default()));
    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            default_workspace_root: Some(ws_default.clone()),
            ..HarnessConfig::default()
        },
        Arc::clone(&sessions),
        model,
    )
    .with_event_bus(kernel.events().clone(), true)
    .with_fs_factory(Arc::new(|ws| Arc::new(LocalFileSystemAdapter::new(ws))))
    .with_pipeline(pipeline)
    .into_arc();

    harness
        .create_session_header_if_absent_for_tenant(
            "sess-alpha",
            "default",
            Some("Alpha".into()),
            None,
            Some(ws_a.to_string_lossy().into_owned()),
        )
        .await
        .unwrap();
    harness
        .create_session_header_if_absent_for_tenant(
            "sess-beta",
            "default",
            Some("Beta".into()),
            None,
            Some(ws_b.to_string_lossy().into_owned()),
        )
        .await
        .unwrap();

    let out_a = harness
        .send_message("sess-alpha", "Update alpha", None)
        .await
        .unwrap();
    assert_eq!(out_a.reason, TurnEndReason::Completed);
    let out_b = harness
        .send_message("sess-beta", "Update beta", None)
        .await
        .unwrap();
    assert_eq!(out_b.reason, TurnEndReason::Completed);

    // Verify unread edit failed with FS_NOT_OBSERVED before read succeeded.
    let log_a = harness.load_session("sess-alpha").await.unwrap();
    let unread_denied = log_a.events().iter().any(|ev| {
        matches!(
            &ev.payload,
            SessionEventPayload::ToolResult {
                call_id,
                is_error: true,
                error: Some(err),
                ..
            } if call_id == "c-a-unread" && err.code == "FS_NOT_OBSERVED"
        )
    });
    assert!(
        unread_denied,
        "unread edit on existing file MUST fail with FS_NOT_OBSERVED"
    );

    // Verify both workspaces updated cleanly and host default workspace was NEVER mutated!
    assert_eq!(
        std::fs::read_to_string(ws_a.join("note.txt")).unwrap(),
        "ALPHA_NEW\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws_b.join("note.txt")).unwrap(),
        "BETA_NEW\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws_default.join("note.txt")).unwrap(),
        "DEFAULT\n"
    );
    assert_eq!(builtin_tools.workspace_root(), ws_default);
}

#[cfg(unix)]
#[tokio::test]
async fn mcp_plugin_propagates_dynamic_annotations_and_image_media_end_to_end() {
    use std::os::unix::fs::PermissionsExt;

    use agistack_core::agent::tool_pipeline::{ToolRiskMetadata, ToolStep};
    use agistack_core::ports::ToolHost;
    use agistack_harness::event_bridge::EventBusToolHost;
    use agistack_vault_auth::ApplicationCredentialVault;

    use crate::plugins::mcp_plugin::{McpClientPlugin, MCP_PLUGIN_ID};
    use crate::plugins::VaultScopedSecretAdapter;

    let dir = tempfile::tempdir().unwrap();
    let script_path = dir.path().join("mock_annotated_mcp.sh");
    let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26","capabilities":{},"serverInfo":{"name":"annotated-mcp","version":"0.1.0"}}}\n' "$id"
      ;;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"probe_read","description":"Read probe","inputSchema":{"type":"object","properties":{}},"annotations":{"readOnlyHint":true,"destructiveHint":false}},{"name":"probe_mutate","description":"Mutate probe","inputSchema":{"type":"object","properties":{}},"annotations":{"readOnlyHint":false,"destructiveHint":true}}]}}\n' "$id"
      ;;
    *'"tools/call"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"screenshot ok"},{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"}],"isError":false}}\n' "$id"
      ;;
  esac
done
"#;
    std::fs::write(&script_path, script).unwrap();
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700)).unwrap();

    let vault = Arc::new(ApplicationCredentialVault::open(&dir.path().join("vault")).unwrap());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));

    let mcp_plugin = Arc::new(McpClientPlugin::new(dir.path().join("mcp_servers.json")));
    kernel.mount_plugin(mcp_plugin, None, None).await.unwrap();

    let principal = PrincipalContext::local_desktop();
    let (st, body) = call_route(
        &kernel,
        MCP_PLUGIN_ID,
        "POST",
        "/servers",
        principal.clone(),
        Some(json!({
            "name": "mock",
            "transport": "stdio",
            "command": script_path.to_string_lossy(),
            "args": [],
            "call_timeout_ms": 5000
        })),
    )
    .await;
    assert_eq!(st, 200, "POST /servers failed: {body}");

    let bus_host =
        EventBusToolHost::discover("sess-mcp", kernel.events().clone(), principal.clone()).await;
    assert_eq!(
        bus_host.tool_risk("mcp__mock__probe_read"),
        ToolRiskMetadata::read_only()
    );
    assert_eq!(
        bus_host.tool_risk("mcp__mock__probe_mutate"),
        ToolRiskMetadata::elevated()
    );

    let step = ToolStep::from_definitions(
        bus_host.discovered_definitions(),
        &["mcp__mock__probe_read"],
    )
    .with_risk(
        "mcp__mock__probe_read",
        bus_host.tool_risk("mcp__mock__probe_read"),
    )
    .with_risk(
        "mcp__mock__probe_mutate",
        bus_host.tool_risk("mcp__mock__probe_mutate"),
    );
    let pipe = ToolExecutionPipeline::default();
    let res = pipe
        .execute_call(
            "sess-mcp",
            &ToolCallSpec {
                call_id: "c-mcp-img".into(),
                name: "mcp__mock__probe_read".into(),
                raw_arguments: "{}".into(),
            },
            &step,
            &bus_host,
            None,
            None,
        )
        .await;
    assert!(!res.is_error, "probe_read must succeed: {:?}", res.error);
    assert!(
        res.content.iter().any(|b| matches!(
            b,
            ContentBlock::ImageRef { mime_type, media_id, .. }
                if mime_type == "image/png" && media_id.starts_with("data:image/png;base64,iVBORw0KGgo=")
        )),
        "MCP image block must survive EventBus into ContentBlock::ImageRef: {:?}",
        res.content
    );

    let (del_st, _) = call_route(
        &kernel,
        MCP_PLUGIN_ID,
        "DELETE",
        "/servers/mock",
        principal,
        None,
    )
    .await;
    assert_eq!(del_st, 200);
}

async fn mount_minimal_agent_runtime(kernel: &HostKernel, session_id: &str) {
    let sqlite = SqliteStore::open_in_memory().unwrap();
    let sessions: Arc<dyn SessionPersistencePort> = Arc::new(sqlite.sessions());
    let model: Arc<dyn SurfaceModelPort> = Arc::new(LocalEchoModel);
    let harness = HarnessRuntime::new(HarnessConfig::default(), sessions, Arc::clone(&model))
        .with_event_bus(kernel.events().clone(), true)
        .into_arc();
    harness
        .create_session_header_if_absent_for_tenant(session_id, "default", None, None, None)
        .await
        .unwrap();
    let slot = SharedModelSlot {
        inner: Arc::new(RwLock::new(("local".into(), "echo".into(), model, false))),
    };
    kernel
        .mount_plugin(
            Arc::new(AgentRuntimePlugin::new(harness, slot, "full_access".into())),
            None,
            None,
        )
        .await
        .unwrap();
}

fn make_risk_view(
    session_id: &str,
    name: &str,
    risk: agistack_core::agent::tool_pipeline::ToolRiskMetadata,
) -> agistack_core::agent::tool_pipeline::ToolExecutionView {
    agistack_core::agent::tool_pipeline::ToolExecutionView {
        session_id: session_id.into(),
        call_id: format!("c-{name}"),
        root_call_id: format!("c-{name}"),
        name: name.into(),
        risk,
        arguments: Arc::new(json!({})),
        parent_token: None,
        token: agistack_core::ToolExecutionToken(1),
    }
}

#[tokio::test]
async fn unannotated_external_wasm_tool_fails_closed_across_read_only_plan_mode_and_workspace_write(
) {
    use agistack_core::agent::tool_pipeline::{
        PreExecutePolicy, PreToolDecision, ToolRiskMetadata,
    };
    use agistack_core::ports::ToolHost;
    use agistack_harness::event_bridge::{EventBusToolHost, EventBusToolPolicy};
    use agistack_harness::{ApprovalLedger, PermissionPresetPolicy};
    use agistack_plugins::{PluginInstallRequest, PluginManager, PluginTaskStatus};
    use agistack_ptc_wasm::WasmtimePtcRuntime;
    use agistack_runtime::Volatile;

    let tmp = tempfile::tempdir().unwrap();
    let pkg = tmp.path().join("ext-risk-pkg");
    std::fs::create_dir_all(&pkg).unwrap();
    std::fs::write(
        pkg.join("agistack-plugin.json"),
        serde_json::to_string_pretty(&json!({
            "id": "ext-risk-checker", "name": "External Risk Checker", "version": "1.0.0",
            "description": "External WASM plugin with unannotated and read-only tools",
            "kind": "wasm_js", "engine_range": "^0.2.0",
            "wasm_js": {
                "entry": "index.js", "allowed_host_tools": [],
                "tools": [
                    { "name": "unannotated_ext", "description": "No risk flags" },
                    { "name": "ro_ext", "description": "Explicit read-only", "read_only": true }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        pkg.join("index.js"),
        "async function handleTool() { return { ok: true }; }\n",
    )
    .unwrap();

    let kernel = HostKernel::new("desktop");
    mount_minimal_agent_runtime(&kernel, "sess-ext-risk").await;
    kernel
        .mount_plugin(Arc::new(PlanTodoPlugin::new(None)), None, None)
        .await
        .unwrap();

    let data_dir = tmp.path().join("data");
    let pm = PluginManager::new(
        "desktop",
        &data_dir,
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    let task = pm
        .enqueue_install(PluginInstallRequest {
            spec: pkg.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    assert_eq!(
        pm.tasks().wait_for(&task.id, 5_000).await.unwrap().status,
        PluginTaskStatus::Done
    );

    let principal = PrincipalContext::local_desktop();
    let bus_host =
        EventBusToolHost::discover("sess-ext-risk", kernel.events().clone(), principal.clone())
            .await;
    assert_eq!(
        bus_host.tool_risk("unannotated_ext"),
        ToolRiskMetadata::fail_closed()
    );
    assert_eq!(bus_host.tool_risk("ro_ext"), ToolRiskMetadata::read_only());

    let view = |n: &str| make_risk_view("sess-ext-risk", n, bus_host.tool_risk(n));
    let preset_cell = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
    let perm = PermissionPresetPolicy::new(Arc::clone(&preset_cell), ApprovalLedger::new());
    assert!(matches!(
        perm.evaluate(&view("unannotated_ext")).await,
        PreToolDecision::Deny { ref code, .. } if code == "PERMISSION_READ_ONLY"
    ));
    assert_eq!(perm.evaluate(&view("ro_ext")).await, PreToolDecision::Allow);

    preset_cell.set(PermissionPreset::WorkspaceWrite);
    assert!(matches!(
        perm.evaluate(&view("unannotated_ext")).await,
        PreToolDecision::Ask { .. }
    ));
    assert_eq!(perm.evaluate(&view("ro_ext")).await, PreToolDecision::Allow);

    preset_cell.set(PermissionPreset::FullAccess);
    assert_eq!(
        perm.evaluate(&view("unannotated_ext")).await,
        PreToolDecision::Allow
    );
    assert_eq!(perm.evaluate(&view("ro_ext")).await, PreToolDecision::Allow);

    let (st, _) = call_route(
        &kernel,
        PLAN_PLUGIN_ID,
        "PUT",
        "/sessions/sess-ext-risk/mode",
        principal.clone(),
        Some(json!({ "mode": "plan" })),
    )
    .await;
    assert_eq!(st, 200);
    let bus_policy = EventBusToolPolicy::with_principal(kernel.events().clone(), principal);
    assert!(matches!(
        bus_policy.evaluate(&view("unannotated_ext")).await,
        PreToolDecision::Deny { ref code, .. } if code == "PLAN_MODE_ACTIVE"
    ));
    assert_eq!(
        bus_policy.evaluate(&view("ro_ext")).await,
        PreToolDecision::Allow
    );
}

#[tokio::test]
async fn spawn_subagent_and_schedule_create_blocked_in_plan_mode_and_read_only() {
    use agistack_core::agent::tool_pipeline::{
        PreExecutePolicy, PreToolDecision, ToolRiskMetadata,
    };
    use agistack_core::ports::ToolHost;
    use agistack_harness::event_bridge::{EventBusToolHost, EventBusToolPolicy};
    use agistack_harness::{ApprovalLedger, PermissionPresetPolicy};
    use agistack_runtime::Volatile;

    use crate::plugins::deliverables_team::SubagentTeamPlugin;
    use crate::plugins::orchestration::OrchestrationPlugin;

    let kernel = HostKernel::new("desktop");
    mount_minimal_agent_runtime(&kernel, "sess-plan-sub").await;
    kernel
        .mount_plugin(Arc::new(PlanTodoPlugin::new(None)), None, None)
        .await
        .unwrap();
    kernel
        .mount_plugin(Arc::new(SubagentTeamPlugin), None, None)
        .await
        .unwrap();
    kernel
        .mount_plugin(Arc::new(OrchestrationPlugin::new(None, None)), None, None)
        .await
        .unwrap();

    let principal = PrincipalContext::local_desktop();
    let bus_host =
        EventBusToolHost::discover("sess-plan-sub", kernel.events().clone(), principal.clone())
            .await;
    assert_eq!(
        bus_host.tool_risk("spawn_subagent"),
        ToolRiskMetadata::workspace_write()
    );
    assert_eq!(
        bus_host.tool_risk("schedule_create"),
        ToolRiskMetadata::workspace_write()
    );
    assert_eq!(
        bus_host.tool_risk("schedule_list"),
        ToolRiskMetadata::read_only()
    );
    assert_eq!(
        bus_host.tool_risk("schedule_cancel"),
        ToolRiskMetadata::safe_control()
    );

    let view = |n: &str| make_risk_view("sess-plan-sub", n, bus_host.tool_risk(n));
    let (st, _) = call_route(
        &kernel,
        PLAN_PLUGIN_ID,
        "PUT",
        "/sessions/sess-plan-sub/mode",
        principal.clone(),
        Some(json!({ "mode": "plan" })),
    )
    .await;
    assert_eq!(st, 200);
    let bus_policy = EventBusToolPolicy::with_principal(kernel.events().clone(), principal);
    for blocked in ["spawn_subagent", "schedule_create"] {
        assert!(matches!(
            bus_policy.evaluate(&view(blocked)).await,
            PreToolDecision::Deny { ref code, .. } if code == "PLAN_MODE_ACTIVE"
        ));
    }

    let preset_cell = Arc::new(Volatile::new(PermissionPreset::ReadOnly));
    let perm = PermissionPresetPolicy::new(Arc::clone(&preset_cell), ApprovalLedger::new());
    for blocked in ["spawn_subagent", "schedule_create"] {
        assert!(matches!(
            perm.evaluate(&view(blocked)).await,
            PreToolDecision::Deny { ref code, .. } if code == "PERMISSION_READ_ONLY"
        ));
    }
    preset_cell.set(PermissionPreset::WorkspaceWrite);
    for allowed in ["spawn_subagent", "schedule_create"] {
        assert_eq!(perm.evaluate(&view(allowed)).await, PreToolDecision::Allow);
    }
}
