//! Recorded end-to-end architectural snapshot scenarios for the AGI Stack
//! Zero-Privilege "Everything is a Plugin" ecosystem (QuickJS-NG WASM hot-mount
//! over HostEventBus, Declarative Bundle skills/rules/workflows, DSH manifest
//! compatibility & exemptions, self-referential agent tools with ReadOnly guard
//! enforcement, and dual-format Market Index normalization).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::ptc::PtcRuntimePort;
use agistack_core::agent::session::{
    CompactStreamFrame, ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader,
    SessionEventPayload, StopReason, ToolCallSpec, TurnEndReason,
};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_harness::event_bridge::EventBusToolHost;
use agistack_harness::event_contracts::{
    TOPIC_RULES_MOUNT_DIR, TOPIC_RULES_UNMOUNT_DIR, TOPIC_SKILLS_MOUNT_DIR,
    TOPIC_SKILLS_UNMOUNT_DIR, TOPIC_WORKFLOWS_MOUNT_DIR, TOPIC_WORKFLOWS_UNMOUNT_DIR,
};
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog};
use agistack_plugin_tools::PluginToolsFactory;
use agistack_plugins::{
    parse_dsh_hub_catalog, parse_dsh_v1_index, PluginInstallRequest, PluginManager,
    PluginTaskStatus,
};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, PrincipalContext};
use agistack_storage_sqlite::SqliteStore;
use async_trait::async_trait;
use serde_json::{json, Value};

struct ScriptedTurnModel {
    steps: Mutex<VecDeque<ModelStepOutput>>,
}

impl ScriptedTurnModel {
    fn new(steps: Vec<ModelStepOutput>) -> Self {
        Self {
            steps: Mutex::new(VecDeque::from(steps)),
        }
    }
}

#[async_trait]
impl SurfaceModelPort for ScriptedTurnModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        let mut guard = self.steps.lock().unwrap();
        if let Some(next) = guard.pop_front() {
            return Ok(next);
        }
        let last_tool = messages
            .iter()
            .rev()
            .find(|m| m.role == DerivedRole::Tool)
            .map(|m| {
                m.content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_else(|| "done".to_string());
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("observed:{last_tool}"),
            }],
            tool_calls: vec![],
            stream: vec![CompactStreamFrame::TextDelta {
                text: format!("observed:{last_tool}"),
            }],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

fn tool_call_step(call_id: &str, name: &str, args: serde_json::Value) -> ModelStepOutput {
    ModelStepOutput {
        content: vec![],
        tool_calls: vec![ToolCallSpec {
            call_id: call_id.to_string(),
            name: name.to_string(),
            raw_arguments: args.to_string(),
        }],
        stream: vec![],
        usage: None,
        stop_reason: Some(StopReason::ToolUse),
        resolved_route: None,
    }
}

struct TestCatalogs {
    skills: agistack_skills_rules_plugin::SkillCatalog,
    project_rules: agistack_skills_rules_plugin::ProjectRulesCatalog,
    workflows: agistack_workflows_plugin::WorkflowService,
}

async fn build_harness_and_pm(
    data_dir: &std::path::Path,
    model: Arc<dyn SurfaceModelPort>,
    permission_preset: PermissionPreset,
) -> (
    HostKernel,
    Arc<HarnessRuntime>,
    Arc<PluginManager>,
    TestCatalogs,
) {
    let sqlite = SqliteStore::open(&data_dir.join("agistack.db")).unwrap();
    let sessions: Arc<dyn agistack_core::agent::session::SessionPersistencePort> =
        Arc::new(sqlite.sessions());
    let ptc = Arc::new(WasmtimePtcRuntime::new());

    let kernel = HostKernel::new("snapshot-test");

    let cfg = HarnessConfig {
        default_permission_preset: permission_preset,
        use_llm_compaction_summarizer: false,
        default_tool_timeout_ms: 120_000,
        ..HarnessConfig::default()
    };
    let harness = HarnessRuntime::new(cfg, sessions, model)
        .with_event_bus(kernel.events().clone())
        .with_ptc(Arc::clone(&ptc) as Arc<dyn PtcRuntimePort>)
        .with_presets(Arc::new(PresetCatalog::builtin_default()))
        .into_arc();

    let catalogs = TestCatalogs {
        skills: agistack_skills_rules_plugin::SkillCatalog::new(),
        project_rules: agistack_skills_rules_plugin::ProjectRulesCatalog::new(),
        workflows: agistack_workflows_plugin::WorkflowService::new(),
    };

    // Wire EventBus declarative directory mount handlers to standalone catalogs (mirroring
    // `agistack.skills-rules` and `agistack.workflows` plugins in production).
    let effects = kernel.context().effects();
    {
        let s = catalogs.skills.clone();
        kernel
            .events()
            .handle(
                "test.skills",
                TOPIC_SKILLS_MOUNT_DIR,
                Arc::new(move |env| {
                    let skills = s.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env.payload.get("dir").and_then(Value::as_str).unwrap_or("");
                        skills.register_plugin_root(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true }))
                    })
                }),
                effects,
            )
            .unwrap();
    }
    {
        let s = catalogs.skills.clone();
        kernel
            .events()
            .handle(
                "test.skills",
                TOPIC_SKILLS_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let skills = s.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        skills.unregister_plugin_root(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
                effects,
            )
            .unwrap();
    }
    {
        let r = catalogs.project_rules.clone();
        kernel
            .events()
            .handle(
                "test.skills",
                TOPIC_RULES_MOUNT_DIR,
                Arc::new(move |env| {
                    let rules = r.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env.payload.get("dir").and_then(Value::as_str).unwrap_or("");
                        rules.register_plugin_dir(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true }))
                    })
                }),
                effects,
            )
            .unwrap();
    }
    {
        let r = catalogs.project_rules.clone();
        kernel
            .events()
            .handle(
                "test.skills",
                TOPIC_RULES_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let rules = r.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        rules.unregister_plugin_dir(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
                effects,
            )
            .unwrap();
    }
    {
        let w = catalogs.workflows.clone();
        kernel
            .events()
            .handle(
                "test.workflows",
                TOPIC_WORKFLOWS_MOUNT_DIR,
                Arc::new(move |env| {
                    let wf = w.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        let dir = env.payload.get("dir").and_then(Value::as_str).unwrap_or("");
                        wf.register_plugin_dir(pid, PathBuf::from(dir));
                        Ok(json!({ "mounted": true }))
                    })
                }),
                effects,
            )
            .unwrap();
    }
    {
        let w = catalogs.workflows.clone();
        kernel
            .events()
            .handle(
                "test.workflows",
                TOPIC_WORKFLOWS_UNMOUNT_DIR,
                Arc::new(move |env| {
                    let wf = w.clone();
                    Box::pin(async move {
                        let pid = env
                            .payload
                            .get("plugin_id")
                            .and_then(Value::as_str)
                            .unwrap_or(&env.source_plugin);
                        wf.unregister_plugin_dir(pid);
                        Ok(json!({ "unmounted": true }))
                    })
                }),
                effects,
            )
            .unwrap();
    }

    let pm = PluginManager::new("snapshot", data_dir, kernel.clone(), ptc);
    pm.register_native_plugin(Arc::new(PluginToolsFactory::new()));
    pm.bootstrap_all(&["agistack.plugin-tools".into()]).await;
    (kernel, harness, pm, catalogs)
}

async fn bus_has_tool(kernel: &HostKernel, tool_name: &str) -> bool {
    EventBusToolHost::discover("check", kernel.events().clone(), PrincipalContext::system())
        .await
        .list_tools()
        .iter()
        .any(|t| t == tool_name)
}

#[tokio::test]
async fn scenario_plugin_wasm_js_hot_install_execute_and_hot_disable() {
    let tmp = tempfile::tempdir().unwrap();
    let local_pkg = tmp.path().join("my-fx-plugin");
    std::fs::create_dir_all(&local_pkg).unwrap();
    std::fs::write(
        local_pkg.join("agistack-plugin.json"),
        serde_json::to_string_pretty(&json!({
            "id": "local-fx-converter",
            "name": "Local FX Converter",
            "version": "1.0.0",
            "description": "QuickJS-NG WASM currency math plugin",
            "kind": "wasm_js",
            "engine_range": "^0.2.0",
            "config_schema": {
                "type": "object",
                "properties": { "rate": { "type": "number", "minimum": 0.1 } }
            },
            "default_config": { "rate": 7.2 },
            "wasm_js": {
                "entry": "index.js",
                "allowed_host_tools": [],
                "tools": [
                    {
                        "name": "fx_convert",
                        "description": "Convert USD amount using configured exchange rate",
                        "read_only": true,
                        "input_schema": {
                            "type": "object",
                            "required": ["usd"],
                            "properties": { "usd": { "type": "number" } }
                        }
                    }
                ]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        local_pkg.join("index.js"),
        r#"
        async function handleTool(tool, args, config) {
            if (tool === "fx_convert") {
                const rate = Number(config.rate || 7.2);
                return { usd: args.usd, cny: Number((args.usd * rate).toFixed(2)), rate };
            }
            throw new Error("unknown tool");
        }
        "#,
    )
    .unwrap();

    let model = Arc::new(ScriptedTurnModel::new(vec![tool_call_step(
        "call-fx-1",
        "fx_convert",
        json!({ "usd": 100 }),
    )]));
    let (kernel, harness, pm, _catalogs) =
        build_harness_and_pm(tmp.path(), model, PermissionPreset::FullAccess).await;

    // 1. Preflight inspect validates manifest & declared entry before install.
    let preflight = pm.inspect_spec(local_pkg.to_str().unwrap()).await.unwrap();
    assert!(preflight.entries_valid);
    assert_eq!(preflight.declared_tools, vec!["fx_convert"]);

    // 2. Install via FIFO task queue -> zero-restart hot-mount.
    let task = pm
        .enqueue_install(PluginInstallRequest {
            spec: local_pkg.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let settled = pm.tasks().wait_for(&task.id, 90_000).await.unwrap();
    assert_eq!(settled.status, PluginTaskStatus::Done);
    assert!(!settled.needs_restart);

    // 3. Real agent turn executes the hot-mounted QuickJS-NG WASM plugin tool over EventBus!
    let turn = harness
        .send_message("sess-fx", "Convert 100 USD", None)
        .await
        .unwrap();
    let final_text = turn.final_text.unwrap_or_default();
    assert!(
        final_text.contains("720"),
        "expected real WASM fx_convert result 720, got: {final_text}"
    );

    // 4. Hot-disable immediately removes the tool with zero restart.
    let toggled = pm
        .toggle_plugin("local-fx-converter", false, false)
        .await
        .unwrap();
    assert!(!toggled.enabled);
    assert!(!toggled.needs_restart);
    assert!(!bus_has_tool(&kernel, "fx_convert").await);
}

#[tokio::test]
async fn scenario_plugin_declarative_bundle_and_dsh_package_json_compatibility() {
    let tmp = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedTurnModel::new(vec![]));
    let (_kernel, _harness, pm, catalogs) =
        build_harness_and_pm(tmp.path(), model, PermissionPreset::FullAccess).await;

    // Keep this snapshot on the embedded Release Pack. A remote market can
    // otherwise shadow the fixture with a different published version.
    pm.replace_indexes(vec![]).unwrap();
    let t = pm
        .enqueue_install(PluginInstallRequest {
            spec: "agistack-plugin-release-pack".into(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let done = pm.tasks().wait_for(&t.id, 90_000).await.unwrap();
    assert_eq!(done.status, PluginTaskStatus::Done, "{:?}", done.error);

    // Skills, Project Rules, Workflows, and UI Slots are all live immediately!
    assert!(catalogs
        .skills
        .list()
        .iter()
        .any(|s| s.name == "release-audit"));
    assert!(catalogs
        .project_rules
        .list()
        .iter()
        .any(|r| r.path.contains("release-safety.md")));
    assert!(catalogs.workflows.get("release-preflight").is_some());
    assert!(pm
        .ui_assembly()
        .await
        .slots
        .iter()
        .any(|s| s.slot.id == "release-pack-status"));

    // 2. Disabling unloads all 4 declarative artifacts cleanly via Fiber EffectStack!
    pm.toggle_plugin("agistack-plugin-release-pack", false, false)
        .await
        .unwrap();
    assert!(!catalogs
        .skills
        .list()
        .iter()
        .any(|s| s.name == "release-audit"));
    assert!(!catalogs
        .project_rules
        .list()
        .iter()
        .any(|r| r.path.contains("release-safety.md")));
    assert!(catalogs.workflows.get("release-preflight").is_none());
    assert!(!pm
        .ui_assembly()
        .await
        .slots
        .iter()
        .any(|s| s.slot.id == "release-pack-status"));

    // 3. DSH package.json format (manifestVersion: 1) local install succeeds seamlessly.
    let dsh_dir = tmp.path().join("dsh-native-pack");
    std::fs::create_dir_all(dsh_dir.join("rules")).unwrap();
    std::fs::write(
        dsh_dir.join("cordis.patch.yml"),
        "version: 1\nplugins: {}\n",
    )
    .unwrap();
    std::fs::write(
        dsh_dir.join("rules/dsh-style.md"),
        "# DSH Style\nEverything is a plugin.\n",
    )
    .unwrap();
    std::fs::write(
        dsh_dir.join("package.json"),
        serde_json::to_string_pretty(&json!({
            "name": "@dshplugin/everything-rule",
            "version": "1.0.0",
            "description": "DSH manifest v1 pack",
            "engines": { "dsh": "^0.2.0" },
            "dsh": {
                "manifestVersion": 1,
                "bundle": {
                    "patch": "cordis.patch.yml",
                    "platforms": ["linux", "macos"]
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let t_dsh = pm
        .enqueue_install(PluginInstallRequest {
            spec: dsh_dir.to_string_lossy().into_owned(),
            allow_incompatible: false,
            accept_risk: false,
            risk_reason: None,
        })
        .unwrap();
    let dsh_done = pm.tasks().wait_for(&t_dsh.id, 90_000).await.unwrap();
    assert_eq!(dsh_done.status, PluginTaskStatus::Done);
    assert!(catalogs
        .project_rules
        .list()
        .iter()
        .any(|r| r.path.contains("dsh-style.md")));
}

#[tokio::test]
async fn scenario_agent_self_referential_plugin_tools_and_readonly_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let model = Arc::new(ScriptedTurnModel::new(vec![
        tool_call_step(
            "call-market",
            "plugin_market",
            json!({ "action": "search", "query": "json" }),
        ),
        tool_call_step(
            "call-inspect",
            "runtime_inspect",
            json!({ "scope": "services" }),
        ),
        tool_call_step(
            "call-blocked-install",
            "plugin_manager",
            json!({ "action": "install", "spec": "agistack-plugin-text-metrics" }),
        ),
    ]));
    let (kernel, harness, pm, _catalogs) =
        build_harness_and_pm(tmp.path(), model, PermissionPreset::ReadOnly).await;

    // Under ReadOnly: plugin_market & runtime_inspect succeed, plugin_manager is DENIED.
    let turn = harness
        .send_message("sess-ro", "Search and try installing a plugin", None)
        .await
        .unwrap();
    assert_eq!(turn.steps_executed, 4);
    assert!(
        !bus_has_tool(&kernel, "text_metrics").await,
        "ReadOnly mode MUST prevent plugin_manager from installing plugins"
    );

    // A FullAccess session still lacks platform administrative authority.
    harness.set_permission_preset(PermissionPreset::FullAccess);
    let model2 = Arc::new(ScriptedTurnModel::new(vec![tool_call_step(
        "call-install-nonadmin",
        "plugin_manager",
        json!({ "action": "install", "spec": "agistack-plugin-text-metrics", "wait": true }),
    )]));
    harness.rebind_model("test", "scripted", model2, false);
    let turn2 = harness
        .send_message("sess-fa", "Install text metrics plugin", None)
        .await
        .unwrap();
    assert_eq!(turn2.reason, TurnEndReason::Error);
    let events = harness.load_events_range("sess-fa", 0, None).await.unwrap();
    assert!(events.iter().any(|ev| matches!(&ev.payload,
        SessionEventPayload::ToolResult { call_id, is_error: true, error: Some(error), .. }
        if call_id == "call-install-nonadmin" && error.reason.as_deref().is_some_and(|s| s.contains("superadmin"))
    )));
    assert!(!bus_has_tool(&kernel, "text_metrics").await);
    assert_eq!(pm.diagnostics().await.installed_packages_count, 0);
}

#[test]
fn scenario_dual_format_market_indexes_parse_dsh_v1_and_hub_short_keys() {
    let v1 = json!({
        "version": 1,
        "packages": [
            {
                "name": "@dsh/sample",
                "description": "Sample",
                "versions": [
                    { "version": "0.1.0" },
                    { "version": "1.2.0" }
                ]
            }
        ]
    });
    let parsed_v1 = parse_dsh_v1_index(&v1, "v1", "https://example.org/index.json").unwrap();
    assert_eq!(parsed_v1[0].version, "1.2.0");

    let hub = json!({
        "items": [
            {
                "n": "@dshplugin/hub-helper",
                "sg": "hub-helper",
                "o": "dshplugin",
                "vr": "2.4.4",
                "c": "tools",
                "d": "Plugin Hub helper",
                "t": ["hub"],
                "s": 99,
                "f": 12
            }
        ]
    });
    let parsed_hub = parse_dsh_hub_catalog(&hub, "hub").unwrap();
    assert_eq!(parsed_hub[0].id, "hub-helper");
    assert_eq!(parsed_hub[0].stars, 99);
}
