//! M3a Zero-Privilege Host & Plugin Ecosystem end-to-end integration tests:
//! 1. `HostScopedSandboxAdapter` + `ScopedHostSubprocessAdapter` fail-closed `"sandbox:exec"` gate.
//! 2. `HostKernel` `llm:bind` / `llm:use` capability enforcement & live rebind without `SharedModelSlot`.
//! 3. `agistack.ptc-wasm` owning `run_code` purely over `HostEventBus` (`tools.catalog`,
//!    `tools.invoke.run_code`, `ptc.callback.<uuid>`), disappearing on hot-unload.
//! 4. Full packaged dependency graph (`capability:llm` -> `agent-runtime` -> dependents,
//!    plus optional `memory-graph` degradation and cascade disable/re-enable).
//! 5. `agistack.dev-workspace` WS route registered via `ScopedHostApi::ws_register` and auto-disposed.
//! 6. Idempotent legacy vault provider key migration into `agistack.llm-router` scoped namespace.

use std::sync::Arc;

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, EpochHeader, StopReason, ToolCallSpec,
};
use agistack_core::ports::CoreResult;
use agistack_core::SandboxMode;
use agistack_harness::event_contracts::{tool_invoke_topic, TOPIC_TOOLS_CATALOG};
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset};
use agistack_llm::ModelsDevRegistry;
use agistack_plugins::{PluginFactory, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext, ScopedWsPort};
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::DEFAULT_DOCKER_SANDBOX_IMAGE;
use agistack_vault_auth::ApplicationCredentialVault;
use async_trait::async_trait;
use serde_json::json;

use super::agent_runtime::{AgentRuntimeFactory, AGENT_RUNTIME_PLUGIN_ID};
use super::deliverables::{DeliverablesFactory, DELIVERABLES_PLUGIN_ID};
use super::dev_workspace::{DevWorkspaceFactory, DEV_WORKSPACE_PLUGIN_ID};
use super::llm_and_tools::{LlmRouterFactory, LLM_PLUGIN_ID};
use super::memory_observability::{MemoryGraphFactory, MEMORY_PLUGIN_ID};
use super::observability::{ObservabilityFactory, OBSERVABILITY_PLUGIN_ID};
use super::optional_adapters::{BrowserAdapterFactory, BROWSER_PLUGIN_ID};
use super::orchestration::{OrchestrationFactory, PLUGIN_ID as ORCH_PLUGIN_ID};
use super::plan_todo::{PlanTodoFactory, PLUGIN_ID as PLAN_PLUGIN_ID};
use super::ptc_wasm_plugin::{PtcWasmFactory, PTC_PLUGIN_ID};
use super::subagent_team::{SubagentTeamFactory, TEAM_PLUGIN_ID};
use super::test_support::TestLlmCapabilityFactory;
use super::tools_workspace::{WorkspaceToolsFactory, TOOLS_PLUGIN_ID};
use super::workflows::{WorkflowsFactory, WORKFLOWS_PLUGIN_ID};
use super::{
    migrate_legacy_provider_keys_to_plugin_secrets, HostScopedSandboxAdapter,
    VaultScopedSecretAdapter,
};
use crate::mock_model::LocalEchoModel;

#[tokio::test]
async fn m3a_sandbox_exec_revocation_fails_closed_for_tools_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let kernel = HostKernel::new("desktop");
    kernel.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::new(ws.clone())));

    let factory = WorkspaceToolsFactory::new(
        ws.clone(),
        "local".into(),
        SandboxMode::DangerFullAccess,
        false,
        10_000,
        DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
    );
    kernel
        .mount_plugin(factory.build(), None, None)
        .await
        .unwrap();

    // With sandbox:exec granted, bash succeeds through HostScopedSandboxAdapter.
    let ok_res = kernel
        .events()
        .request(EventEnvelope::new(
            tool_invoke_topic("bash"),
            "agent",
            &PrincipalContext::local_desktop(),
            json!({ "arguments": { "command": "echo M3A_SANDBOX_OK" } }),
        ))
        .await
        .unwrap();
    assert!(ok_res["output"]
        .as_str()
        .unwrap()
        .contains("M3A_SANDBOX_OK"));

    // Revoking sandbox:exec immediately blocks bash fail-closed!
    let mut reduced = factory.manifest().permissions.required;
    reduced.retain(|p| p != "sandbox:exec");
    kernel
        .permissions()
        .set_plugin_grants(TOOLS_PLUGIN_ID, reduced);

    let err = kernel
        .events()
        .request(EventEnvelope::new(
            tool_invoke_topic("bash"),
            "agent",
            &PrincipalContext::local_desktop(),
            json!({ "arguments": { "command": "echo SHOULD_FAIL" } }),
        ))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("sandbox:exec") || err.to_string().contains("lacks granted"),
        "expected sandbox:exec permission denial, got: {err}"
    );
    kernel.dispose().await;
}

#[tokio::test]
async fn m3a_llm_bind_and_use_capabilities_are_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("llm.db")).unwrap();
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));

    let llm_factory = LlmRouterFactory::new(
        Arc::new(ModelsDevRegistry::builtin_only()),
        None,
        "local".into(),
        "echo".into(),
        String::new(),
    );
    // Mounting LlmRouterPlugin WITHOUT llm:bind MUST fail closed!
    let mut no_bind = llm_factory.manifest().permissions.required;
    no_bind.retain(|p| p != "llm:bind");
    let err = kernel
        .mount_plugin(llm_factory.build(), None, Some(no_bind))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("llm:bind") && err.to_string().contains("permission denied"),
        "expected llm:bind permission denial, got: {err}"
    );

    // Mounting WITH llm:bind succeeds.
    kernel
        .mount_plugin(llm_factory.build(), None, None)
        .await
        .unwrap();

    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();
    let agent_factory = AgentRuntimeFactory::new(harness, "full_access".into());

    // Mounting AgentRuntimePlugin WITHOUT llm:use MUST fail closed!
    let mut no_use = agent_factory.manifest().permissions.required;
    no_use.retain(|p| p != "llm:use");
    let err2 = kernel
        .mount_plugin(agent_factory.build(), None, Some(no_use))
        .await
        .unwrap_err();
    assert!(
        err2.to_string().contains("llm:use") && err2.to_string().contains("permission denied"),
        "expected llm:use permission denial, got: {err2}"
    );

    kernel.dispose().await;
}

struct RunCodeScriptModel;

#[async_trait]
impl SurfaceModelPort for RunCodeScriptModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let already_ran = messages.iter().any(|m| m.call_id.is_some());
        if !already_ran {
            return Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "call-ptc-1".into(),
                    name: "run_code".into(),
                    raw_arguments: json!({
                        "source": "const out = await tools.list({ path: '.' }); return { listed: String(out) };",
                        "allowed_tools": ["list"]
                    })
                    .to_string(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            });
        }
        let tool_text = messages
            .iter()
            .rev()
            .find_map(|m| {
                m.call_id.as_ref()?;
                m.content.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .unwrap_or_default();
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("PTC_DONE:{tool_text}"),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

#[tokio::test]
async fn m3a_ptc_wasm_plugin_owns_run_code_over_event_bus_and_disappears_on_unload() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("ptc_sentinel.txt"), "hello").unwrap();

    let sqlite = SqliteStore::open(&dir.path().join("ptc.db")).unwrap();
    let kernel = HostKernel::new("desktop");
    kernel.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::new(ws.clone())));

    // Notice: HarnessRuntime has NO `.with_ptc(...)` attached!
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_permission_preset: PermissionPreset::FullAccess,
            default_workspace_root: Some(ws.clone()),
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::new(RunCodeScriptModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let pm = PluginManager::new(
        "desktop",
        dir.path(),
        kernel.clone(),
        Arc::clone(&ptc) as Arc<dyn agistack_runtime::WasmJsExecutorPort>,
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(WorkspaceToolsFactory::new(
        ws.clone(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        10_000,
        DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
    )));
    pm.register_native_plugin(Arc::new(PtcWasmFactory::new(ptc)));
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        Arc::clone(&harness),
        "full_access".into(),
    )));
    pm.bootstrap_all(&[
        LLM_PLUGIN_ID.into(),
        TOOLS_PLUGIN_ID.into(),
        PTC_PLUGIN_ID.into(),
        AGENT_RUNTIME_PLUGIN_ID.into(),
    ])
    .await;

    // 1. run_code runs through EventBus -> agistack.ptc-wasm -> ptc.callback.<uuid> -> list!
    let turn = harness
        .send_message("s-ptc", "run ptc list", None)
        .await
        .unwrap();
    assert!(
        turn.final_text
            .as_deref()
            .unwrap_or("")
            .contains("ptc_sentinel.txt"),
        "expected nested list tool output inside PTC turn, got: {:?}",
        turn.final_text
    );

    // 2. Disabling agistack.ptc-wasm immediately removes run_code from catalog and fails invoke!
    pm.toggle_plugin(PTC_PLUGIN_ID, false, false).await.unwrap();
    let catalog = kernel
        .events()
        .run_intercept(
            EventEnvelope::new(
                TOPIC_TOOLS_CATALOG,
                "test",
                &PrincipalContext::local_desktop(),
                json!({ "tools": [] }),
            ),
            Arc::new(|env| Box::pin(async move { Ok(env.payload) })),
        )
        .await
        .unwrap();
    let has_run_code = catalog["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "run_code");
    assert!(
        !has_run_code,
        "run_code must vanish when ptc-wasm is disabled"
    );

    assert!(kernel
        .events()
        .request(EventEnvelope::new(
            tool_invoke_topic("run_code"),
            "test",
            &PrincipalContext::local_desktop(),
            json!({ "arguments": { "source": "return 1;" } }),
        ))
        .await
        .is_err());

    kernel.dispose().await;
}

#[tokio::test]
async fn m3a_dependency_graph_cascade_ws_routes_and_legacy_vault_migration() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    // 1. Legacy vault migration copies provider:*:api_key into llm-router scoped namespace idempotently.
    let vault = Arc::new(ApplicationCredentialVault::open(dir.path()).unwrap());
    vault
        .put("provider:openai:api_key", "sk-legacy-oa")
        .unwrap();
    vault
        .put("provider:gemini:api_key", "sk-legacy-gem")
        .unwrap();
    migrate_legacy_provider_keys_to_plugin_secrets(Some(&vault));
    migrate_legacy_provider_keys_to_plugin_secrets(Some(&vault));
    assert_eq!(
        vault
            .get_scoped("default", LLM_PLUGIN_ID, "provider.openai.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-legacy-oa")
    );
    assert_eq!(
        vault
            .get_scoped("default", LLM_PLUGIN_ID, "provider.google.api_key")
            .unwrap()
            .as_deref(),
        Some("sk-legacy-gem")
    );
    assert_eq!(vault.get("provider:openai:api_key").unwrap(), None);
    assert_eq!(vault.get("provider:gemini:api_key").unwrap(), None);

    // 2. Dependency graph enforcement across packaged plugins.
    let sqlite = SqliteStore::open(&dir.path().join("deps.db")).unwrap();
    let kernel = HostKernel::new("desktop");
    kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(vault)));
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(LocalEchoModel),
    )
    .with_event_bus(kernel.events().clone())
    .into_arc();

    let pm = PluginManager::new(
        "desktop",
        dir.path(),
        kernel.clone(),
        Arc::new(WasmtimePtcRuntime::new()),
    );
    pm.register_native_plugin(TestLlmCapabilityFactory::passthrough());
    pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
        harness,
        "full_access".into(),
    )));
    pm.register_native_plugin(Arc::new(PlanTodoFactory::new(None)));
    pm.register_native_plugin(Arc::new(OrchestrationFactory::new(None, None)));
    pm.register_native_plugin(Arc::new(WorkflowsFactory::new(ws.clone(), None)));
    pm.register_native_plugin(Arc::new(DeliverablesFactory::new(ws.clone(), None)));
    pm.register_native_plugin(Arc::new(SubagentTeamFactory));
    pm.register_native_plugin(Arc::new(ObservabilityFactory));
    pm.register_native_plugin(Arc::new(MemoryGraphFactory::new(
        Arc::new(sqlite.memories()),
        Arc::new(sqlite.graph()),
        None,
        None,
    )));
    pm.register_native_plugin(Arc::new(DevWorkspaceFactory::new(
        ws.clone(),
        vec![],
        Default::default(),
    )));
    pm.register_native_plugin(Arc::new(BrowserAdapterFactory));

    // MemoryGraph has optional agent-runtime dependency -> activates cleanly without agent-runtime!
    pm.toggle_plugin(MEMORY_PLUGIN_ID, true, false)
        .await
        .unwrap();
    assert!(kernel
        .context()
        .plugin_registry()
        .is_active(MEMORY_PLUGIN_ID));

    // Dependent refuses mount before required agent-runtime is active!
    assert!(pm.toggle_plugin(PLAN_PLUGIN_ID, true, false).await.is_err());

    // AgentRuntime has optional capability:llm / workspace-tools / dev-workspace deps,
    // so it boots cleanly even without llm-router (degrading gracefully to LocalEchoModel).
    pm.toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, true, false)
        .await
        .unwrap();
    assert!(kernel
        .context()
        .plugin_registry()
        .is_active(AGENT_RUNTIME_PLUGIN_ID));

    // Bootstrap full default stack (BrowserAdapterFactory stays disabled by default!).
    let defaults: Vec<String> = [
        LLM_PLUGIN_ID,
        AGENT_RUNTIME_PLUGIN_ID,
        PLAN_PLUGIN_ID,
        ORCH_PLUGIN_ID,
        WORKFLOWS_PLUGIN_ID,
        DELIVERABLES_PLUGIN_ID,
        TEAM_PLUGIN_ID,
        OBSERVABILITY_PLUGIN_ID,
        MEMORY_PLUGIN_ID,
        DEV_WORKSPACE_PLUGIN_ID,
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    pm.bootstrap_all(&defaults).await;

    // Non-cascade disable of llm-router succeeds because agent-runtime depends on capability:llm optionally!
    pm.toggle_plugin(LLM_PLUGIN_ID, false, false).await.unwrap();
    assert!(!kernel.context().plugin_registry().is_active(LLM_PLUGIN_ID));
    assert!(kernel
        .context()
        .plugin_registry()
        .is_active(AGENT_RUNTIME_PLUGIN_ID));
    pm.toggle_plugin(LLM_PLUGIN_ID, true, false).await.unwrap();

    // DevWorkspace registered WS /terminals/{id} on HostKernel::ws_routes()!
    assert!(kernel
        .ws_routes()
        .match_ws(DEV_WORKSPACE_PLUGIN_ID, "/terminals/term-1")
        .is_some());
    assert!(kernel.ws_routes().list_ws().iter().any(|r| {
        r.plugin_id == DEV_WORKSPACE_PLUGIN_ID
            && r.method == "WS"
            && r.full_path == "/api/v1/p/agistack.dev-workspace/ws/terminals/{id}"
    }));
    // DevWorkspace is an optional dependency of tools/skills/workflows/deliverables/lsp/agent-runtime,
    // so non-cascade disable succeeds cleanly and auto-disposes its WS route.
    pm.toggle_plugin(DEV_WORKSPACE_PLUGIN_ID, false, false)
        .await
        .unwrap();
    assert!(kernel
        .ws_routes()
        .match_ws(DEV_WORKSPACE_PLUGIN_ID, "/terminals/term-1")
        .is_none());

    // Non-cascade disable of agent-runtime MUST still fail while 6 required dependents are active.
    assert!(pm
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, false, false)
        .await
        .is_err());

    // Cascade disable of agent-runtime unloads all 6 required dependents cleanly.
    let dis = pm
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, false, true)
        .await
        .unwrap();
    for dep in [
        PLAN_PLUGIN_ID,
        ORCH_PLUGIN_ID,
        WORKFLOWS_PLUGIN_ID,
        DELIVERABLES_PLUGIN_ID,
        TEAM_PLUGIN_ID,
        OBSERVABILITY_PLUGIN_ID,
    ] {
        assert!(
            dis.affected_plugins.contains(&dep.to_string()),
            "missing {dep}"
        );
        assert!(!kernel.context().plugin_registry().is_active(dep));
    }

    // Cascade re-enable restores all 6 required dependents and keeps opt-in browser disabled.
    let ena = pm
        .toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, true, true)
        .await
        .unwrap();
    for dep in [
        AGENT_RUNTIME_PLUGIN_ID,
        PLAN_PLUGIN_ID,
        ORCH_PLUGIN_ID,
        WORKFLOWS_PLUGIN_ID,
        DELIVERABLES_PLUGIN_ID,
        TEAM_PLUGIN_ID,
        OBSERVABILITY_PLUGIN_ID,
    ] {
        assert!(
            ena.affected_plugins.contains(&dep.to_string()),
            "missing {dep}"
        );
        assert!(kernel.context().plugin_registry().is_active(dep));
    }
    assert!(!kernel
        .context()
        .plugin_registry()
        .is_active(BROWSER_PLUGIN_ID));

    kernel.dispose().await;
}

async fn query_tools_workspace_status(kernel: &HostKernel) -> serde_json::Value {
    let matched = kernel
        .routes()
        .match_route(TOOLS_PLUGIN_ID, "GET", "/status")
        .expect("tools-workspace GET /status route");
    let resp = (matched.handler)(agistack_runtime::PluginHttpRequest {
        method: "GET".into(),
        plugin_id: TOOLS_PLUGIN_ID.into(),
        relative_path: "/status".into(),
        full_path: format!("/api/v1/p/{TOOLS_PLUGIN_ID}/status"),
        path_params: Default::default(),
        query: Default::default(),
        headers: Default::default(),
        body: Vec::new(),
        principal: PrincipalContext::local_desktop(),
        trace_id: String::new(),
    })
    .await;
    assert_eq!(resp.status, 200);
    serde_json::from_slice(resp.body_bytes()).unwrap()
}

fn default_tools_factory(ws: &std::path::Path) -> WorkspaceToolsFactory {
    WorkspaceToolsFactory::new(
        ws.to_path_buf(),
        "local".into(),
        SandboxMode::WorkspaceWrite,
        false,
        10_000,
        DEFAULT_DOCKER_SANDBOX_IMAGE.into(),
    )
}

#[tokio::test]
async fn m3a_tools_workspace_hydrates_persisted_settings_across_reload_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let sqlite = SqliteStore::open(&dir.path().join("tw_hydrate.db")).unwrap();

    // Boot #1: save hardened settings, verify across toggle reload and permission reload.
    {
        let kernel = HostKernel::new("desktop");
        kernel.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::new(ws.clone())));
        let harness = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(sqlite.sessions()),
            Arc::new(LocalEchoModel),
        )
        .with_event_bus(kernel.events().clone())
        .into_arc();

        let factory: Arc<dyn PluginFactory> = Arc::new(default_tools_factory(&ws));
        let pm = PluginManager::new(
            "desktop",
            dir.path(),
            kernel.clone(),
            Arc::clone(&ptc) as Arc<dyn agistack_runtime::WasmJsExecutorPort>,
        );
        pm.register_native_plugin(Arc::clone(&factory));
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness),
            "full_access".into(),
        )));
        pm.bootstrap_all(&[TOOLS_PLUGIN_ID.into(), AGENT_RUNTIME_PLUGIN_ID.into()])
            .await;

        pm.update_plugin_config(
            TOOLS_PLUGIN_ID,
            json!({
                "backend": "docker",
                "sandbox_mode": "read_only",
                "allow_network": true,
                "timeout_ms": 45_000,
                "docker_image": "custom:1.0"
            }),
        )
        .await
        .unwrap();
        let s1 = query_tools_workspace_status(&kernel).await;
        assert_eq!(
            (&s1["sandbox_mode"], &s1["sandbox_backend"]),
            (&json!("read_only"), &json!("docker"))
        );

        // Toggle off -> on reload MUST keep persisted settings and re-publish timeout_ms.
        pm.toggle_plugin(TOOLS_PLUGIN_ID, false, false)
            .await
            .unwrap();
        pm.toggle_plugin(TOOLS_PLUGIN_ID, true, false)
            .await
            .unwrap();
        let s2 = query_tools_workspace_status(&kernel).await;
        assert_eq!(
            (&s2["sandbox_mode"], &s2["sandbox_backend"]),
            (&json!("read_only"), &json!("docker"))
        );
        assert_eq!(harness.tool_timeout_ms(), 45_000);

        // Permission reload MUST keep persisted settings.
        let upd = pm
            .update_plugin_permissions(TOOLS_PLUGIN_ID, factory.manifest().permissions.required)
            .await
            .unwrap();
        assert!(upd.reloaded);
        let s3 = query_tools_workspace_status(&kernel).await;
        assert_eq!(
            (&s3["sandbox_mode"], &s3["sandbox_backend"]),
            (&json!("read_only"), &json!("docker"))
        );
        kernel.dispose().await;
    }

    // Boot #2: simulated host restart with fresh kernel, manager, and default factory.
    {
        let kernel2 = HostKernel::new("desktop");
        kernel2.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::new(ws.clone())));
        let harness2 = HarnessRuntime::new(
            HarnessConfig::default(),
            Arc::new(sqlite.sessions()),
            Arc::new(LocalEchoModel),
        )
        .with_event_bus(kernel2.events().clone())
        .into_arc();
        let pm2 = PluginManager::new("desktop", dir.path(), kernel2.clone(), ptc);
        pm2.register_native_plugin(Arc::new(default_tools_factory(&ws)));
        pm2.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness2),
            "full_access".into(),
        )));
        pm2.bootstrap_all(&[TOOLS_PLUGIN_ID.into(), AGENT_RUNTIME_PLUGIN_ID.into()])
            .await;

        let s4 = query_tools_workspace_status(&kernel2).await;
        assert_eq!(
            (&s4["sandbox_mode"], &s4["sandbox_backend"]),
            (&json!("read_only"), &json!("docker"))
        );
        assert_eq!(harness2.tool_timeout_ms(), 45_000);
        let persisted = pm2.get_plugin_config(TOOLS_PLUGIN_ID).await.unwrap();
        assert_eq!(
            (&persisted["docker_image"], &persisted["allow_network"]),
            (&json!("custom:1.0"), &json!(true))
        );
        kernel2.dispose().await;
    }
}

struct WriteProbeModel;

#[async_trait]
impl SurfaceModelPort for WriteProbeModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        if !messages.iter().any(|m| m.call_id.is_some()) {
            return Ok(ModelStepOutput {
                content: vec![],
                tool_calls: vec![ToolCallSpec {
                    call_id: "call-write-probe".into(),
                    name: "write".into(),
                    raw_arguments: json!({ "path": "preset_probe.txt", "content": "blocked" })
                        .to_string(),
                }],
                stream: vec![],
                usage: None,
                stop_reason: Some(StopReason::ToolUse),
                resolved_route: None,
            });
        }
        let tool_text = messages
            .iter()
            .rev()
            .find_map(|m| {
                m.call_id.as_ref()?;
                m.content.iter().find_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.clone()),
                    _ => None,
                })
            })
            .unwrap_or_default();
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("WRITE_PROBE_DONE:{tool_text}"),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

#[tokio::test]
async fn m3a_agent_runtime_hydrates_persisted_preset_across_reload_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let ptc = Arc::new(WasmtimePtcRuntime::new());
    let db_path = dir.path().join("ar_hydrate.db");
    let mk_harness = |kernel: &HostKernel| {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        HarnessRuntime::new(
            HarnessConfig {
                default_permission_preset: PermissionPreset::FullAccess,
                default_workspace_root: Some(ws.clone()),
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            Arc::new(WriteProbeModel),
        )
        .with_event_bus(kernel.events().clone())
        .into_arc()
    };

    // Boot #1: persist preset = "read_only" and verify across plugin reload.
    {
        let kernel = HostKernel::new("desktop");
        let harness = mk_harness(&kernel);
        let pm = PluginManager::new(
            "desktop",
            dir.path(),
            kernel.clone(),
            Arc::clone(&ptc) as Arc<dyn agistack_runtime::WasmJsExecutorPort>,
        );
        pm.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness),
            "full_access".into(),
        )));
        pm.bootstrap_all(&[AGENT_RUNTIME_PLUGIN_ID.into()]).await;

        pm.update_plugin_config(AGENT_RUNTIME_PLUGIN_ID, json!({ "preset": "read_only" }))
            .await
            .unwrap();
        assert_eq!(harness.permission_preset(), PermissionPreset::ReadOnly);
        pm.toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, false, false)
            .await
            .unwrap();
        pm.toggle_plugin(AGENT_RUNTIME_PLUGIN_ID, true, false)
            .await
            .unwrap();
        assert_eq!(harness.permission_preset(), PermissionPreset::ReadOnly);
        kernel.dispose().await;
    }

    // Boot #2: simulated restart with fresh HarnessRuntime defaulting to FullAccess.
    {
        let kernel2 = HostKernel::new("desktop");
        kernel2.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::new(ws.clone())));
        let harness2 = mk_harness(&kernel2);
        let pm2 = PluginManager::new("desktop", dir.path(), kernel2.clone(), ptc);
        pm2.register_native_plugin(Arc::new(default_tools_factory(&ws)));
        pm2.register_native_plugin(Arc::new(AgentRuntimeFactory::new(
            Arc::clone(&harness2),
            "full_access".into(),
        )));
        pm2.bootstrap_all(&[TOOLS_PLUGIN_ID.into(), AGENT_RUNTIME_PLUGIN_ID.into()])
            .await;

        assert_eq!(harness2.permission_preset(), PermissionPreset::ReadOnly);
        let turn = harness2
            .send_message("s-preset-restart", "write file", None)
            .await
            .unwrap();
        assert!(!ws.join("preset_probe.txt").exists());
        let final_text = turn.final_text.as_deref().unwrap_or("");
        assert!(
            final_text.contains("read_only permission preset")
                || final_text.contains("PERMISSION_READ_ONLY"),
            "expected read_only denial in tool output, got: {final_text}"
        );
        kernel2.dispose().await;
    }
}
