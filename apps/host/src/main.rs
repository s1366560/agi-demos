//! `agistack-host`: the single unified AGI Stack Rust backend binary powering
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

mod cli;
mod mock_model;
mod wiring;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agistack_api::{build_router, ApiState};
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{GraphStore, MemoryRepository, ToolHost};
use agistack_harness::{
    HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog, ScheduleService, SkillCatalog,
    TerminalManager, WorkflowService, WorkspaceChangesService, WorktreeService,
};
use agistack_mcp::McpManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    Context, ModelSeam, PtcSeam, ScheduleSeam, SessionSeam, SettingsNamespaceSpec, SpillSeam,
    ToolsSeam,
};
use agistack_storage_pg::PgStore;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{BuiltinToolsHost, CONCURRENCY_SAFE_BUILTIN_TOOLS};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::{HostCli, HostProfile};
use crate::wiring::{
    build_model_from_settings, load_runtime_profile, maybe_connect_lsp, maybe_connect_neo4j,
    resolve_initial_model, SqliteAttachmentAdapter, SqliteScheduleAdapter,
};

type StorageBundle = (
    Arc<dyn SessionPersistencePort>,
    Arc<dyn MemoryRepository>,
    Arc<dyn GraphStore>,
    Arc<dyn SpillStorePort>,
);

const BUILTIN_PRESETS_YAML: &str = include_str!("../../../profiles/presets/builtins.yaml");

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "agistack=info,warn".to_string()),
        )
        .with_writer(std::io::stderr)
        .init();

    let cli = HostCli::from_env_and_args();
    let profile_cfg = load_runtime_profile(cli.profile);
    let runtime = Context::root(cli.profile.as_str());

    // Assemble profile-appropriate storage (Cloud PG/Neo4j or single-file SQLite).
    let sqlite_path = cli.data_dir.join("agistack.db");
    let sqlite = SqliteStore::open(&sqlite_path)?;

    let graph_store: Arc<dyn GraphStore> = if cli.profile == HostProfile::Cloud {
        maybe_connect_neo4j()
            .await
            .unwrap_or_else(|| Arc::new(sqlite.graph()))
    } else {
        Arc::new(sqlite.graph())
    };

    let (sessions, memories, graph, spills): StorageBundle = if cli.profile == HostProfile::Cloud {
        if let Ok(db_url) = std::env::var("DATABASE_URL") {
            let pg = PgStore::connect(&db_url, 16).await?;
            pg.migrate().await?;
            (
                Arc::new(pg.sessions("default", "default")),
                Arc::new(pg.memories("default")),
                graph_store,
                Arc::new(sqlite.spills()),
            )
        } else {
            (
                Arc::new(sqlite.sessions()),
                Arc::new(sqlite.memories()),
                graph_store,
                Arc::new(sqlite.spills()),
            )
        }
    } else {
        (
            Arc::new(sqlite.sessions()),
            Arc::new(sqlite.memories()),
            graph_store,
            Arc::new(sqlite.spills()),
        )
    };

    // Desktop profile opens the encrypted ApplicationCredentialVault (zero OS keychain deps).
    let vault = if cli.profile == HostProfile::Desktop {
        Some(Arc::new(ApplicationCredentialVault::open(&cli.data_dir)?))
    } else {
        None
    };

    let (provider_name, model_name, model_port, enable_llm_intel) =
        resolve_initial_model(vault.as_deref());

    // Register live Volatile<T> runtime settings exposed to Web/Desktop UI.
    let llm_cell = runtime.register_settings(SettingsNamespaceSpec {
        namespace: "llm".into(),
        title: "LLM Provider".into(),
        description: "Active model provider, model ID, and encrypted API key (live hot-reload).".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "provider": { "type": "string", "enum": ["openai", "anthropic", "deepseek", "gemini", "auto", "local"] },
                "model": { "type": "string" },
                "api_key": { "type": "string" }
            }
        }),
        default_value: json!({
            "provider": provider_name,
            "model": model_name,
            "api_key": ""
        }),
        secret_fields: vec!["api_key".into()],
    });
    let sandbox_cell = runtime.register_settings(SettingsNamespaceSpec {
        namespace: "sandbox".into(),
        title: "Sandbox Policy".into(),
        description: "Local OS confinement and live tool execution timeout budget.".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "allow_network": { "type": "boolean" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000 }
            }
        }),
        default_value: json!({
            "allow_network": profile_cfg.sandbox.allow_network,
            "timeout_ms": profile_cfg.sandbox.timeout_ms
        }),
        secret_fields: vec![],
    });
    let permissions_cell = runtime.register_settings(SettingsNamespaceSpec {
        namespace: "permissions".into(),
        title: "Tool Permissions".into(),
        description: "Live tool execution approval mode (read_only, workspace_write, full_access).".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "preset": { "type": "string", "enum": ["read_only", "workspace_write", "full_access"] }
            }
        }),
        default_value: json!({
            "preset": PermissionPreset::FullAccess.as_str()
        }),
        secret_fields: vec![],
    });

    let builtin_tools = Arc::new(
        BuiltinToolsHost::new(&cli.workspace, "default")
            .with_memory_repo(Arc::clone(&memories))
            .with_graph_store(Arc::clone(&graph)),
    );
    let mcp_manager =
        Arc::new(McpManager::new().with_config_file(cli.data_dir.join("mcp_servers.json")));
    for cfg in mcp_manager.read_persisted_configs() {
        if cfg.enabled {
            if let Err(err) = mcp_manager.connect_server(cfg.clone()).await {
                tracing::warn!(server = %cfg.name, error = %err, "failed to reconnect persisted MCP server");
            }
        }
    }

    let ptc_runtime = Arc::new(WasmtimePtcRuntime::new());
    let schedules =
        ScheduleService::with_persistence(Arc::new(SqliteScheduleAdapter(sqlite.schedules())))?;

    // Mount real Capability Seams into the Cordis-inspired Context.
    runtime.provide::<SessionSeam>(Arc::clone(&sessions))?;
    runtime.provide::<ModelSeam>(Arc::clone(&model_port))?;
    runtime.provide::<ToolsSeam>(Arc::clone(&builtin_tools) as Arc<dyn ToolHost>)?;
    runtime.provide::<SpillSeam>(Arc::clone(&spills))?;
    runtime.provide::<PtcSeam>(
        Arc::clone(&ptc_runtime) as Arc<dyn agistack_core::agent::ptc::PtcRuntimePort>
    )?;
    runtime.provide::<ScheduleSeam>(Arc::new(schedules.clone()))?;

    let presets = Arc::new(
        PresetCatalog::from_yaml_str(BUILTIN_PRESETS_YAML)
            .unwrap_or_else(|_| PresetCatalog::builtin_default()),
    );

    let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipeline.add_presenter(BuiltinToolsHost::presenter());

    let mut safe_tools: Vec<String> = CONCURRENCY_SAFE_BUILTIN_TOOLS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    safe_tools.extend([
        "team_task_list".into(),
        "lsp".into(),
        "todo_read".into(),
        "load_skill".into(),
        "read_skill_resource".into(),
        "session_search".into(),
    ]);

    let cfg = HarnessConfig {
        default_provider: provider_name.clone(),
        default_model: model_name.clone(),
        default_preset_id: profile_cfg.harness.default_preset.clone(),
        default_permission_preset: PermissionPreset::FullAccess,
        default_tool_timeout_ms: profile_cfg.sandbox.timeout_ms,
        max_steps_per_turn: profile_cfg.harness.max_steps_per_turn,
        max_parallel_tool_calls: profile_cfg.harness.max_parallel_tool_calls,
        compaction: profile_cfg.harness.compaction.to_policy(),
        concurrency_safe_tools: safe_tools,
        use_llm_compaction_summarizer: enable_llm_intel,
    };

    let user_skills_dir = std::env::var("HOME")
        .ok()
        .map(|h| std::path::PathBuf::from(h).join(".agistack").join("skills"));
    let skills = SkillCatalog::discover(&cli.workspace, user_skills_dir.as_deref());
    let workflows = WorkflowService::discover(&cli.workspace);
    let local_attachments = Arc::new(SqliteAttachmentAdapter(sqlite.attachments()));

    let mut builder = HarnessRuntime::new(cfg, Arc::clone(&sessions), Arc::clone(&model_port))
        .with_spill(spills)
        .with_schedules(schedules)
        .with_skills(skills)
        .with_attachments(local_attachments)
        .with_workflows(workflows)
        .with_tool_provider(builtin_tools)
        .with_tool_provider(Arc::clone(&mcp_manager) as Arc<dyn ToolHost>)
        .with_pipeline(Arc::new(pipeline))
        .with_presets(presets);

    if profile_cfg.harness.ptc_enabled {
        builder = builder.with_ptc(ptc_runtime);
    }
    if let Some(lsp_host) = maybe_connect_lsp(&cli.workspace) {
        builder = builder.with_tool_provider(lsp_host);
    }

    let harness = builder.into_arc();
    if enable_llm_intel {
        harness.rebind_model(provider_name, model_name, model_port, true);
    }

    // Bind live Volatile<T> Settings callbacks to HarnessRuntime (zero restart!).
    {
        let h = Arc::clone(&harness);
        let v = vault.clone();
        llm_cell.subscribe(runtime.effects(), move |val| {
            let provider = val
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("local");
            let model = val.get("model").and_then(Value::as_str).unwrap_or("");
            let api_key = val.get("api_key").and_then(Value::as_str);
            match build_model_from_settings(provider, model, api_key, v.as_deref()) {
                Ok((p, m, port, intel)) => {
                    h.rebind_model(p.clone(), m.clone(), port, intel);
                    tracing::info!(provider = %p, model = %m, llm_supervisor = intel, "live LLM provider hot-reloaded");
                }
                Err(err) => {
                    tracing::warn!(provider = %provider, error = %err, "live LLM hot-reload skipped");
                }
            }
        });
    }
    {
        let h = Arc::clone(&harness);
        sandbox_cell.subscribe(runtime.effects(), move |val| {
            if let Some(ms) = val.get("timeout_ms").and_then(Value::as_u64) {
                h.set_tool_timeout_ms(ms);
            }
        });
    }
    {
        let h = Arc::clone(&harness);
        permissions_cell.subscribe(runtime.effects(), move |val| {
            if let Some(raw) = val.get("preset").and_then(Value::as_str) {
                if let Some(parsed) = PermissionPreset::parse(raw) {
                    h.set_permission_preset(parsed);
                }
            }
        });
    }

    match cli.profile {
        HostProfile::Headless => run_headless(&cli, &harness).await?,
        HostProfile::Acp => run_acp(&harness).await?,
        HostProfile::Desktop | HostProfile::Cloud => {
            let _scheduler_handle = harness.start_scheduler_loop(Duration::from_secs(1));

            let bind_addr: SocketAddr = cli
                .bind
                .as_deref()
                .unwrap_or(&profile_cfg.host.bind)
                .parse()?;

            let mut state =
                ApiState::new(cli.profile.as_str(), runtime.clone(), Arc::clone(&harness))
                    .with_memories(memories)
                    .with_graph(graph)
                    .with_mcp(mcp_manager)
                    .with_workspace_changes(WorkspaceChangesService::new(&cli.workspace))
                    .with_worktrees(WorktreeService::new(&cli.workspace))
                    .with_terminals(TerminalManager::new(&cli.workspace));

            if let Ok(secret) = std::env::var("AGISTACK_IPC_SECRET") {
                if !secret.is_empty() {
                    state = state.with_ipc_secret(secret);
                }
            }
            if cli.profile == HostProfile::Cloud
                && std::env::var("AGISTACK_REQUIRE_AUTH")
                    .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            {
                state = state.with_require_auth(true);
            }
            if let Ok(jwt_secret) = std::env::var("SECRET_KEY") {
                if !jwt_secret.is_empty() {
                    state = state.with_jwt_secret(jwt_secret.into_bytes());
                }
            }

            let static_web = cli.web_dist.or_else(|| {
                let candidate = Path::new("apps/web/dist");
                candidate.exists().then(|| candidate.to_path_buf())
            });

            let app = build_router(state, static_web);
            let listener = tokio::net::TcpListener::bind(bind_addr).await?;
            let actual_addr = listener.local_addr()?;

            // Structured handshake line consumed by apps/desktop Electron shell.
            println!(
                "{}",
                json!({
                    "ready": true,
                    "profile": cli.profile.as_str(),
                    "port": actual_addr.port(),
                    "url": format!("http://{}", actual_addr),
                })
            );

            axum::serve(listener, app).await?;
        }
    }

    runtime.dispose().await;
    Ok(())
}

async fn run_headless(
    cli: &HostCli,
    harness: &Arc<HarnessRuntime>,
) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(prompt) = &cli.prompt {
        let res = harness
            .send_message(&cli.session_id, prompt, cli.preset.as_deref())
            .await?;
        println!(
            "{}",
            json!({
                "session_id": cli.session_id,
                "turn": res.turn,
                "steps_executed": res.steps_executed,
                "reason": format!("{:?}", res.reason).to_lowercase(),
                "final_text": res.final_text,
            })
        );
        return Ok(());
    }

    // Interactive JSON/line headless REPL.
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "/exit" {
            break;
        }
        let res = harness
            .send_message(&cli.session_id, trimmed, cli.preset.as_deref())
            .await?;
        if let Some(text) = res.final_text {
            println!("{text}");
        }
    }
    Ok(())
}

/// Minimal Agent Client Protocol (ACP) JSON-RPC stdio host mode.
async fn run_acp(harness: &Arc<HarnessRuntime>) -> Result<(), Box<dyn std::error::Error>> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(id) = req.get("id").cloned() else {
            continue;
        };
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "1",
                    "agentInfo": { "name": "agistack-host", "version": env!("CARGO_PKG_VERSION") }
                }
            }),
            "session/prompt" => {
                let sid = params
                    .get("session_id")
                    .and_then(Value::as_str)
                    .unwrap_or("acp-default");
                let text = params.get("prompt").and_then(Value::as_str).unwrap_or("");
                match harness.send_message(sid, text, None).await {
                    Ok(res) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "turn": res.turn,
                            "steps_executed": res.steps_executed,
                            "text": res.final_text,
                        }
                    }),
                    Err(err) => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32000, "message": err.to_string() }
                    }),
                }
            }
            other => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unknown ACP method: {other}") }
            }),
        };
        let out = serde_json::to_string(&resp)?;
        stdout.write_all(out.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
    }
    Ok(())
}
