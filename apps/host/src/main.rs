//! `agistack-host`: pure 5-responsibility Zero-Privilege Host bootloader powering
//! `--profile cloud`, `--profile desktop`, `--profile headless`, and `--profile acp`.
//!
//! Host responsibilities ONLY:
//! 1. Plugin lifecycle (`HostKernel` + `PluginManager`)
//! 2. UI assembly (`/api/v1/ui/assembly`)
//! 3. Event-driven inter-plugin bus (`HostEventBus`)
//! 4. Dynamic route & WS isolation (`/api/v1/p/{plugin_id}/*`)
//! 5. Security, RBAC permissions, users, tenants, and encrypted vault.
//!
//! All domain capabilities (Agent Loop, LLM, Tools, Plan/Todo, Orchestration,
//! Skills, Workflows, Deliverables, Team, Memory/Graph, Dev Workspace, MCP, LSP,
//! Browser, CUA, Observability, Plugin Tools) are equal zero-privilege plugins!

mod cli;
mod mock_model;
mod plugins;
mod wiring;
mod wiring_llm;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, RwLock};

use agistack_api::state::HostWsRegistry;
use agistack_api::{build_router, ApiState};
use agistack_core::agent::session::SessionPersistencePort;
use agistack_core::agent::spill::SpillStorePort;
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_core::ports::{GraphStore, MemoryRepository};
use agistack_harness::acp::run_acp_stdio;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_plugins::{PluginBootstrapOptions, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use agistack_storage_pg::PgStore;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::{
    BuiltinToolsHost, SandboxBackendMode, CONCURRENCY_SAFE_BUILTIN_TOOLS,
    DEFAULT_DOCKER_SANDBOX_IMAGE,
};
use agistack_vault_auth::{ApplicationCredentialVault, TenantRole, TenantUserStore};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::cli::{HostCli, HostProfile};
use crate::plugins::llm_and_tools::SharedModelSlot;
use crate::plugins::{
    load_legacy_settings_map, register_all_packaged_plugins, LocalScopedSandboxAdapter,
    PackagedPluginsInput, SqliteScopedStorageAdapter, VaultScopedSecretAdapter,
};
use crate::wiring::{
    build_local_embedder, build_model_from_settings_with_catalog, llm_allow_loopback_for_profile,
    load_runtime_profile, maybe_connect_neo4j, resolve_initial_model_with_catalog,
    InitialModelSelection, ModelBuildContext, SqliteAttachmentAdapter, SqliteAuditAdapter,
    SqliteScheduleAdapter, SqliteStateAdapter,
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
    std::fs::create_dir_all(&cli.data_dir)?;

    // 1. Open Host persistence, encrypted vault, and Tenant/User Identity Store.
    let sqlite = SqliteStore::open_with_blobs_dir(
        &cli.data_dir.join("agistack.db"),
        cli.data_dir.join("blobs"),
    )?;
    let state_store = sqlite.state();
    let identity = Arc::new(
        TenantUserStore::open_file(&cli.data_dir.join("identity.db"))
            .map_err(std::io::Error::other)?,
    );
    let vault = ApplicationCredentialVault::open(&cli.data_dir)
        .ok()
        .map(Arc::new);

    let (sessions, memories, graph, spills) = open_storage(&cli, &sqlite).await?;

    // 2. Construct Pure Zero-Privilege HostKernel and attach scoped Host Ports.
    let kernel = HostKernel::new(cli.profile.as_str());
    kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(
        state_store.clone(),
    )));
    kernel.attach_sandbox_port(Arc::new(LocalScopedSandboxAdapter::new(
        cli.workspace.clone(),
    )));
    if let Some(v) = vault.clone() {
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(v)));
    }
    let ws_registry = HostWsRegistry::new();

    // 3. Hydrate initial plugin defaults (lossless migration from legacy SQLite rows if present).
    let legacy = load_legacy_settings_map(&state_store);
    let local_attachments = Arc::new(SqliteAttachmentAdapter(sqlite.attachments()));
    let image_resolver: Arc<dyn ImageBlobResolver> = Arc::clone(&local_attachments) as _;
    let models_registry = Arc::new(ModelsDevRegistry::new(
        Some(cli.data_dir.join("models_dev_catalog.json")),
        None,
    ));
    let boot_catalog = models_registry.snapshot();
    let saved_base_url = legacy
        .get("llm")
        .and_then(|v| v.get("base_url"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let llm_allow_loopback = llm_allow_loopback_for_profile(cli.profile.as_str());
    let InitialModelSelection {
        provider: provider_name,
        model: model_name,
        base_url: initial_base_url,
        port: model_port,
        enable_llm_intel,
    } = if let Some(llm_val) = legacy.get("llm") {
        let prov = llm_val
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("local");
        let mdl = llm_val.get("model").and_then(Value::as_str).unwrap_or("");
        match build_model_from_settings_with_catalog(
            prov,
            mdl,
            Some(&saved_base_url),
            None,
            ModelBuildContext {
                vault: vault.as_deref(),
                image_resolver: Some(Arc::clone(&image_resolver)),
                audit_log: None,
                catalog: &boot_catalog,
                allow_loopback: llm_allow_loopback,
            },
        ) {
            Ok((provider, model, port, enable_llm_intel)) => InitialModelSelection {
                base_url: if matches!(provider.as_str(), "local" | "auto") {
                    String::new()
                } else {
                    saved_base_url.clone()
                },
                provider,
                model,
                port,
                enable_llm_intel,
            },
            Err(_) => resolve_initial_model_with_catalog(
                vault.as_deref(),
                Some(Arc::clone(&image_resolver)),
                &boot_catalog,
                llm_allow_loopback,
            ),
        }
    } else {
        resolve_initial_model_with_catalog(
            vault.as_deref(),
            Some(Arc::clone(&image_resolver)),
            &boot_catalog,
            llm_allow_loopback,
        )
    };

    let model_slot = SharedModelSlot {
        inner: Arc::new(RwLock::new((
            provider_name.clone(),
            model_name.clone(),
            Arc::clone(&model_port),
            enable_llm_intel,
        ))),
    };

    let initial_allow_network = legacy
        .get("sandbox")
        .and_then(|v| v.get("allow_network"))
        .and_then(Value::as_bool)
        .unwrap_or(profile_cfg.sandbox.allow_network);
    let initial_timeout_ms = legacy
        .get("sandbox")
        .and_then(|v| v.get("timeout_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(profile_cfg.sandbox.timeout_ms);
    let initial_sandbox_backend = legacy
        .get("sandbox")
        .and_then(|v| v.get("backend"))
        .and_then(Value::as_str)
        .unwrap_or("local")
        .to_string();
    let initial_docker_image = legacy
        .get("sandbox")
        .and_then(|v| v.get("docker_image"))
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_DOCKER_SANDBOX_IMAGE)
        .to_string();
    let initial_perm_preset = legacy
        .get("permissions")
        .and_then(|v| v.get("preset"))
        .and_then(Value::as_str)
        .and_then(PermissionPreset::parse)
        .unwrap_or(PermissionPreset::FullAccess);
    let initial_recent_workspaces: Vec<String> = legacy
        .get("workspaces")
        .and_then(|v| v.get("recent"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    // 4. Prepare plugin-owned runtime engines (Harness in pure Event-Bus-Only mode!).
    let ptc_runtime = Arc::new(WasmtimePtcRuntime::new());
    let builtin_tools = Arc::new(BuiltinToolsHost::new(&cli.workspace, "default"));
    let initial_sandbox_mode = std::env::var("AGISTACK_SANDBOX_MODE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            legacy
                .get("sandbox")
                .and_then(|v| v.get("mode"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .and_then(|raw| agistack_core::SandboxMode::parse(&raw))
        .unwrap_or(agistack_core::SandboxMode::WorkspaceWrite);
    builtin_tools.set_allow_network(initial_allow_network);
    builtin_tools.set_sandbox_backend(
        SandboxBackendMode::parse(&initial_sandbox_backend).unwrap_or(SandboxBackendMode::Local),
    );
    builtin_tools.set_sandbox_mode(initial_sandbox_mode);
    builtin_tools.set_docker_image(&initial_docker_image);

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
        "plugin_market".into(),
        "runtime_inspect".into(),
    ]);

    let harness_cfg = HarnessConfig {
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
        default_workspace_root: Some(cli.workspace.clone()),
    };

    let is_cloud_profile = cli.profile == HostProfile::Cloud;
    let mut builder =
        HarnessRuntime::new(harness_cfg, Arc::clone(&sessions), Arc::clone(&model_port))
            .with_event_bus(kernel.events().clone(), true)
            .with_fs_factory(Arc::new(|ws| {
                Arc::new(agistack_tools_builtin::LocalFileSystemAdapter::new(ws))
            }))
            .with_workspace_validator(Arc::new(move |ws, default_ws, is_superadmin| {
                crate::plugins::dev_workspace_auth::authorize_workspace_root_for_execution(
                    ws,
                    default_ws,
                    is_cloud_profile,
                    is_superadmin,
                )
            }))
            .with_spill(spills)
            .with_attachments(local_attachments)
            .with_audit_persistence(Arc::new(SqliteAuditAdapter(state_store.clone())))?
            .with_pipeline(Arc::new(pipeline))
            .with_presets(presets);
    if profile_cfg.harness.ptc_enabled {
        builder = builder.with_ptc(
            Arc::clone(&ptc_runtime) as Arc<dyn agistack_core::agent::ptc::PtcRuntimePort>
        );
    }
    let harness = builder.into_arc();
    if enable_llm_intel {
        harness.rebind_model(
            provider_name.clone(),
            model_name.clone(),
            Arc::clone(&model_port),
            true,
        );
    }

    // 5. Initialize unified Zero-Privilege PluginManager and bootstrap profile plugin stack.
    let plugin_manager = PluginManager::new(
        cli.profile.as_str(),
        &cli.data_dir,
        kernel.clone(),
        Arc::clone(&ptc_runtime),
    );
    register_all_packaged_plugins(
        &plugin_manager,
        PackagedPluginsInput {
            runtime_profile: cli.profile.as_str().to_string(),
            workspace_root: cli.workspace.clone(),
            data_dir: cli.data_dir.clone(),
            harness: Arc::clone(&harness),
            model_slot,
            models_registry,
            builtin_tools,
            memories,
            graph,
            vectors: Some(Arc::new(sqlite.vectors())),
            embedder: Some(build_local_embedder(llm_allow_loopback)),
            vault,
            image_resolver: Some(image_resolver),
            state_persistence: Arc::new(SqliteStateAdapter(state_store)),
            schedule_persistence: Arc::new(SqliteScheduleAdapter(sqlite.schedules())),
            ws_registry: ws_registry.clone(),
            default_provider: provider_name,
            default_model: model_name,
            default_base_url: initial_base_url,
            default_permission_preset: initial_perm_preset.as_str().to_string(),
            default_sandbox_backend: initial_sandbox_backend,
            default_allow_network: initial_allow_network,
            default_timeout_ms: initial_timeout_ms,
            initial_recent_workspaces,
        },
    );
    if cli.disable_external_plugins {
        tracing::warn!(
            "Safe Mode active (--disable-external-plugins): external disk-installed plugins will not be activated on boot"
        );
    }
    plugin_manager
        .bootstrap_with_options(
            &profile_cfg.plugins,
            PluginBootstrapOptions {
                disable_external_plugins: cli.disable_external_plugins,
            },
        )
        .await;

    // 6. Serve selected runtime profile.
    match cli.profile {
        HostProfile::Headless => run_headless(&cli, &harness).await?,
        HostProfile::Acp => run_acp_stdio(&harness).await?,
        HostProfile::Desktop | HostProfile::Cloud => {
            let bind_addr: SocketAddr = cli
                .bind
                .as_deref()
                .unwrap_or(&profile_cfg.host.bind)
                .parse()?;
            if let Some(cfg) = resolve_bootstrap_admin_config(
                std::env::var("AGISTACK_BOOTSTRAP_ADMIN_EMAIL")
                    .ok()
                    .as_deref(),
                std::env::var("AGISTACK_BOOTSTRAP_ADMIN_PASSWORD")
                    .ok()
                    .as_deref(),
                std::env::var("AGISTACK_BOOTSTRAP_ADMIN_ROLE")
                    .ok()
                    .as_deref(),
                std::env::var("AGISTACK_BOOTSTRAP_ADMIN_TENANT")
                    .ok()
                    .as_deref(),
            )? {
                let created = identity
                    .bootstrap_admin_if_empty(
                        &cfg.email,
                        "Platform Administrator",
                        &cfg.password,
                        &cfg.tenant_id,
                        cfg.role,
                    )
                    .map_err(|err| format!("failed to bootstrap initial admin account: {err}"))?;
                if created {
                    tracing::info!(
                        email = %cfg.email,
                        tenant = %cfg.tenant_id,
                        role = cfg.role.as_str(),
                        "bootstrapped initial platform admin account"
                    );
                }
            }

            let mut state = ApiState::new(
                cli.profile.as_str(),
                kernel.clone(),
                Arc::clone(&plugin_manager),
                identity,
            )
            .with_ws_registry(ws_registry)
            .with_cors_origins(profile_cfg.host.cors_origins.clone());

            if cli.profile == HostProfile::Desktop {
                if let Ok(secret) = std::env::var("AGISTACK_IPC_SECRET") {
                    if !secret.is_empty() {
                        state = state.with_ipc_secret(secret);
                    }
                }
            }
            if cli.profile == HostProfile::Cloud {
                let allow_insecure_env = std::env::var("AGISTACK_ALLOW_INSECURE_NO_AUTH").ok();
                let secret_key_env = std::env::var("SECRET_KEY").ok();
                let policy = resolve_cloud_auth_policy(
                    allow_insecure_env.as_deref(),
                    secret_key_env.as_deref(),
                )?;
                if !policy.require_auth {
                    tracing::warn!(
                        "AGISTACK_ALLOW_INSECURE_NO_AUTH is enabled in cloud profile; authentication is DISABLED (dev/test only)"
                    );
                }
                state = state.with_require_auth(policy.require_auth);
                if let Some(secret) = policy.jwt_secret {
                    state = state.with_jwt_secret(secret);
                }
            } else if let Ok(jwt_secret) = std::env::var("SECRET_KEY") {
                let secret = jwt_secret.trim();
                if is_strong_jwt_secret(secret) {
                    state = state.with_jwt_secret(secret.as_bytes().to_vec());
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
                    "safe_mode": cli.disable_external_plugins,
                })
            );

            axum::serve(listener, app)
                .with_graceful_shutdown(shutdown_signal())
                .await?;
        }
    }

    kernel.dispose().await;
    Ok(())
}

async fn open_storage(
    cli: &HostCli,
    sqlite: &SqliteStore,
) -> Result<StorageBundle, Box<dyn std::error::Error>> {
    let graph_store: Arc<dyn GraphStore> = if cli.profile == HostProfile::Cloud {
        maybe_connect_neo4j()
            .await
            .unwrap_or_else(|| Arc::new(sqlite.graph()))
    } else {
        Arc::new(sqlite.graph())
    };
    if cli.profile == HostProfile::Cloud {
        if let Ok(db_url) = std::env::var("DATABASE_URL") {
            let pg = PgStore::connect(&db_url, 16).await?;
            pg.migrate().await?;
            return Ok((
                Arc::new(pg.sessions("default", "default")),
                Arc::new(pg.memories("default")),
                graph_store,
                Arc::new(sqlite.spills()),
            ));
        }
    }
    Ok((
        Arc::new(sqlite.sessions()),
        Arc::new(sqlite.memories()),
        graph_store,
        Arc::new(sqlite.spills()),
    ))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sigterm) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sigterm.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("shutdown signal received; disposing zero-privilege plugin fibers");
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

#[derive(Debug, PartialEq, Eq)]
struct BootstrapAdminConfig {
    email: String,
    password: String,
    tenant_id: String,
    role: TenantRole,
}

fn resolve_bootstrap_admin_config(
    email_env: Option<&str>,
    password_env: Option<&str>,
    role_env: Option<&str>,
    tenant_env: Option<&str>,
) -> Result<Option<BootstrapAdminConfig>, String> {
    let role = match role_env.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => TenantRole::parse(raw)
            .ok_or_else(|| format!("invalid AGISTACK_BOOTSTRAP_ADMIN_ROLE '{raw}'"))?,
        None => TenantRole::Superadmin,
    };

    let Some(email) = email_env.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let password = password_env.unwrap_or_default();
    if password.trim().len() < 4 {
        return Err(
            "AGISTACK_BOOTSTRAP_ADMIN_PASSWORD must be set and contain at least 4 non-whitespace characters when AGISTACK_BOOTSTRAP_ADMIN_EMAIL is set"
                .into(),
        );
    }
    let tenant_id = tenant_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();
    Ok(Some(BootstrapAdminConfig {
        email: email.to_string(),
        password: password.to_string(),
        tenant_id,
        role,
    }))
}

#[derive(Debug, PartialEq, Eq)]
struct CloudAuthPolicy {
    require_auth: bool,
    jwt_secret: Option<Vec<u8>>,
}

fn is_strong_jwt_secret(secret: &str) -> bool {
    secret.chars().filter(|c| !c.is_whitespace()).count() >= 32
        && secret != "agistack-dev-signing-secret-change-me"
}

fn resolve_cloud_auth_policy(
    allow_insecure_env: Option<&str>,
    secret_key_env: Option<&str>,
) -> Result<CloudAuthPolicy, String> {
    let allow_insecure = allow_insecure_env
        .map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let require_auth = !allow_insecure;
    let secret = secret_key_env.map(str::trim).unwrap_or_default();
    if require_auth {
        if !is_strong_jwt_secret(secret) {
            return Err(
                "SECRET_KEY must be set to a strong secret (>= 32 non-whitespace characters) in cloud mode (or set AGISTACK_ALLOW_INSECURE_NO_AUTH=1 for local dev)"
                    .into(),
            );
        }
        Ok(CloudAuthPolicy {
            require_auth: true,
            jwt_secret: Some(secret.as_bytes().to_vec()),
        })
    } else {
        let jwt_secret = is_strong_jwt_secret(secret).then(|| secret.as_bytes().to_vec());
        Ok(CloudAuthPolicy {
            require_auth: false,
            jwt_secret,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_auth_policy_enforces_unconditional_auth_and_strong_secret() {
        assert!(resolve_cloud_auth_policy(None, None).is_err());
        assert!(resolve_cloud_auth_policy(None, Some("short-secret")).is_err());
        assert!(
            resolve_cloud_auth_policy(None, Some("agistack-dev-signing-secret-change-me")).is_err()
        );
        // Whitespace-only 32-space secret, internal-whitespace-padded secret, and
        // whitespace-padded default dev secret MUST fail closed.
        assert!(resolve_cloud_auth_policy(None, Some(&" ".repeat(32))).is_err());
        let internal_spaces = format!("a{}b", " ".repeat(30));
        assert!(resolve_cloud_auth_policy(None, Some(&internal_spaces)).is_err());
        assert!(!is_strong_jwt_secret(&internal_spaces));
        assert!(
            resolve_cloud_auth_policy(None, Some(" agistack-dev-signing-secret-change-me "))
                .is_err()
        );
        assert!(resolve_cloud_auth_policy(Some("0"), None).is_err());
        assert!(resolve_cloud_auth_policy(Some("false"), None).is_err());

        let strong = "0123456789abcdef0123456789abcdef";
        let policy = resolve_cloud_auth_policy(None, Some(&format!("  {strong}  "))).unwrap();
        assert!(policy.require_auth);
        assert_eq!(policy.jwt_secret.as_deref(), Some(strong.as_bytes()));

        let insecure_one = resolve_cloud_auth_policy(Some("1"), None).unwrap();
        assert!(!insecure_one.require_auth);
        assert_eq!(insecure_one.jwt_secret, None);

        let insecure_spaces = resolve_cloud_auth_policy(Some("1"), Some(&" ".repeat(40))).unwrap();
        assert!(!insecure_spaces.require_auth);
        assert_eq!(insecure_spaces.jwt_secret, None);

        let insecure_internal =
            resolve_cloud_auth_policy(Some("1"), Some(&internal_spaces)).unwrap();
        assert!(!insecure_internal.require_auth);
        assert_eq!(insecure_internal.jwt_secret, None);

        let insecure_true = resolve_cloud_auth_policy(Some("TRUE"), Some(strong)).unwrap();
        assert!(!insecure_true.require_auth);
        assert_eq!(insecure_true.jwt_secret.as_deref(), Some(strong.as_bytes()));
    }

    #[test]
    fn bootstrap_admin_config_validates_role_and_password_fail_closed() {
        // Invalid role fails closed EVEN when email and password are empty/absent.
        assert!(resolve_bootstrap_admin_config(None, None, Some("bogus_role"), None).is_err());
        assert!(resolve_bootstrap_admin_config(
            Some("root@cloud.test"),
            Some(""),
            Some("bogus"),
            None
        )
        .is_err());
        // Email set with missing, empty, or pure-whitespace password fails closed.
        assert!(resolve_bootstrap_admin_config(Some("root@cloud.test"), None, None, None).is_err());
        assert!(
            resolve_bootstrap_admin_config(Some("root@cloud.test"), Some(""), None, None).is_err()
        );
        assert!(
            resolve_bootstrap_admin_config(Some("root@cloud.test"), Some("    "), None, None)
                .is_err()
        );
        assert!(resolve_bootstrap_admin_config(
            Some("root@cloud.test"),
            Some("  ab  "),
            None,
            None
        )
        .is_err());
        // Neither email nor invalid role -> None.
        assert_eq!(
            resolve_bootstrap_admin_config(None, None, None, None).unwrap(),
            None
        );
        // Valid default role is Superadmin.
        let cfg = resolve_bootstrap_admin_config(
            Some("  root@cloud.test "),
            Some("Str0ngPass!"),
            None,
            Some("  acme "),
        )
        .unwrap()
        .unwrap();
        assert_eq!(cfg.email, "root@cloud.test");
        assert_eq!(cfg.tenant_id, "acme");
        assert_eq!(cfg.role, TenantRole::Superadmin);
    }
}
