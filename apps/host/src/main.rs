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

mod adapters;
mod cli;
#[cfg(test)]
use agistack_llm::echo as mock_model;
mod plugin_cli;
mod plugins;
mod profile_lock;
mod sandbox_wiring;
mod session_document;
mod storage_adapters;
mod storage_plan;
mod storage_wiring;
mod wiring;
mod wiring_llm;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use agistack_api::{build_router, ApiState};
use agistack_core::agent::tool_pipeline::{SpillPolicyConfig, ToolExecutionPipeline};
use agistack_harness::acp_bus::{ensure_agent_runtime_active, run_acp_stdio_via_kernel};
use agistack_harness::event_contracts::TOPIC_AGENT_CMD_SEND;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_plugins::{PluginBootstrapOptions, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{EventEnvelope, HostKernel, PrincipalContext};
use agistack_sandbox_docker::DockerContainerRuntime;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::BuiltinToolsHost;
use agistack_vault_auth::{ApplicationCredentialVault, TenantRole, TenantUserStore};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::adapters::{
    load_legacy_settings_map, HostSandboxConfig, HostScopedSandboxAdapter,
    SqliteScopedStorageAdapter, VaultScopedSecretAdapter,
};
use crate::cli::{HostCli, HostProfile};
use crate::plugins::migrate_legacy_provider_keys_to_plugin_secrets;
use crate::sandbox_wiring::resolve_sandbox_config;
use crate::storage_wiring::{open_storage, prepare_cloud_storage};
use crate::wiring::{
    build_local_embedder, load_runtime_profile, SqliteAttachmentAdapter, SqliteAuditAdapter,
    SqliteScheduleAdapter, SqliteStateAdapter,
};

const BUILTIN_PRESETS_YAML: &str = include_str!("../../../profiles/presets/builtins.yaml");

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Install the ring CryptoProvider process-wide before any TLS client
    // (Neo4j Bolt TLS, MCP wss:// WebSocket, etc.) calls `rustls::ClientConfig::builder()`,
    // because linking both `agistack-storage-s3` (aws-lc-rs) and `ring` disables
    // rustls's automatic single-provider selection.
    // `rustls` 0.23.48 deprecated `ring::default_provider` solely for lacking PQ KX;
    // `ring` remains the shared non-AWS TLS provider across reqwest, sqlx, neo4rs, and ws.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "agistack=info,warn".to_string()),
        )
        .with_writer(std::io::stderr)
        .init();

    let mut arguments = std::env::args().skip(1);
    if arguments.next().as_deref() == Some("plugin") {
        plugin_cli::run(&arguments.collect::<Vec<_>>())
            .await
            .map_err(std::io::Error::other)?;
        return Ok(());
    }

    // 1. Parse CLI, strictly load & validate profile YAML, resolve bind address,
    //    and validate Cloud auth policy BEFORE touching storage (fail-closed security).
    let mut cli = HostCli::from_env_and_args();
    let profile_cfg = load_runtime_profile(cli.profile)?;
    let bind_addr: Option<SocketAddr> = match cli.profile {
        HostProfile::Desktop | HostProfile::Cloud => {
            let raw = cli.bind.as_deref().unwrap_or(&profile_cfg.host.bind);
            Some(raw.parse().map_err(|e| {
                format!(
                    "invalid bind address '{raw}' for profile '{}': {e}",
                    cli.profile.as_str()
                )
            })?)
        }
        HostProfile::Headless | HostProfile::Acp => None,
    };
    if let Some(dir) = &cli.local_market_dir {
        if !bind_addr.is_some_and(|addr| addr.ip().is_loopback()) {
            return Err(
                "local market requires a loopback Desktop or development Cloud host".into(),
            );
        }
        if !dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
            return Err("--local-market-dir requires an existing, non-symlink directory".into());
        }
    }
    let cloud_auth_policy = if cli.profile == HostProfile::Cloud {
        let allow_insecure_env = std::env::var("AGISTACK_ALLOW_INSECURE_NO_AUTH").ok();
        let secret_key_env = std::env::var("SECRET_KEY").ok();
        Some(resolve_cloud_auth_policy(
            allow_insecure_env.as_deref(),
            secret_key_env.as_deref(),
        )?)
    } else {
        None
    };

    let root = cli.workspace.canonicalize()?;
    cli.workspace =
        agistack_workspace_policy::dev_workspace_auth::authorize_workspace_root_for_execution(
            &root,
            Some(&root),
            cli.profile == HostProfile::Cloud,
            false,
        )?;
    let preconnected_cloud = prepare_cloud_storage(&cli, &profile_cfg, bind_addr).await?;

    std::fs::create_dir_all(&cli.data_dir)?;
    let _profile_lock = profile_lock::acquire(cli.profile, &cli.data_dir)?;

    // 2. Open Host persistence, encrypted vault, and Tenant/User Identity Store.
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
    migrate_legacy_provider_keys_to_plugin_secrets(vault.as_deref());

    let legacy = load_legacy_settings_map(&state_store);
    let env_sandbox_mode = std::env::var("AGISTACK_SANDBOX_MODE").ok();
    let env_require_docker = std::env::var("AGISTACK_REQUIRE_DOCKER_ON_BOOT").ok();
    let resolved_sandbox = resolve_sandbox_config(
        cli.profile,
        &profile_cfg.sandbox,
        &legacy,
        env_sandbox_mode.as_deref(),
        env_require_docker.as_deref(),
    )?;
    if resolved_sandbox.require_docker_on_boot {
        DockerContainerRuntime::connect().await.map_err(|err| {
            format!("AGISTACK_REQUIRE_DOCKER_ON_BOOT=1 failed: Docker daemon unreachable: {err}")
        })?;
    }

    // Match the preflighted plan exactly. Cloud SQLite is permitted only
    // for an explicitly opted-in loopback deployment.
    let journal: Arc<dyn agistack_runtime::ScopedJournalPort> = match preconnected_cloud.as_ref() {
        Some(storage_wiring::PreconnectedCloudStorage::PostgresAndS3 {
            pg, pg_project_id, ..
        }) => {
            storage_wiring::protect_legacy_plans(pg, pg_project_id, &sqlite).await?;
            Arc::new(pg.journal())
        }
        Some(storage_wiring::PreconnectedCloudStorage::ExplicitLocalLoopbackSqlite { .. }) => {
            Arc::new(sqlite.journal())
        }
        None if cli.profile != HostProfile::Cloud => Arc::new(sqlite.journal()),
        None => return Err("missing preflighted Cloud storage plan".into()),
    };
    let storage = open_storage(&cli, preconnected_cloud, &sqlite)?;
    let project_id = storage.sessions.session_project_id().to_owned();

    // 3. Construct Pure Zero-Privilege HostKernel and attach scoped Host Ports.
    let kernel = HostKernel::new(cli.profile.as_str());
    let emit_permits = Arc::new(tokio::sync::Semaphore::new(256));
    kernel.events().set_emit_spawner(move |future| {
        let permits = Arc::clone(&emit_permits);
        tokio::spawn(async move {
            let _permit = permits.acquire_owned().await;
            future.await;
        });
    });
    let start = std::time::Instant::now();
    kernel
        .events()
        .set_audit_clock(move || start.elapsed().as_millis() as u64);
    kernel.attach_journal_port(journal.clone());
    let current_identity = Arc::new(HostIdentity {
        desktop: cli.profile == HostProfile::Desktop,
        identity: Arc::clone(&identity),
    });
    kernel.attach_identity_port(current_identity.clone());
    kernel.attach_storage_port(Arc::new(SqliteScopedStorageAdapter::new(
        state_store.clone(),
    )));
    kernel.attach_sandbox_port(Arc::new(HostScopedSandboxAdapter::with_config_and_kernel(
        HostSandboxConfig {
            endpoint_sources: plugins::DUPLEX_ENDPOINT_SOURCES,
            default_workspace_root: cli.workspace.clone(),
            default_backend: resolved_sandbox.backend,
            forbid_local_backend: resolved_sandbox.forbid_local_backend,
            default_docker_image: resolved_sandbox.docker_image.clone(),
            default_timeout_ms: resolved_sandbox.timeout_ms,
            default_max_output_bytes: resolved_sandbox.max_output_bytes,
            docker_hardening: resolved_sandbox.docker_hardening.clone(),
        },
        kernel.clone(),
    )));
    if let Some(v) = vault.clone() {
        kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(v)));
    }

    // 4. Hydrate initial plugin defaults (lossless migration from legacy SQLite rows if present).
    let local_attachments = Arc::new(SqliteAttachmentAdapter(sqlite.attachments()));
    let image_resolver: Arc<dyn ImageBlobResolver> = Arc::clone(&local_attachments) as _;
    let models_registry = Arc::new(ModelsDevRegistry::new(
        Some(cli.data_dir.join("models_dev_catalog.json")),
        None,
    ));
    let boot_catalog = models_registry.snapshot();
    let llm_allow_loopback = !cli.profile.as_str().eq_ignore_ascii_case("cloud");
    let _ = &vault;
    let llm_legacy = legacy.get("llm");
    let provider_name = llm_legacy
        .and_then(|v| v.get("provider"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("local")
        .to_string();
    let model_name = llm_legacy
        .and_then(|v| v.get("model"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("echo")
        .to_string();
    let initial_base_url = llm_legacy
        .and_then(|v| v.get("base_url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let model_port: Arc<dyn agistack_core::agent::loop_driver::SurfaceModelPort> =
        Arc::new(agistack_llm::echo::LocalEchoModel);
    let enable_llm_intel = false;

    let initial_perm_preset = legacy
        .get("permissions")
        .and_then(|v| v.get("preset"))
        .and_then(Value::as_str)
        .and_then(PermissionPreset::parse)
        .unwrap_or(PermissionPreset::FullAccess);

    // 5. Prepare plugin-owned runtime engines (Harness in pure Event-Bus-Only mode).
    let ptc_runtime = Arc::new(WasmtimePtcRuntime::new());
    let presets = Arc::new(
        PresetCatalog::from_yaml_str(BUILTIN_PRESETS_YAML)
            .unwrap_or_else(|_| PresetCatalog::builtin_default()),
    );
    let mut pipeline = ToolExecutionPipeline::new(SpillPolicyConfig::default());
    pipeline.add_presenter(BuiltinToolsHost::presenter());
    // Only session-local tools are fixed. The current catalog supplies plugin risks.
    let safe_tools = vec![
        agistack_harness::TEAM_TASK_LIST_TOOL.into(),
        agistack_harness::SESSION_SEARCH_TOOL.into(),
    ];

    let harness_cfg = HarnessConfig {
        default_provider: provider_name.clone(),
        default_model: model_name.clone(),
        default_preset_id: profile_cfg.harness.default_preset.clone(),
        default_permission_preset: initial_perm_preset,
        default_tool_timeout_ms: resolved_sandbox.timeout_ms,
        max_steps_per_turn: profile_cfg.harness.max_steps_per_turn,
        max_parallel_tool_calls: profile_cfg.harness.max_parallel_tool_calls,
        compaction: profile_cfg.harness.compaction.to_policy(),
        concurrency_safe_tools: safe_tools,
        use_llm_compaction_summarizer: enable_llm_intel,
        default_workspace_root: Some(cli.workspace.clone()),
        ..HarnessConfig::default()
    };

    let is_cloud_profile = cli.profile == HostProfile::Cloud;
    let fs_kernel = kernel.clone();
    let mut builder = HarnessRuntime::new(
        harness_cfg,
        Arc::clone(&storage.sessions),
        Arc::clone(&model_port),
    )
    .with_event_bus(kernel.events().clone())
    .with_file_commit_observer(
        Arc::new(agistack_tools_builtin::FileCommitObserver),
        Arc::new(move || {
            fs_kernel
                .active_sandbox_provider_metadata()
                .is_none_or(|m| !m.remote_fs_enabled)
        }),
    )
    .with_model_stream({
        let kernel = kernel.clone();
        move || {
            let (meta, selected) = kernel
                .execution_model_handle::<agistack_llm_router_contracts::BoundModelHandle>()?;
            Some((meta, selected.0.clone()))
        }
    })
    .with_fs_factory(Arc::new(|ws| {
        Arc::new(agistack_tools_builtin::LocalFileSystemAdapter::new(ws))
    }))
    .with_workspace_validator(Arc::new(move |ws, default_ws, is_superadmin| {
        agistack_workspace_policy::dev_workspace_auth::authorize_workspace_root_for_execution(
            ws,
            default_ws,
            is_cloud_profile,
            is_superadmin,
        )
    }))
    .with_spill(storage.spills)
    .with_attachments(local_attachments)
    .with_audit_persistence(Arc::new(SqliteAuditAdapter(state_store.clone())))?
    .with_pipeline(Arc::new(pipeline))
    .with_presets(presets);
    if let Some(leases) = storage.session_leases {
        builder = builder.with_session_leases(leases);
    }
    if let Some(checkpoints) = storage.projection_checkpoints {
        builder = builder.with_projection_checkpoints(checkpoints);
    }
    if let Some(durable_inbox) = storage.durable_inbox {
        builder = builder.with_durable_inbox(durable_inbox);
    }
    let harness = builder.into_arc();
    let boot_context_limit = boot_catalog
        .provider(&provider_name)
        .and_then(|p| p.models.get(&model_name))
        .map(|m| m.context_limit())
        .filter(|&n| n > 0);
    if enable_llm_intel || boot_context_limit.is_some() {
        harness.rebind_model_with_context_limit(
            provider_name.clone(),
            model_name.clone(),
            Arc::clone(&model_port),
            enable_llm_intel,
            boot_context_limit,
        );
    }
    // 6. Initialize unified Zero-Privilege PluginManager and bootstrap profile plugin stack.
    let plugin_manager = PluginManager::new(
        cli.profile.as_str(),
        &cli.data_dir,
        kernel.clone(),
        Arc::clone(&ptc_runtime) as Arc<dyn agistack_runtime::WasmJsExecutorPort>,
    );
    plugin_manager.enforce_package_trust();
    session_document::register(
        &plugin_manager,
        storage.plugin_documents.clone(),
        Some(current_identity),
    )?;
    if let Some(dir) = &cli.local_market_dir {
        plugin_manager.market().enable_local_dir(dir)?;
    }
    agistack_guest_adapters::Resources {
        runtime_profile: cli.profile.as_str().to_string(),
        workspace_root: cli.workspace.clone(),
        data_dir: cli.data_dir.clone(),
        harness,
        models_registry,
        ptc_runtime,
        memories: storage.memories,
        memory_resolver: Some(storage.memory_resolver),
        graph: storage.graph,
        vectors: storage.vectors,
        embedder: Some(build_local_embedder(llm_allow_loopback)),
        image_resolver: Some(image_resolver),
        legacy_plans: crate::session_document::legacy_document(
            storage.plugin_documents.clone(),
            "plans",
        ),
        legacy_todos: crate::session_document::legacy_document(storage.plugin_documents, "todos"),
        session_documents: storage.session_documents,
        state_persistence: Arc::new(SqliteStateAdapter(state_store)),
        schedule_ledger: Arc::new(crate::wiring::schedule::ScheduleJournal::new(
            journal,
            project_id.clone(),
        )),
        schedule_persistence: Arc::new(SqliteScheduleAdapter(sqlite.schedules())),
        default_provider: provider_name,
        default_model: model_name,
        default_base_url: initial_base_url,
        default_permission_preset: initial_perm_preset.as_str().to_string(),
        default_sandbox_backend: resolved_sandbox.backend.as_str().to_string(),
        default_sandbox_mode: resolved_sandbox.sandbox_mode,
        default_allow_network: resolved_sandbox.allow_network,
        default_timeout_ms: resolved_sandbox.timeout_ms,
        default_docker_image: resolved_sandbox.docker_image,
        enforce_docker_sandbox: resolved_sandbox.forbid_local_backend,
        docker_hardening: resolved_sandbox.docker_hardening,
    }
    .bind(plugin_manager.kernel())?;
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

    // The exclusive desktop profile lock is held and no renderer can connect yet.
    let desktop_ipc = match cli.profile {
        HostProfile::Desktop => std::env::var("AGISTACK_IPC_SECRET")
            .ok()
            .filter(|secret| !secret.is_empty()),
        _ => None,
    };
    if desktop_ipc.is_some() {
        match plugin_manager
            .reclaim_desktop_renderer_leases(&project_id)
            .await
        {
            Ok(0) => {}
            Ok(count) => tracing::info!(count, "reclaimed previous desktop renderer leases"),
            Err(_) => tracing::warn!("could not reclaim previous desktop renderer leases"),
        }
    }

    if !cli.disable_external_plugins {
        plugin_manager
            .provision_missing(&cli.plugin_packages)
            .await?;
    }
    let skip_first_boot =
        cli.disable_external_plugins || cli.skip_default_plugins || !cli.plugin_packages.is_empty();
    match cli.profile {
        HostProfile::Headless | HostProfile::Acp => {
            plugin_manager
                .provision_default_plugins(
                    &profile_cfg.default_plugins,
                    cli.seed_plugins_dir.as_deref(),
                    skip_first_boot,
                )
                .await;
        }
        HostProfile::Desktop | HostProfile::Cloud => {
            plugin_manager.start_default_plugins(
                &profile_cfg.default_plugins,
                cli.seed_plugins_dir.as_deref(),
                skip_first_boot,
            );
        }
    }

    // 7. Serve selected runtime profile purely over HostKernel / HostEventBus.
    match cli.profile {
        HostProfile::Headless => run_headless(&cli, &kernel).await?,
        HostProfile::Acp => run_acp_stdio_via_kernel(&kernel).await?,
        HostProfile::Desktop | HostProfile::Cloud => {
            let bind_addr = bind_addr.expect("bind address validated for HTTP profiles");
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
            .with_cors_origins(profile_cfg.host.cors_origins.clone());
            state.project_id = project_id;
            state
                .network_policy
                .load_from_storage(&kernel, cli.profile.as_str())
                .await;

            if let Some(secret) = desktop_ipc {
                state = state.with_ipc_secret(secret);
            }
            if let Some(policy) = cloud_auth_policy {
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

struct HostIdentity {
    desktop: bool,
    identity: Arc<TenantUserStore>,
}

impl agistack_runtime::ScopedIdentityPort for HostIdentity {
    fn principal_for(&self, tenant: &str, user: &str) -> Option<PrincipalContext> {
        if self.desktop && tenant == "default" && user == "local-owner" {
            return Some(PrincipalContext::local_desktop());
        }
        let role = self.identity.get_membership_role(tenant, user).ok()??;
        Some(PrincipalContext {
            tenant_id: tenant.to_owned(),
            user_id: user.to_owned(),
            email: String::new(),
            role: role.as_str().into(),
            permissions: Default::default(),
            auth_method: "jwt".into(),
        })
    }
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
    kernel: &HostKernel,
) -> Result<(), Box<dyn std::error::Error>> {
    ensure_agent_runtime_active(kernel).map_err(std::io::Error::other)?;
    let principal = PrincipalContext::local_desktop();

    if let Some(prompt) = &cli.prompt {
        let resp = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_CMD_SEND,
                "host.headless",
                &principal,
                json!({
                    "session_id": cli.session_id,
                    "message": prompt,
                    "preset_id": cli.preset,
                    "attachment_ids": [],
                }),
            ))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        println!("{}", resp);
        return Ok(());
    }

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed == "/exit" {
            break;
        }
        let resp = kernel
            .events()
            .request(EventEnvelope::new(
                TOPIC_AGENT_CMD_SEND,
                "host.headless",
                &principal,
                json!({
                    "session_id": cli.session_id,
                    "message": trimmed,
                    "preset_id": cli.preset,
                    "attachment_ids": [],
                }),
            ))
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        if let Some(text) = resp.get("final_text").and_then(Value::as_str) {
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
#[path = "main_tests.rs"]
mod tests;
