//! Stage 5 (v0.7) recorded end-to-end ecosystem, streaming ACP, hybrid vector memory,
//! Agent-First distillation, dynamic capability hot-mount, multi-workspace switching,
//! and audit/telemetry observability scenarios (snapshots 27 through 32, bringing the
//! workspace total to 32 recorded snapshots).

#[path = "common/phase5_models.rs"]
mod phase5_models;

use std::sync::atomic::AtomicUsize;
use std::sync::Arc;
use std::time::Duration;

use agistack_core::agent::doom_loop::{Health, NextAction, SupervisorPort, TriggerReason};
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::EpochHeader;
use agistack_core::agent::types::{Role, TranscriptEntry};
use agistack_core::ports::{GraphStore, MemoryRepository, ToolHost};
use agistack_harness::acp::run_acp_io;
use agistack_harness::{
    detect_workspace_lsps, AuditRecordInput, HarnessConfig, HarnessRuntime, LlmSupervisor,
    ProjectRulesCatalog, SkillCatalog, WorkflowService,
};
use agistack_llm::{AutoBroker, LocalHashEmbedder, ModelTarget, ModelTargetMeta};
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::BuiltinToolsHost;
use phase5_models::{
    AcpTestModel, DistillScriptedModel, DynamicPingHost, DynamicToolCallerModel,
    RouterScriptedModel, SqliteAuditBridge, SupervisorVerdictModel, UsageReportingModel,
};
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[tokio::test]
async fn snapshot_27_streaming_acp_protocol_new_prompt_updates_and_cancel() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "hello-acp-world").unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("acp.db")).unwrap();
    let builtin = Arc::new(BuiltinToolsHost::new(dir.path(), "default"));
    let model: Arc<dyn SurfaceModelPort> = Arc::new(AcpTestModel::new());

    let harness = HarnessRuntime::new(HarnessConfig::default(), Arc::new(sqlite.sessions()), model)
        .with_tool_provider(builtin as Arc<dyn ToolHost>)
        .into_arc();

    let (mut client_w, server_r) = tokio::io::duplex(16 * 1024);
    let (server_w, client_r) = tokio::io::duplex(16 * 1024);

    let h_bg = Arc::clone(&harness);
    let acp_task = tokio::spawn(async move {
        let reader = BufReader::new(server_r);
        run_acp_io(&h_bg, reader, server_w).await.unwrap();
    });

    let mut resp_lines = BufReader::new(client_r).lines();

    // 1. initialize
    let init_req = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} });
    client_w
        .write_all(format!("{init_req}\n").as_bytes())
        .await
        .unwrap();
    let init_resp: Value =
        serde_json::from_str(&resp_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(init_resp["id"], 1);
    assert_eq!(init_resp["result"]["agentInfo"]["name"], "agistack-host");
    assert_eq!(
        init_resp["result"]["agentCapabilities"]["loadSession"],
        true
    );

    // 2. session/new
    let new_req = json!({ "jsonrpc": "2.0", "id": 2, "method": "session/new", "params": {} });
    client_w
        .write_all(format!("{new_req}\n").as_bytes())
        .await
        .unwrap();
    let new_resp: Value =
        serde_json::from_str(&resp_lines.next_line().await.unwrap().unwrap()).unwrap();
    let sid = new_resp["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(sid.starts_with("acp-"));

    // 3. session/set_mode (plan -> execute)
    let mode_plan = json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/set_mode",
        "params": { "sessionId": sid, "mode": "plan" }
    });
    client_w
        .write_all(format!("{mode_plan}\n").as_bytes())
        .await
        .unwrap();
    let mode_resp: Value =
        serde_json::from_str(&resp_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(mode_resp["result"]["mode"], "plan");

    let mode_exec = json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/set_mode",
        "params": { "sessionId": sid, "mode": "execute" }
    });
    client_w
        .write_all(format!("{mode_exec}\n").as_bytes())
        .await
        .unwrap();
    let mode_resp2: Value =
        serde_json::from_str(&resp_lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(mode_resp2["result"]["mode"], "execute");

    // 4. session/prompt with live streaming session/update notifications
    let prompt_req = json!({
        "jsonrpc": "2.0", "id": 5, "method": "session/prompt",
        "params": {
            "sessionId": sid,
            "prompt": [{ "type": "text", "text": "Please read notes.txt" }]
        }
    });
    client_w
        .write_all(format!("{prompt_req}\n").as_bytes())
        .await
        .unwrap();

    let mut saw_chunk = false;
    let mut saw_tool_call = false;
    let mut saw_tool_update = false;
    let mut final_prompt_resp: Option<Value> = None;

    for _ in 0..40 {
        let raw = tokio::time::timeout(Duration::from_secs(5), resp_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg.get("method").and_then(Value::as_str) == Some("session/update") {
            match msg["params"]["update"]["sessionUpdate"].as_str() {
                Some("agent_message_chunk") => saw_chunk = true,
                Some("tool_call") => saw_tool_call = true,
                Some("tool_call_update") => saw_tool_update = true,
                _ => {}
            }
        } else if msg.get("id") == Some(&json!(5)) {
            final_prompt_resp = Some(msg);
            break;
        }
    }
    assert!(saw_chunk, "expected streaming agent_message_chunk");
    assert!(saw_tool_call, "expected streaming tool_call update");
    assert!(saw_tool_update, "expected streaming tool_call_update");
    let final_resp = final_prompt_resp.expect("expected final response for id=5");
    assert_eq!(final_resp["result"]["stopReason"], "completed");
    assert!(final_resp["result"]["text"]
        .as_str()
        .unwrap_or("")
        .contains("ACP complete"));

    // 5. session/load replays history and returns eventCount >= 3
    let load_req = json!({
        "jsonrpc": "2.0", "id": 6, "method": "session/load",
        "params": { "sessionId": sid }
    });
    client_w
        .write_all(format!("{load_req}\n").as_bytes())
        .await
        .unwrap();
    let mut load_resp: Option<Value> = None;
    for _ in 0..30 {
        let raw = resp_lines.next_line().await.unwrap().unwrap();
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg.get("id") == Some(&json!(6)) {
            load_resp = Some(msg);
            break;
        }
    }
    assert!(load_resp.unwrap()["result"]["eventCount"].as_u64().unwrap() >= 3);

    // 6. Concurrent session/prompt + session/cancel
    let slow_prompt = json!({
        "jsonrpc": "2.0", "id": 7, "method": "session/prompt",
        "params": { "sessionId": sid, "prompt": "SLOW_CANCEL_TEST" }
    });
    client_w
        .write_all(format!("{slow_prompt}\n").as_bytes())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let cancel_req = json!({
        "jsonrpc": "2.0", "id": 8, "method": "session/cancel",
        "params": { "sessionId": sid }
    });
    client_w
        .write_all(format!("{cancel_req}\n").as_bytes())
        .await
        .unwrap();

    let mut saw_cancel_ack = false;
    let mut saw_prompt_aborted = false;
    for _ in 0..30 {
        let raw = tokio::time::timeout(Duration::from_secs(3), resp_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let msg: Value = serde_json::from_str(&raw).unwrap();
        if msg.get("id") == Some(&json!(8)) {
            assert_eq!(msg["result"]["cancelled"], true);
            saw_cancel_ack = true;
        } else if msg.get("id") == Some(&json!(7)) {
            saw_prompt_aborted = true;
        }
        if saw_cancel_ack && saw_prompt_aborted {
            break;
        }
    }
    assert!(saw_cancel_ack && saw_prompt_aborted);

    drop(client_w);
    acp_task.await.unwrap();
}

#[tokio::test]
async fn snapshot_28_hybrid_vector_fts_memory_recall_and_graph_upsert() {
    let dir = tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("hybrid.db")).unwrap();
    let tools = BuiltinToolsHost::new(dir.path(), "default")
        .with_memory_repo(Arc::new(sqlite.memories()))
        .with_vector_index(Arc::new(sqlite.vectors()))
        .with_graph_store(Arc::new(sqlite.graph()))
        .with_embedder(Arc::new(LocalHashEmbedder::default()));

    let save1 = tools
        .call(
            "memory_save",
            &json!({
                "title": "Wasm32 Portability Contract",
                "content": "Core and runtime crates compile cleanly to wasm32-unknown-unknown without tokio.",
                "tags": ["architecture", "wasm"]
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(save1.contains("Wasm32 Portability Contract"));

    let save2 = tools
        .call(
            "memory_save",
            &json!({
                "title": "Docker Sandbox Limits",
                "content": "Hardened containers enforce cap_drop ALL, no-new-privileges, and pids_limit.",
                "tags": ["security", "docker"]
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(save2.contains("Docker Sandbox Limits"));

    let search = tools
        .call(
            "memory_search",
            &json!({
                "query": "wasm32 portability crates compile",
                "limit": 5
            })
            .to_string(),
        )
        .await
        .unwrap();
    let parsed: Value = serde_json::from_str(&search).unwrap();
    assert_eq!(parsed["hybrid"], true);
    assert!(parsed["count"].as_u64().unwrap() >= 1);
    assert_eq!(
        parsed["memories"][0]["title"],
        "Wasm32 Portability Contract"
    );

    let upsert = tools
        .call(
            "graph_upsert",
            &json!({
                "source": "AGI Stack",
                "source_type": "Platform",
                "relation": "USES",
                "target": "SQLite",
                "target_type": "Database",
                "fact": "Single-file SQLite powers local-first sessions, vectors, and FTS5."
            })
            .to_string(),
        )
        .await
        .unwrap();
    assert!(upsert.contains("USES"));

    let query = tools
        .call("graph_query", &json!({ "query": "AGI Stack" }).to_string())
        .await
        .unwrap();
    assert!(query.contains("AGI Stack"));
    assert!(query.contains("USES"));
}

#[tokio::test]
async fn snapshot_29_agent_first_memory_distillation_structured_tool_audit() {
    let dir = tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("distill.db")).unwrap();
    let memories: Arc<dyn MemoryRepository> = Arc::new(sqlite.memories());
    let graph: Arc<dyn GraphStore> = Arc::new(sqlite.graph());
    let builtin = Arc::new(
        BuiltinToolsHost::new(dir.path(), "default")
            .with_memory_repo(Arc::clone(&memories))
            .with_vector_index(Arc::new(sqlite.vectors()))
            .with_graph_store(Arc::clone(&graph))
            .with_embedder(Arc::new(LocalHashEmbedder::default())),
    );

    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(DistillScriptedModel),
    )
    .with_tool_provider(builtin as Arc<dyn ToolHost>)
    .into_arc();

    harness
        .send_message(
            "sess-distill-1",
            "We standardized PgStore on composite (tenant_id, project_id, session_id) PKs.",
            None,
        )
        .await
        .unwrap();

    let out = harness
        .distill_session_memory("sess-distill-1")
        .await
        .unwrap();
    assert!(!out.skipped);
    assert_eq!(out.memories_saved, 1);
    assert_eq!(out.graph_edges_upserted, 1);

    let stored_mems = memories.list_by_project("default", 10, 0).await.unwrap();
    assert_eq!(stored_mems.len(), 1);
    assert_eq!(stored_mems[0].title, "PostgreSQL Composite Key");

    let (_entities, edges) = graph.project_slice("default").await.unwrap();
    assert!(!edges.is_empty());

    let audits = harness
        .audit()
        .list(Some("memory_distill"), Some("sess-distill-1"), 10);
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].agent_id, "memory-distiller");
    assert_eq!(audits[0].verdict, "saved:1,edges:1");

    harness
        .send_message("sess-distill-skip", "NO_FACTS_HERE hello!", None)
        .await
        .unwrap();
    let skipped = harness
        .distill_session_memory("sess-distill-skip")
        .await
        .unwrap();
    assert!(skipped.skipped);
    assert_eq!(skipped.memories_saved, 0);
    let skip_audits = harness
        .audit()
        .list(Some("memory_distill"), Some("sess-distill-skip"), 10);
    assert_eq!(skip_audits.len(), 1);
    assert_eq!(skip_audits[0].verdict, "skipped");
}

#[tokio::test]
async fn snapshot_30_lsp_auto_detection_and_dynamic_tool_provider_hot_mount() {
    let dir = tempdir().unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();
    std::fs::write(dir.path().join("tsconfig.json"), "{}").unwrap();
    std::fs::write(dir.path().join("pyproject.toml"), "[project]\n").unwrap();
    std::fs::write(dir.path().join("go.mod"), "module example.com/demo\n").unwrap();

    let detected = detect_workspace_lsps(dir.path());
    let langs: Vec<&str> = detected.iter().map(|d| d.language_id.as_str()).collect();
    assert_eq!(langs, vec!["rust", "typescript", "python", "go"]);

    let sqlite = SqliteStore::open(&dir.path().join("dyn.db")).unwrap();
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(DynamicToolCallerModel(AtomicUsize::new(0))),
    )
    .into_arc();

    assert!(harness.list_dynamic_tool_providers().is_empty());
    harness.register_dynamic_tool_provider("custom-ext", Arc::new(DynamicPingHost));
    assert_eq!(harness.list_dynamic_tool_providers(), vec!["custom-ext"]);

    let res = harness
        .send_message("sess-dyn", "call ext_ping", None)
        .await
        .unwrap();
    assert!(res
        .final_text
        .unwrap_or_default()
        .contains("pong:hot-mounted"));

    assert!(harness.remove_dynamic_tool_provider("custom-ext"));
    assert!(harness.list_dynamic_tool_providers().is_empty());
}

#[tokio::test]
async fn snapshot_31_runtime_workspace_switch_rebinds_tools_rules_and_skills() {
    let ws_a = tempdir().unwrap();
    let ws_b = tempdir().unwrap();
    let data = tempdir().unwrap();

    std::fs::write(ws_a.path().join("hello.txt"), "from-workspace-A").unwrap();
    std::fs::write(ws_a.path().join("AGENTS.md"), "# Rule A\nAlways follow A.").unwrap();
    let skill_a_dir = ws_a.path().join(".agents/skills/skill-alpha");
    std::fs::create_dir_all(&skill_a_dir).unwrap();
    std::fs::write(
        skill_a_dir.join("SKILL.md"),
        "---\nname: skill-alpha\ndescription: Alpha skill\n---\nAlpha body",
    )
    .unwrap();

    std::fs::write(ws_b.path().join("hello.txt"), "from-workspace-B").unwrap();
    std::fs::write(ws_b.path().join("AGENTS.md"), "# Rule B\nAlways follow B.").unwrap();
    let skill_b_dir = ws_b.path().join(".agents/skills/skill-beta");
    std::fs::create_dir_all(&skill_b_dir).unwrap();
    std::fs::write(
        skill_b_dir.join("SKILL.md"),
        "---\nname: skill-beta\ndescription: Beta skill\n---\nBeta body",
    )
    .unwrap();
    let wf_dir = ws_b.path().join(".agents/workflows");
    std::fs::create_dir_all(&wf_dir).unwrap();
    std::fs::write(
        wf_dir.join("deploy.yaml"),
        "id: deploy\nname: Deploy\ndescription: Deploy app\nsteps:\n  - kind: agent_prompt\n    id: s1\n    prompt: Run checks\n",
    )
    .unwrap();

    let sqlite = SqliteStore::open(&data.path().join("ws.db")).unwrap();
    let builtin = Arc::new(BuiltinToolsHost::new(ws_a.path(), "default"));
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::new(DistillScriptedModel),
    )
    .with_skills(SkillCatalog::discover(ws_a.path(), None))
    .with_workflows(WorkflowService::discover(ws_a.path()))
    .with_project_rules(ProjectRulesCatalog::discover(ws_a.path()))
    .with_tool_provider(Arc::clone(&builtin) as Arc<dyn ToolHost>)
    .into_arc();

    let read_a = builtin
        .call("read", &json!({ "path": "hello.txt" }).to_string())
        .await
        .unwrap();
    assert!(read_a.contains("from-workspace-A"));
    assert!(harness
        .project_rules()
        .render_static_section()
        .unwrap_or_default()
        .contains("Rule A"));
    assert!(harness
        .skills()
        .list()
        .iter()
        .any(|s| s.name == "skill-alpha"));

    builtin.set_workspace_root(ws_b.path());
    let summary = harness.switch_workspace(ws_b.path());
    assert_eq!(summary.rules_count, 1);
    assert!(summary.skills_count >= 1);
    assert!(summary.workflows_count >= 1);

    let read_b = builtin
        .call("read", &json!({ "path": "hello.txt" }).to_string())
        .await
        .unwrap();
    assert!(read_b.contains("from-workspace-B"));
    let prompt_b = harness
        .project_rules()
        .render_static_section()
        .unwrap_or_default();
    assert!(prompt_b.contains("Rule B"));
    assert!(!prompt_b.contains("Rule A"));
    assert!(harness
        .skills()
        .list()
        .iter()
        .any(|s| s.name == "skill-beta"));
    assert!(harness.workflows().list().iter().any(|w| w.id == "deploy"));

    let switch_audits = harness.audit().list(Some("workspace_switch"), None, 10);
    assert_eq!(switch_audits.len(), 1);
    assert_eq!(switch_audits[0].verdict, ws_b.path().to_string_lossy());
}

#[tokio::test]
async fn snapshot_32_audit_ledger_autobroker_supervisor_and_telemetry_summary() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("audit_telemetry.db");
    let sqlite = SqliteStore::open(&db_path).unwrap();
    let audit_adapter = Arc::new(SqliteAuditBridge(sqlite.state()));

    let placeholder_model: Arc<dyn SurfaceModelPort> = Arc::new(UsageReportingModel);
    let harness = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite.sessions()),
        Arc::clone(&placeholder_model),
    )
    .with_audit_persistence(audit_adapter)
    .unwrap()
    .into_arc();

    let audit_for_broker = harness.audit().clone();
    let broker = AutoBroker::new(
        vec![
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "fast-target".into(),
                    provider: "openai".into(),
                    model: "gpt-4o-mini".into(),
                    description: "Fast target".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 128_000,
                },
                port: Arc::new(UsageReportingModel),
            },
            ModelTarget {
                meta: ModelTargetMeta {
                    id: "deep-target".into(),
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    description: "Deep target".into(),
                    supports_vision: true,
                    supports_tools: true,
                    max_context_tokens: 200_000,
                },
                port: Arc::new(UsageReportingModel),
            },
        ],
        "fast-target",
    )
    .unwrap()
    .with_router_agent(
        Arc::new(RouterScriptedModel),
        EpochHeader {
            provider: "router".into(),
            model: "router-v1".into(),
            reasoning_effort: None,
            max_tokens: Some(128),
            tool_names: vec!["route_request".into()],
        },
    )
    .with_audit_hook(Arc::new(move |rec| {
        audit_for_broker.record_routing(
            &rec.chosen_target_id,
            &rec.rationale,
            rec.delegated_to_router_agent,
            rec.latency_ms,
        );
    }));

    harness.rebind_model("auto", "auto-broker", Arc::new(broker), false);
    let res = harness
        .send_message("sess-tel-1", "Summarize KV cache hit rate", None)
        .await
        .unwrap();
    assert_eq!(res.final_text.as_deref(), Some("cached-reply"));

    let audit_for_sup = harness.audit().clone();
    let supervisor = LlmSupervisor::new(
        "supervisor-1",
        Arc::new(SupervisorVerdictModel),
        EpochHeader {
            provider: "sup".into(),
            model: "sup-v1".into(),
            reasoning_effort: None,
            max_tokens: Some(128),
            tool_names: vec!["submit_supervisor_verdict".into()],
        },
    )
    .with_audit_hook(Arc::new(move |rec| {
        let verdict = format!("{:?}->{:?}", rec.health, rec.next).to_lowercase();
        audit_for_sup.record(AuditRecordInput {
            kind: "supervisor_verdict".into(),
            session_id: None,
            agent_id: rec.agent_id.clone(),
            tool_name: "submit_supervisor_verdict".into(),
            verdict,
            rationale: rec.rationale.clone(),
            latency_ms: rec.latency_ms,
            payload: json!({
                "trigger_reason": rec.trigger_reason,
                "round": rec.round,
            }),
        });
    }));

    let verdict = supervisor
        .review(
            TriggerReason::DoomLoop,
            5,
            &[TranscriptEntry::new(1, Role::Thought, "Checking tests...")],
        )
        .await
        .unwrap();
    assert_eq!(verdict.health, Health::Healthy);
    assert_eq!(verdict.next, NextAction::Continue);

    let telemetry = harness.telemetry_summary().await.unwrap();
    assert_eq!(telemetry.total_sessions, 1);
    assert_eq!(telemetry.prompt_tokens, 1000);
    assert_eq!(telemetry.completion_tokens, 200);
    assert_eq!(telemetry.cached_tokens, 750);
    assert_eq!(telemetry.cache_write_tokens, 100);
    assert!((telemetry.kv_cache_hit_rate - 0.75).abs() < 1e-6);
    assert!(telemetry.audit_events_count >= 2);

    // Simulate restart on the same SQLite database and verify audit persistence
    let sqlite2 = SqliteStore::open(&db_path).unwrap();
    let harness2 = HarnessRuntime::new(
        HarnessConfig::default(),
        Arc::new(sqlite2.sessions()),
        placeholder_model,
    )
    .with_audit_persistence(Arc::new(SqliteAuditBridge(sqlite2.state())))
    .unwrap()
    .into_arc();

    let persisted_routes = harness2.audit().list(Some("model_route"), None, 10);
    let persisted_sup = harness2.audit().list(Some("supervisor_verdict"), None, 10);
    assert_eq!(persisted_routes.len(), 1);
    assert_eq!(persisted_routes[0].verdict, "fast-target");
    assert_eq!(persisted_sup.len(), 1);
    assert_eq!(persisted_sup[0].verdict, "healthy->continue");
}
