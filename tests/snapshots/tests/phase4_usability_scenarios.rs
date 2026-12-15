//! Stage 4 (v0.6) recorded end-to-end usability, durability & local-first scenarios
//! (snapshots 21 through 26, bringing the workspace total to 26 recorded snapshots):
//! - Local Vision image blob hydration (data_dir/blobs/<sha256> -> OpenAI + Anthropic wire payloads)
//! - Ollama & OpenAI-compatible custom base_url probing & model discovery
//! - Full SQLite restart durability (settings, plans, todos, deliverables, goals, workflows, runs)
//! - AGENTS.md / .agistack/rules discovery with symlink deduplication & KV-cache-stable seq 0 prefix
//! - Session rename, cascading delete, and live hot-reload of skills/workflows/rules
//! - Live sandbox.allow_network Volatile<T> propagation into BuiltinToolsHost::bash

#[path = "common/event_bus_helpers.rs"]
mod event_bus_helpers;
#[path = "common/phase4_bridge.rs"]
mod phase4_bridge;
#[path = "common/phase4_workspace.rs"]
mod phase4_workspace;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agistack_core::agent::loop_driver::{ModelStepOutput, SurfaceModelPort};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
};
use agistack_core::ports::{CoreResult, ToolHost};
use agistack_harness::{HarnessConfig, HarnessRuntime};
use agistack_llm::{
    build_surface_model, probe_provider_models, AnthropicClient, ImageBlobResolver,
    LlmProviderConfig, ModelsDevRegistry, OpenAiCompatibleClient,
};
use agistack_orchestration_contracts::SessionGoal;
use agistack_plan_todo_contracts::{ExecutionMode, PlanStatus, TodoItem, TodoStatus};
use agistack_runtime::{Context, SettingsNamespaceSpec};
use agistack_skills_rules_plugin::{ProjectRulesCatalog, SkillCatalog};
use agistack_storage_sqlite::{SqliteAttachmentStore, SqliteStore};
use agistack_tools_builtin::BuiltinToolsHost;
use agistack_workflows_contracts::{WorkflowDefinition, WorkflowStep};
use agistack_workflows_plugin::WorkflowService;
use async_trait::async_trait;
use base64::Engine;
use phase4_bridge::SqliteStateBridge;
use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct LocalBlobResolver(SqliteAttachmentStore);

impl ImageBlobResolver for LocalBlobResolver {
    fn resolve_image_base64(&self, media_id: &str) -> CoreResult<Option<(String, String)>> {
        let Some((meta, bytes)) = self.0.read_bytes(media_id)? else {
            return Ok(None);
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(Some((meta.mime_type, encoded)))
    }
}

struct RecordingModel {
    seen: Mutex<Vec<Vec<DerivedModelMessage>>>,
    calls: AtomicUsize,
}

impl RecordingModel {
    fn new() -> Self {
        Self {
            seen: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }

    fn captured(&self) -> Vec<Vec<DerivedModelMessage>> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl SurfaceModelPort for RecordingModel {
    async fn generate_step(
        &self,
        _header: &EpochHeader,
        messages: &[DerivedModelMessage],
    ) -> CoreResult<ModelStepOutput> {
        self.seen.lock().unwrap().push(messages.to_vec());
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(ModelStepOutput {
            content: vec![ContentBlock::Text {
                text: format!("ack-{n}"),
            }],
            tool_calls: vec![],
            stream: vec![],
            usage: None,
            stop_reason: Some(StopReason::EndTurn),
            resolved_route: None,
        })
    }
}

/// Spawn a minimal one-shot HTTP server capturing raw request headers+body and replying with `response`.
async fn spawn_capture_server(response: String) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        loop {
            let n = socket.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if expected_total.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&buf[..pos]);
                    let content_len = headers
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    expected_total = Some(pos + 4 + content_len);
                }
            }
            if let Some(total) = expected_total {
                if buf.len() >= total {
                    break;
                }
            }
        }
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.shutdown().await;
        String::from_utf8_lossy(&buf).into_owned()
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn snapshot_21_local_vision_blob_hydration_openai_and_anthropic() {
    let dir = tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("agistack.db")).unwrap();
    let attachments = sqlite.attachments();

    let raw_png = b"\x89PNG\r\n\x1a\nlocal-vision-fixture";
    let expected_b64 = base64::engine::general_purpose::STANDARD.encode(raw_png);
    let saved = attachments
        .save_bytes(
            "s-vision",
            "diagram.png",
            "image/png",
            raw_png,
            1_700_000_000,
        )
        .unwrap();
    let resolver: Arc<dyn ImageBlobResolver> = Arc::new(LocalBlobResolver(attachments));

    let header = EpochHeader {
        provider: "openai".into(),
        model: "gpt-4o".into(),
        reasoning_effort: None,
        max_tokens: Some(512),
        tool_names: vec![],
    };
    let messages = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        content: vec![
            ContentBlock::Text {
                text: "Describe this local diagram".into(),
            },
            ContentBlock::ImageRef {
                media_id: saved.id.clone(),
                mime_type: "image/png".into(),
                offloaded: false,
            },
        ],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }];

    // 1. OpenAI SSE wire test verifying `data:image/png;base64,...`
    let openai_sse = "data: {\"choices\":[{\"delta\":{\"content\":\"diagram ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    let openai_http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        openai_sse.len(),
        openai_sse
    );
    let (openai_base, openai_req) = spawn_capture_server(openai_http).await;
    let openai = OpenAiCompatibleClient::new(
        LlmProviderConfig::openai("sk-test", "gpt-4o")
            .with_base_url(Some(&openai_base))
            .with_allow_loopback(true),
    )
    .unwrap()
    .with_image_resolver(Arc::clone(&resolver));
    let out_oai = openai.generate_step(&header, &messages).await.unwrap();
    assert!(matches!(
        out_oai.content.first(),
        Some(ContentBlock::Text { text }) if text == "diagram ok"
    ));
    let raw_oai_req = openai_req.await.unwrap();
    assert!(
        raw_oai_req.contains(&format!("data:image/png;base64,{expected_b64}")),
        "OpenAI request must contain hydrated local base64 data URI, got: {raw_oai_req}"
    );

    // 2. Anthropic SSE wire test verifying base64 image source block
    let anth_sse = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"claude sees it\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let anth_http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        anth_sse.len(),
        anth_sse
    );
    let (anth_base, anth_req) = spawn_capture_server(anth_http).await;
    let anthropic = AnthropicClient::new(
        LlmProviderConfig::anthropic("ak-test", "claude-sonnet-4-5")
            .with_base_url(Some(&anth_base))
            .with_allow_loopback(true),
    )
    .unwrap()
    .with_image_resolver(resolver);
    let out_anth = anthropic.generate_step(&header, &messages).await.unwrap();
    assert!(matches!(
        out_anth.content.first(),
        Some(ContentBlock::Text { text }) if text == "claude sees it"
    ));
    let raw_anth_req = anth_req.await.unwrap();
    assert!(raw_anth_req.contains("\"type\":\"base64\""));
    assert!(raw_anth_req.contains(&expected_b64));
}

#[tokio::test]
async fn snapshot_22_ollama_and_openai_compatible_custom_base_url_config() {
    let models_body =
        r#"{"object":"list","data":[{"id":"llama3.2:latest"},{"id":"qwen2.5-coder:14b"}]}"#;
    let http_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        models_body.len(),
        models_body
    );

    // 1. Ollama probe (no Authorization header when key is empty)
    let (ollama_base, ollama_cap) = spawn_capture_server(http_resp.clone()).await;
    let ollama_cfg =
        LlmProviderConfig::ollama(Some(&ollama_base), "llama3.2:latest").with_allow_loopback(true);
    let discovered_ollama = probe_provider_models(&ollama_cfg).await.unwrap();
    assert_eq!(
        discovered_ollama,
        vec![
            "llama3.2:latest".to_string(),
            "qwen2.5-coder:14b".to_string()
        ]
    );
    let ollama_raw = ollama_cap.await.unwrap();
    assert!(
        !ollama_raw.to_ascii_lowercase().contains("authorization:"),
        "Ollama with empty key must not send empty Authorization header"
    );

    // 2. OpenAI-compatible custom endpoint with Bearer token
    let (compat_base, compat_cap) = spawn_capture_server(http_resp).await;
    let compat_cfg =
        LlmProviderConfig::openai_compatible(&compat_base, "tok-vllm-42", "qwen2.5-coder:14b")
            .with_allow_loopback(true);
    let discovered_compat = probe_provider_models(&compat_cfg).await.unwrap();
    assert_eq!(discovered_compat.len(), 2);
    let compat_raw = compat_cap.await.unwrap();
    assert!(
        compat_raw.contains("Bearer tok-vllm-42"),
        "OpenAI-compatible probe must send Bearer token"
    );
}

#[tokio::test]
async fn snapshot_23_full_sqlite_restart_durability_plans_todos_deliverables_goals_workflows_settings(
) {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("agistack.db");
    let sid = "sess-durable-restart";

    // Boot 1: write settings, plan, todos, deliverable, goal, workflow + run, then drop everything.
    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let state_store = sqlite.state();
        state_store
            .save_setting(
                "llm",
                &json!({"provider": "ollama", "base_url": "http://127.0.0.1:11434/v1", "model": "llama3.2"}).to_string(),
                1_700_000_001,
            )
            .unwrap();
        state_store
            .save_setting(
                "sandbox",
                &json!({"allow_network": true}).to_string(),
                1_700_000_002,
            )
            .unwrap();

        let svcs = event_bus_helpers::HydratedStateServices::open(Arc::new(SqliteStateBridge(
            state_store,
        )));
        let (plans, todos, deliverables, goals, workflows) = (
            svcs.plans,
            svcs.todos,
            svcs.deliverables,
            svcs.goals,
            svcs.workflows,
        );

        let model = Arc::new(RecordingModel::new());
        let harness = HarnessRuntime::new(
            HarnessConfig {
                use_llm_compaction_summarizer: false,
                ..HarnessConfig::default()
            },
            Arc::new(sqlite.sessions()),
            model,
        )
        .into_arc();

        harness
            .send_message(sid, "boot 1 turn", None)
            .await
            .unwrap();
        plans.set_mode(sid, ExecutionMode::Plan);
        plans.submit_plan(
            sid,
            "Stage 4 Rollout".into(),
            "1. Hydrate blobs\n2. Persist SQLite".into(),
        );
        todos.replace(
            sid,
            vec![
                TodoItem {
                    id: "t1".into(),
                    content: "Write durability tests".into(),
                    status: TodoStatus::Completed,
                },
                TodoItem {
                    id: "t2".into(),
                    content: "Restart host cleanly".into(),
                    status: TodoStatus::InProgress,
                },
            ],
        );
        deliverables
            .add(
                sid,
                "Release Summary".into(),
                "markdown".into(),
                "All 7 tables persisted cleanly.".into(),
                None,
            )
            .unwrap();
        goals.set_goal(
            sid,
            SessionGoal {
                title: "Ship v0.6".into(),
                acceptance_criteria: vec!["Zero state loss across restart".into()],
                updated_at_ms: 1_700_000_005,
            },
        );
        workflows.register(WorkflowDefinition {
            id: "nightly-check".into(),
            name: "Nightly Check".into(),
            description: "Run sanity turn".into(),
            steps: vec![WorkflowStep::AgentPrompt {
                id: "s1".into(),
                prompt: "Verify build health".into(),
                preset_id: None,
            }],
        });
        let run = workflows
            .run("nightly-check", sid, harness.as_ref())
            .await
            .unwrap();
        assert_eq!(run.status, "completed");
    }

    // Boot 2: reopen brand-new SqliteStore & services on the exact same DB file!
    {
        let sqlite = SqliteStore::open(&db_path).unwrap();
        let state_store = sqlite.state();
        let settings = state_store.load_settings().unwrap();
        let llm_row = settings
            .iter()
            .find(|r| r.namespace == "llm")
            .expect("llm setting must survive restart");
        let llm_val: Value = serde_json::from_str(&llm_row.value_json).unwrap();
        assert_eq!(llm_val["provider"], "ollama");
        assert_eq!(llm_val["model"], "llama3.2");
        let sb_row = settings
            .iter()
            .find(|r| r.namespace == "sandbox")
            .expect("sandbox setting must survive restart");
        let sb_val: Value = serde_json::from_str(&sb_row.value_json).unwrap();
        assert_eq!(sb_val["allow_network"], true);

        let svcs = event_bus_helpers::HydratedStateServices::open(Arc::new(SqliteStateBridge(
            state_store,
        )));
        let (plans, todos, deliverables, goals, workflows) = (
            svcs.plans,
            svcs.todos,
            svcs.deliverables,
            svcs.goals,
            svcs.workflows,
        );

        assert_eq!(plans.mode(sid), ExecutionMode::Plan);
        let plan = plans.get_plan(sid).expect("plan must survive restart");
        assert_eq!(plan.title, "Stage 4 Rollout");
        assert_eq!(plan.status, PlanStatus::PendingApproval);

        let todo_list = todos.list(sid);
        assert_eq!(todo_list.len(), 2);
        assert_eq!(todo_list[0].status, TodoStatus::Completed);

        let delivs = deliverables.list(sid);
        assert_eq!(delivs.len(), 1);
        assert_eq!(delivs[0].title, "Release Summary");

        let goal = goals.get_goal(sid).expect("goal must survive restart");
        assert_eq!(goal.title, "Ship v0.6");

        let wfs = workflows.list();
        assert!(wfs.iter().any(|w| w.id == "nightly-check"));
        let runs = workflows.list_runs(10);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].workflow_id, "nightly-check");
    }
}

#[tokio::test]
async fn snapshot_24_agents_md_project_rules_discovery_symlink_dedup_and_kv_stable_prefix() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("repo");
    std::fs::create_dir_all(ws.join(".agistack/rules")).unwrap();
    std::fs::write(
        ws.join("AGENTS.md"),
        "# Workspace Invariants\nZero emojis.\n",
    )
    .unwrap();
    std::fs::write(
        ws.join(".agistack/rules/01-rust.md"),
        "Run clippy with -D warnings.\n",
    )
    .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(ws.join("AGENTS.md"), ws.join("CLAUDE.md")).unwrap();

    let catalog = ProjectRulesCatalog::discover(&ws);
    let listed = catalog.list();
    assert_eq!(
        listed.len(),
        2,
        "CLAUDE.md symlink to AGENTS.md must be deduplicated"
    );

    let sqlite = SqliteStore::open(&dir.path().join("rules.db")).unwrap();
    let model = Arc::new(RecordingModel::new());
    let bus = agistack_runtime::HostEventBus::new();
    let effects = agistack_runtime::EffectStack::new();
    let provider = catalog.clone();
    event_bus_helpers::mount_prompt_provider(
        &bus,
        "workspace",
        move || provider.render_static_section(),
        &effects,
    );
    let harness = HarnessRuntime::new(
        HarnessConfig {
            default_workspace_root: Some(ws.canonicalize().unwrap()),
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::clone(&model) as Arc<dyn SurfaceModelPort>,
    )
    .with_event_bus(bus)
    .into_arc();

    harness
        .send_message("s-rules", "first turn", None)
        .await
        .unwrap();
    let persisted =
        phase4_workspace::system_prefix(&harness.load_session("s-rules").await.unwrap());
    std::fs::write(
        ws.join("AGENTS.md"),
        "# Updated invariants\nRun unit tests.\n",
    )
    .unwrap();
    assert_eq!(catalog.reload(), 2);
    harness
        .send_message("s-rules", "second turn", None)
        .await
        .unwrap();

    phase4_workspace::assert_scoped_rules(
        &model.captured(),
        persisted,
        &harness.load_session("s-rules").await.unwrap(),
    );
}

#[tokio::test]
async fn snapshot_25_session_rename_cascading_delete_and_live_skill_workflow_reload() {
    let dir = tempdir().unwrap();
    let ws = dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();

    let sqlite = SqliteStore::open(&dir.path().join("crud.db")).unwrap();
    let state_store = sqlite.state();
    let skills = SkillCatalog::discover(&ws, None);
    let workflows = WorkflowService::discover(&ws);
    let rules = ProjectRulesCatalog::discover(&ws);
    let svcs = event_bus_helpers::HydratedStateServices::open(Arc::new(SqliteStateBridge(
        state_store.clone(),
    )));
    let bus = agistack_runtime::HostEventBus::new();
    let effects = agistack_runtime::EffectStack::new();
    svcs.subscribe_session_deleted(&bus, &effects);
    let (plans, todos, deliverables, goals) =
        (svcs.plans, svcs.todos, svcs.deliverables, svcs.goals);

    let harness = HarnessRuntime::new(
        HarnessConfig {
            use_llm_compaction_summarizer: false,
            ..HarnessConfig::default()
        },
        Arc::new(sqlite.sessions()),
        Arc::new(RecordingModel::new()),
    )
    .with_event_bus(bus)
    .into_arc();

    // Create and populate session
    harness
        .send_message("sess-alpha", "hello world", None)
        .await
        .unwrap();
    plans.set_mode("sess-alpha", ExecutionMode::Plan);
    todos.replace(
        "sess-alpha",
        vec![TodoItem {
            id: "1".into(),
            content: "Cleanup check".into(),
            status: TodoStatus::Pending,
        }],
    );
    deliverables
        .add(
            "sess-alpha",
            "Draft".into(),
            "markdown".into(),
            "body".into(),
            None,
        )
        .unwrap();
    goals.set_goal(
        "sess-alpha",
        SessionGoal {
            title: "Goal A".into(),
            acceptance_criteria: vec![],
            updated_at_ms: 1_700_000_010,
        },
    );

    // Rename session & confirm header metadata reflects new title
    assert!(harness
        .rename_session("sess-alpha", "Release v0.6 Audit")
        .await
        .unwrap());
    let headers = harness.list_session_headers().await.unwrap();
    let alpha = headers
        .iter()
        .find(|h| h.session_id == "sess-alpha")
        .expect("renamed session header must exist");
    assert_eq!(alpha.title.as_deref(), Some("Release v0.6 Audit"));

    // Write brand-new skill + workflow + project rule AFTER startup and hot-reload!
    std::fs::create_dir_all(ws.join(".agents/skills/hot-skill")).unwrap();
    std::fs::write(
        ws.join(".agents/skills/hot-skill/SKILL.md"),
        "---\nname: hot-skill\ndescription: Hot reloaded skill\n---\nInstructions here.\n",
    )
    .unwrap();
    std::fs::create_dir_all(ws.join(".agents/workflows")).unwrap();
    std::fs::write(
        ws.join(".agents/workflows/hot.yaml"),
        "id: hot-wf\nname: Hot WF\ndescription: Hot workflow\nsteps:\n  - kind: agent_prompt\n    id: p1\n    prompt: hi\n",
    )
    .unwrap();
    std::fs::write(ws.join("AGENTS.md"), "# Hot Rules\nAlways test.\n").unwrap();

    assert_eq!(skills.reload(), 1);
    assert_eq!(workflows.reload(), 1);
    assert_eq!(rules.reload(), 1);

    // Delete session & verify cascading removal via TOPIC_AGENT_SESSION_DELETED across SQLite & services
    assert!(harness.delete_session("sess-alpha").await.unwrap());
    let after_headers = harness.list_session_headers().await.unwrap();
    assert!(!after_headers.iter().any(|h| h.session_id == "sess-alpha"));
    assert!(todos.list("sess-alpha").is_empty());
    assert!(deliverables.list("sess-alpha").is_empty());
    assert!(goals.get_goal("sess-alpha").is_none());
    assert!(state_store.load_plans().unwrap().is_empty());
    assert!(state_store.load_todos().unwrap().is_empty());
    assert!(state_store.load_deliverables().unwrap().is_empty());
    assert!(state_store.load_goals().unwrap().is_empty());
}

#[tokio::test]
async fn snapshot_26_sandbox_allow_network_volatile_propagation_to_builtin_bash() {
    let dir = tempdir().unwrap();
    let runtime = Context::root("local-test");
    let builtin = Arc::new(
        BuiltinToolsHost::new(dir.path(), "default")
            .with_allow_network(Arc::new(AtomicBool::new(false)))
            .with_sandbox_mode(if agistack_tools_builtin::os_confinement_available() {
                agistack_core::SandboxMode::WorkspaceWrite
            } else {
                agistack_core::SandboxMode::DangerFullAccess
            }),
    );
    assert!(!builtin.allow_network());

    let sandbox_cell = runtime.settings().register(
        SettingsNamespaceSpec {
            namespace: "sandbox".into(),
            title: "Sandbox".into(),
            description: "Local sandbox controls".into(),
            json_schema: json!({
                "type": "object",
                "properties": { "allow_network": { "type": "boolean" } }
            }),
            default_value: json!({ "allow_network": false }),
            secret_fields: vec![],
        },
        runtime.effects(),
    );

    let tools_ref = Arc::clone(&builtin);
    sandbox_cell.subscribe(runtime.effects(), move |val| {
        if let Some(allow_net) = val.get("allow_network").and_then(Value::as_bool) {
            tools_ref.set_allow_network(allow_net);
        }
    });

    // Live toggle to true without restart
    runtime
        .settings()
        .update("sandbox", json!({ "allow_network": true }))
        .unwrap();
    assert!(builtin.allow_network());

    // Execute real bash command through BuiltinToolsHost after live propagation
    let output = builtin
        .call("bash", r#"{"command":"printf 'net-toggle-ok'"}"#)
        .await
        .unwrap();
    assert!(output.contains("net-toggle-ok"));

    // Toggle back to false cleanly
    runtime
        .settings()
        .update("sandbox", json!({ "allow_network": false }))
        .unwrap();
    assert!(!builtin.allow_network());

    runtime.dispose().await;
}

#[tokio::test]
async fn snapshot_27_models_dev_catalog_api_key_only_streaming_and_disk_cache() {
    let dir = tempdir().unwrap();

    // 1. Mock Anthropic-compatible SSE inference endpoint (modeling MiniMax `/anthropic/v1` style).
    let anth_sse = "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"models-dev-ready\"}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let anth_http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        anth_sse.len(),
        anth_sse
    );
    let (llm_base, llm_cap) = spawn_capture_server(anth_http).await;

    // 2. Mock models.dev catalog server returning a custom provider pointing to the mock LLM endpoint.
    let catalog_body = json!({
        "providers": {
            "mock-minimax": {
                "id": "mock-minimax",
                "name": "Mock MiniMax",
                "npm": "@ai-sdk/anthropic",
                "api": format!("{llm_base}/anthropic/v1"),
                "env": ["MOCK_MINIMAX_API_KEY"],
                "doc": "https://platform.minimax.io/docs",
                "models": {
                    "minimax-deprecated": {
                        "id": "minimax-deprecated",
                        "name": "MiniMax Old",
                        "status": "deprecated",
                        "tool_call": true,
                        "last_updated": "2026-12-01",
                        "limit": { "context": 200000, "output": 32768 },
                        "modalities": { "input": ["text"], "output": ["text"] }
                    },
                    "MiniMax-M2.5": {
                        "id": "MiniMax-M2.5",
                        "name": "MiniMax M2.5",
                        "canonical_model_id": "minimax/m2.5",
                        "tool_call": true,
                        "reasoning": true,
                        "last_updated": "2026-09-01",
                        "limit": { "context": 204800, "output": 65536 },
                        "modalities": { "input": ["text"], "output": ["text"] }
                    }
                }
            }
        },
        "models": {}
    })
    .to_string();
    let catalog_http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        catalog_body.len(),
        catalog_body
    );
    let (catalog_base, catalog_cap) = spawn_capture_server(catalog_http).await;

    let cache_path = dir.path().join("models_dev_catalog.json");
    let registry = ModelsDevRegistry::new(Some(cache_path.clone()), Some(catalog_base))
        .with_allow_loopback(true);
    let sync = registry.refresh().await.unwrap();
    assert_eq!(sync.source, "live");
    assert_eq!(sync.provider_count, 1);
    let raw_catalog_req = catalog_cap.await.unwrap();
    assert!(raw_catalog_req.contains("/catalog.json?type=all"));

    // 3. Configure strictly with API key only — endpoint, wire protocol, and non-deprecated default model auto-resolve.
    let resolved = registry
        .resolve_provider_config("mock-minimax", None, None, "mm-live-secret")
        .unwrap();
    assert_eq!(resolved.model_id, "MiniMax-M2.5");
    assert!(resolved.config.base_url.ends_with("/anthropic/v1"));

    let port = build_surface_model(resolved.config.with_allow_loopback(true)).unwrap();
    let header = EpochHeader {
        provider: resolved.provider_id,
        model: resolved.model_id,
        reasoning_effort: None,
        max_tokens: Some(128),
        tool_names: vec![],
    };
    let messages = vec![DerivedModelMessage {
        seq: 1,
        role: DerivedRole::User,
        content: vec![ContentBlock::Text {
            text: "ping".into(),
        }],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }];
    let out = port.generate_step(&header, &messages).await.unwrap();
    assert!(matches!(
        out.content.first(),
        Some(ContentBlock::Text { text }) if text == "models-dev-ready"
    ));

    // Verify `/anthropic/v1` did not double-append `/v1` and carried the API key.
    let raw_llm_req = llm_cap.await.unwrap();
    assert!(
        raw_llm_req.contains("POST /anthropic/v1/messages "),
        "unexpected Anthropic request line: {raw_llm_req}"
    );
    assert!(raw_llm_req.contains("x-api-key: mm-live-secret"));

    // Verify disk cache survives registry restart.
    let reloaded = ModelsDevRegistry::new(Some(cache_path), None);
    assert_eq!(reloaded.status().source, "cache");
    assert!(reloaded.snapshot().provider("mock-minimax").is_some());
}
