//! `agistack-host`: the single unified AGI Stack Rust backend binary powering
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.

mod cli;
mod mock_model;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_core::agent::loop_driver::SurfaceModelPort;
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{GraphStore, MemoryRepository};
use agistack_harness::{HarnessConfig, HarnessRuntime, PresetCatalog};
use agistack_llm::{build_surface_model, LlmProviderConfig};
use agistack_mcp::McpManager;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{
    Context, ModelSeam, PtcSeam, SessionSeam, SettingsNamespaceSpec, SpillSeam, ToolsSeam,
};
use agistack_storage_pg::PgStore;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{BuiltinToolsHost, CONCURRENCY_SAFE_BUILTIN_TOOLS};
use agistack_vault_auth::ApplicationCredentialVault;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::cli::{HostCli, HostProfile};
use crate::mock_model::LocalEchoModel;

type StorageBundle = (
    Arc<dyn SessionPersistencePort>,
    Arc<dyn MemoryRepository>,
    Arc<dyn GraphStore>,
    Arc<dyn SpillStorePort>,
);

type ModelSelection = (String, String, Arc<dyn SurfaceModelPort>);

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
    let runtime = Context::root(cli.profile.as_str());

    // Register live Volatile<T> runtime settings exposed to Web/Desktop UI.
    runtime.register_settings(SettingsNamespaceSpec {
        namespace: "llm".into(),
        title: "LLM Provider".into(),
        description: "Active model provider, base URL, and streaming defaults.".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "provider": { "type": "string", "enum": ["openai", "anthropic", "deepseek", "gemini", "local"] },
                "model": { "type": "string" },
                "api_key": { "type": "string" }
            }
        }),
        default_value: json!({
            "provider": std::env::var("LLM_PROVIDER").unwrap_or_else(|_| "local".into()),
            "model": std::env::var("LLM_MODEL").unwrap_or_else(|_| "gpt-4o".into()),
            "api_key": ""
        }),
        secret_fields: vec!["api_key".into()],
    });
    runtime.register_settings(SettingsNamespaceSpec {
        namespace: "sandbox".into(),
        title: "Sandbox Policy".into(),
        description: "Local OS confinement and execution timeout limits.".into(),
        json_schema: json!({
            "type": "object",
            "properties": {
                "allow_network": { "type": "boolean" },
                "timeout_ms": { "type": "integer", "minimum": 1000, "maximum": 120000 }
            }
        }),
        default_value: json!({
            "allow_network": false,
            "timeout_ms": 30000
        }),
        secret_fields: vec![],
    });

    // Assemble profile-appropriate storage (Cloud PG or single-file Desktop/Headless SQLite).
    let sqlite_path = cli.data_dir.join("agistack.db");
    let sqlite = SqliteStore::open(&sqlite_path)?;

    let (sessions, memories, graph, spills): StorageBundle = if cli.profile == HostProfile::Cloud {
        if let Ok(db_url) = std::env::var("DATABASE_URL") {
            let pg = PgStore::connect(&db_url, 16).await?;
            pg.migrate().await?;
            (
                Arc::new(pg.sessions("default", "default")),
                Arc::new(pg.memories("default")),
                Arc::new(sqlite.graph()),
                Arc::new(sqlite.spills()),
            )
        } else {
            (
                Arc::new(sqlite.sessions()),
                Arc::new(sqlite.memories()),
                Arc::new(sqlite.graph()),
                Arc::new(sqlite.spills()),
            )
        }
    } else {
        (
            Arc::new(sqlite.sessions()),
            Arc::new(sqlite.memories()),
            Arc::new(sqlite.graph()),
            Arc::new(sqlite.spills()),
        )
    };

    // Desktop profile opens the encrypted ApplicationCredentialVault (zero OS keychain deps).
    let vault = if cli.profile == HostProfile::Desktop {
        Some(ApplicationCredentialVault::open(&cli.data_dir)?)
    } else {
        None
    };

    let (provider_name, model_name, model_port) = resolve_model_port(vault.as_ref())?;
    let builtin_tools = Arc::new(
        BuiltinToolsHost::new(&cli.workspace, "default")
            .with_memory_repo(Arc::clone(&memories))
            .with_graph_store(Arc::clone(&graph)),
    );
    let mcp_manager = Arc::new(McpManager::new());
    let ptc_runtime = Arc::new(WasmtimePtcRuntime::new());

    // Mount real Capability Seams into the Cordis-inspired Context.
    runtime.provide::<SessionSeam>(Arc::clone(&sessions))?;
    runtime.provide::<ModelSeam>(Arc::clone(&model_port))?;
    runtime.provide::<ToolsSeam>(
        Arc::clone(&builtin_tools) as Arc<dyn agistack_core::ports::ToolHost>
    )?;
    runtime.provide::<SpillSeam>(Arc::clone(&spills))?;
    runtime.provide::<PtcSeam>(
        Arc::clone(&ptc_runtime) as Arc<dyn agistack_core::agent::ptc::PtcRuntimePort>
    )?;

    let presets = Arc::new(
        PresetCatalog::from_yaml_str(BUILTIN_PRESETS_YAML)
            .unwrap_or_else(|_| PresetCatalog::builtin_default()),
    );

    let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipeline.add_presenter(BuiltinToolsHost::presenter());

    let cfg = HarnessConfig {
        default_provider: provider_name,
        default_model: model_name,
        concurrency_safe_tools: CONCURRENCY_SAFE_BUILTIN_TOOLS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        use_llm_compaction_summarizer: false,
        ..HarnessConfig::default()
    };

    let harness = Arc::new(
        HarnessRuntime::new(cfg, Arc::clone(&sessions), model_port)
            .with_spill(spills)
            .with_ptc(ptc_runtime)
            .with_tool_provider(builtin_tools)
            .with_tool_provider(Arc::clone(&mcp_manager) as Arc<dyn agistack_core::ports::ToolHost>)
            .with_pipeline(Arc::new(pipeline))
            .with_presets(presets),
    );

    match cli.profile {
        HostProfile::Headless => run_headless(&cli, &harness).await?,
        HostProfile::Acp => run_acp(&harness).await?,
        HostProfile::Desktop | HostProfile::Cloud => {
            let default_bind = match cli.profile {
                HostProfile::Desktop => "127.0.0.1:0",
                _ => "0.0.0.0:8000",
            };
            let bind_addr: SocketAddr = cli.bind.as_deref().unwrap_or(default_bind).parse()?;

            let mut state =
                ApiState::new(cli.profile.as_str(), runtime.clone(), Arc::clone(&harness))
                    .with_memories(memories)
                    .with_graph(graph)
                    .with_mcp(mcp_manager);

            if let Ok(secret) = std::env::var("AGISTACK_IPC_SECRET") {
                if !secret.is_empty() {
                    state = state.with_ipc_secret(secret);
                }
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

fn resolve_model_port(
    vault: Option<&ApplicationCredentialVault>,
) -> Result<ModelSelection, Box<dyn std::error::Error>> {
    let read_key = |env_name: &str, vault_key: &str| -> Option<String> {
        std::env::var(env_name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| vault.and_then(|v| v.get(vault_key).ok().flatten()))
    };

    if let Some(key) = read_key("ANTHROPIC_API_KEY", "provider:anthropic:api_key") {
        let model =
            std::env::var("LLM_MODEL").unwrap_or_else(|_| "claude-sonnet-4-20250514".into());
        let port = build_surface_model(LlmProviderConfig::anthropic(key, &model))?;
        return Ok(("anthropic".into(), model, port));
    }
    if let Some(key) = read_key("DEEPSEEK_API_KEY", "provider:deepseek:api_key") {
        let model = std::env::var("LLM_MODEL").unwrap_or_else(|_| "deepseek-chat".into());
        let port = build_surface_model(LlmProviderConfig::deepseek(key, &model))?;
        return Ok(("deepseek".into(), model, port));
    }
    if let Some(key) = read_key("OPENAI_API_KEY", "provider:openai:api_key") {
        let model = std::env::var("LLM_MODEL").unwrap_or_else(|_| "gpt-4o".into());
        let port = build_surface_model(LlmProviderConfig::openai(key, &model))?;
        return Ok(("openai".into(), model, port));
    }
    if let Some(key) = read_key("GEMINI_API_KEY", "provider:gemini:api_key") {
        let model = std::env::var("LLM_MODEL").unwrap_or_else(|_| "gemini-2.5-pro".into());
        let port = build_surface_model(LlmProviderConfig::gemini(key, &model))?;
        return Ok(("gemini".into(), model, port));
    }

    Ok(("local".into(), "echo".into(), Arc::new(LocalEchoModel)))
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
