//! `agistack-host`: the single unified AGI Stack Rust backend binary powering
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

mod capabilities;
mod cli;
mod mock_model;
mod wiring;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use agistack_api::state::HostControlPort;
use agistack_api::{build_router, ApiState};
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{GraphStore, MemoryRepository, ToolHost};
use agistack_harness::acp::run_acp_stdio;
use agistack_harness::{
    HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog, ProjectRulesCatalog,
    ScheduleService, SkillCatalog, TerminalManager, WorkflowService, WorkspaceChangesService,
    WorktreeService,
};
use agistack_llm::ImageBlobResolver;
use agistack_mcp::McpManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    Context, ModelSeam, PtcSeam, ScheduleSeam, SessionSeam, SettingsNamespaceSpec, SpillSeam,
    ToolsSeam,
};
use agistack_storage_pg::PgStore;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{
    BuiltinToolsHost, SandboxBackendMode, CONCURRENCY_SAFE_BUILTIN_TOOLS,
    DEFAULT_DOCKER_SANDBOX_IMAGE,
};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::capabilities::{HostCapabilitiesController, HostCapabilitiesInit};
use crate::cli::{HostCli, HostProfile};
use crate::wiring::{
    build_local_embedder, build_model_from_settings, load_runtime_profile, maybe_connect_neo4j,
    resolve_initial_model, SqliteAttachmentAdapter, SqliteAuditAdapter, SqliteScheduleAdapter,
    SqliteStateAdapter,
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
    let state_store = sqlite.state();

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

    // Open local encrypted ApplicationCredentialVault (zero OS keychain deps) so
    // saved provider API keys persist safely across restarts in both Desktop and local dev.
    let vault = ApplicationCredentialVault::open(&cli.data_dir)
        .ok()
        .map(Arc::new);

    let local_attachments = Arc::new(SqliteAttachmentAdapter(sqlite.attachments()));
    let image_resolver: Arc<dyn ImageBlobResolver> = Arc::clone(&local_attachments) as _;

    // Load previously saved runtime settings from SQLite (zero restart loss).
    let saved_settings: BTreeMap<String, Value> = state_store
        .load_settings()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|row| {
            serde_json::from_str::<Value>(&row.value_json)
                .ok()
                .map(|v| (row.namespace, v))
        })
        .collect();

    let saved_llm = saved_settings.get("llm");
    let saved_base_url = saved_llm
        .and_then(|v| v.get("base_url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let (provider_name, model_name, model_port, enable_llm_intel) = if let Some(llm_val) = saved_llm
    {
        let prov = llm_val
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("local");
        let mdl = llm_val.get("model").and_then(Value::as_str).unwrap_or("");
        build_model_from_settings(
            prov,
            mdl,
            Some(&saved_base_url),
            None,
            vault.as_deref(),
            Some(Arc::clone(&image_resolver)),
            None,
        )
        .unwrap_or_else(|_| {
            resolve_initial_model(vault.as_deref(), Some(Arc::clone(&image_resolver)))
        })
    } else {
        resolve_initial_model(vault.as_deref(), Some(Arc::clone(&image_resolver)))
    };

    let initial_allow_network = saved_settings
        .get("sandbox")
        .and_then(|v| v.get("allow_network"))
        .and_then(Value::as_bool)
        .unwrap_or(profile_cfg.sandbox.allow_network);
    let initial_timeout_ms = saved_settings
        .get("sandbox")
        .and_then(|v| v.get("timeout_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(profile_cfg.sandbox.timeout_ms);
    let initial_sandbox_backend = saved_settings
        .get("sandbox")
        .and_then(|v| v.get("backend"))
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_string();
    let initial_docker_image = saved_settings
        .get("sandbox")
        .and_then(|v| v.get("docker_image"))
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_DOCKER_SANDBOX_IMAGE)
        .to_string();
    let initial_perm_preset = saved_settings
        .get("permissions")
        .and_then(|v| v.get("preset"))
        .and_then(Value::as_str)
        .and_then(PermissionPreset::parse)
        .unwrap_or(PermissionPreset::FullAccess);

    let initial_extensions = saved_settings
        .get("extensions")
        .cloned()
        .unwrap_or_else(|| {
            json!({
                "lsp_auto_detect": true,
                "browser_enabled": false,
                "browser_bridge_url": "ws://127.0.0.1:9229/api/v1/browser-bridge/ws",
                "cua_enabled": false,
                "cua_helper_bin": ""
            })
        });
    let initial_recent_workspaces: Vec<String> = saved_settings
        .get("workspaces")
        .and_then(|v| v.get("recent"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // Register live Volatile<T> runtime settings exposed to Web/Desktop UI.
    let llm_cell = runtime.register_settings(SettingsNamespaceSpec {
        namespace: "llm".into(),
        title: "LLM Provider".into(),
        description: "Active model provider (cloud, local Ollama, or custom OpenAI-compatible gateway), base URL, model ID, and encrypted API key (live hot-reload).".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "provider": { "type": "string", "enum": ["openai", "anthropic", "deepseek", "gemini", "ollama", "openai_compatible", "auto", "local"] },
                "base_url": { "type": "string" },
                "model": { "type": "string" },
                "api_key": { "type": "string" }
            }
        }),
        default_value: json!({
            "provider": provider_name,
            "base_url": saved_base_url,
            "model": model_name,
            "api_key": ""
        }),
        secret_fields: vec!["api_key".into()],
    });
    let sandbox_cell = runtime.register_settings(SettingsNamespaceSpec {
        namespace: "sandbox".into(),
        title: "Sandbox Policy".into(),
        description: "Execution sandbox backend (local OS confinement or hardened Docker), network access, Docker image, and live tool timeout budget.".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "backend": { "type": "string", "enum": ["local", "docker"] },
                "docker_image": { "type": "string" },
                "allow_network": { "type": "boolean" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 300000 }
            }
        }),
        default_value: json!({
            "backend": initial_sandbox_backend,
            "docker_image": initial_docker_image,
            "allow_network": initial_allow_network,
            "timeout_ms": initial_timeout_ms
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
            "preset": initial_perm_preset.as_str()
        }),
        secret_fields: vec![],
    });
    let extensions_cell = runtime.register_settings(SettingsNamespaceSpec {
        namespace: "extensions".into(),
        title: "Capabilities & Extensions".into(),
        description: "On-demand LSP auto-detection, Browser Bridge adapter, and Desktop CUA helper (default OFF to keep idle RSS low).".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "lsp_auto_detect": { "type": "boolean" },
                "browser_enabled": { "type": "boolean" },
                "browser_bridge_url": { "type": "string" },
                "cua_enabled": { "type": "boolean" },
                "cua_helper_bin": { "type": "string" }
            }
        }),
        default_value: initial_extensions.clone(),
        secret_fields: vec![],
    });

    let vector_index = Arc::new(sqlite.vectors());
    let embedder = build_local_embedder();
    let builtin_tools = Arc::new(
        BuiltinToolsHost::new(&cli.workspace, "default")
            .with_memory_repo(Arc::clone(&memories))
            .with_graph_store(Arc::clone(&graph))
            .with_vector_index(vector_index)
            .with_embedder(embedder),
    );
    builtin_tools.set_allow_network(initial_allow_network);
    builtin_tools.set_sandbox_backend(
        SandboxBackendMode::parse(&initial_sandbox_backend).unwrap_or(SandboxBackendMode::Local),
    );
    builtin_tools.set_docker_image(&initial_docker_image);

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
        default_permission_preset: initial_perm_preset,
        default_tool_timeout_ms: initial_timeout_ms,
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
    let project_rules = ProjectRulesCatalog::discover(&cli.workspace);

    let workspace_changes = WorkspaceChangesService::new(&cli.workspace);
    let worktrees = WorktreeService::new(&cli.workspace);
    let terminals = TerminalManager::new(&cli.workspace);

    let mut builder = HarnessRuntime::new(cfg, Arc::clone(&sessions), Arc::clone(&model_port))
        .with_spill(spills)
        .with_schedules(schedules)
        .with_skills(skills)
        .with_attachments(local_attachments)
        .with_workflows(workflows)
        .with_project_rules(project_rules)
        .with_state_persistence(Arc::new(SqliteStateAdapter(state_store.clone())))?
        .with_audit_persistence(Arc::new(SqliteAuditAdapter(state_store.clone())))?
        .with_tool_provider(Arc::clone(&builtin_tools) as Arc<dyn ToolHost>)
        .with_tool_provider(Arc::clone(&mcp_manager) as Arc<dyn ToolHost>)
        .with_pipeline(Arc::new(pipeline))
        .with_presets(presets);

    if profile_cfg.harness.ptc_enabled {
        builder = builder.with_ptc(ptc_runtime);
    }

    let harness = builder.into_arc();
    if provider_name == "auto" {
        if let Ok((p, m, port, intel)) = build_model_from_settings(
            "auto",
            &model_name,
            Some(&saved_base_url),
            None,
            vault.as_deref(),
            Some(Arc::clone(&image_resolver)),
            Some(harness.audit().clone()),
        ) {
            harness.rebind_model(p, m, port, intel);
        }
    } else if enable_llm_intel {
        harness.rebind_model(provider_name, model_name, model_port, true);
    }

    let lsp_auto_init = initial_extensions
        .get("lsp_auto_detect")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let capabilities = Arc::new(HostCapabilitiesController::new(HostCapabilitiesInit {
        harness: Arc::clone(&harness),
        builtin_tools: Arc::clone(&builtin_tools),
        workspace_changes: workspace_changes.clone(),
        worktrees: worktrees.clone(),
        terminals: terminals.clone(),
        state_store: state_store.clone(),
        initial_recent: initial_recent_workspaces,
        lsp_auto_detect: lsp_auto_init,
        vector_index_enabled: true,
    }));
    capabilities.apply_extensions(&initial_extensions).await;

    // Bind live Volatile<T> Settings callbacks to HarnessRuntime + SQLite durability (zero restart!).
    {
        let h = Arc::clone(&harness);
        let v = vault.clone();
        let st = state_store.clone();
        let resolver = Arc::clone(&image_resolver);
        llm_cell.subscribe(runtime.effects(), move |val| {
            let provider = val
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("local");
            let base_url = val.get("base_url").and_then(Value::as_str);
            let model = val.get("model").and_then(Value::as_str).unwrap_or("");
            let api_key = val.get("api_key").and_then(Value::as_str);
            match build_model_from_settings(
                provider,
                model,
                base_url,
                api_key,
                v.as_deref(),
                Some(Arc::clone(&resolver)),
                Some(h.audit().clone()),
            ) {
                Ok((p, m, port, intel)) => {
                    h.rebind_model(p.clone(), m.clone(), port, intel);
                    let sanitized = json!({
                        "provider": p,
                        "base_url": base_url.unwrap_or(""),
                        "model": m,
                    });
                    let _ = st.save_setting(
                        "llm",
                        &sanitized.to_string(),
                        chrono::Utc::now().timestamp_millis(),
                    );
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
        let bt = Arc::clone(&builtin_tools);
        let st = state_store.clone();
        sandbox_cell.subscribe(runtime.effects(), move |val| {
            if let Some(ms) = val.get("timeout_ms").and_then(Value::as_u64) {
                h.set_tool_timeout_ms(ms);
            }
            if let Some(allow_net) = val.get("allow_network").and_then(Value::as_bool) {
                bt.set_allow_network(allow_net);
            }
            if let Some(backend) = val.get("backend").and_then(Value::as_str) {
                if let Some(mode) = SandboxBackendMode::parse(backend) {
                    bt.set_sandbox_backend(mode);
                }
            }
            if let Some(image) = val.get("docker_image").and_then(Value::as_str) {
                bt.set_docker_image(image);
            }
            let _ = st.save_setting(
                "sandbox",
                &val.to_string(),
                chrono::Utc::now().timestamp_millis(),
            );
        });
    }
    {
        let h = Arc::clone(&harness);
        let st = state_store.clone();
        permissions_cell.subscribe(runtime.effects(), move |val| {
            if let Some(raw) = val.get("preset").and_then(Value::as_str) {
                if let Some(parsed) = PermissionPreset::parse(raw) {
                    h.set_permission_preset(parsed);
                }
            }
            let _ = st.save_setting(
                "permissions",
                &val.to_string(),
                chrono::Utc::now().timestamp_millis(),
            );
        });
    }
    {
        let ctrl = Arc::clone(&capabilities);
        let st = state_store.clone();
        extensions_cell.subscribe(runtime.effects(), move |val| {
            let val_owned = val.clone();
            let _ = st.save_setting(
                "extensions",
                &val_owned.to_string(),
                chrono::Utc::now().timestamp_millis(),
            );
            let ctrl_bg = Arc::clone(&ctrl);
            tokio::spawn(async move {
                ctrl_bg.apply_extensions(&val_owned).await;
            });
        });
    }

    match cli.profile {
        HostProfile::Headless => run_headless(&cli, &harness).await?,
        HostProfile::Acp => run_acp_stdio(&harness).await?,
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
                    .with_workspace_changes(workspace_changes)
                    .with_worktrees(worktrees)
                    .with_terminals(terminals)
                    .with_host_control(Arc::clone(&capabilities) as Arc<dyn HostControlPort>);
            if let Some(v) = vault.clone() {
                state = state.with_vault(v);
            }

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
