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
mod auth_bootstrap;
mod cli;
mod cloud_bootstrap;
mod desktop_watchdog;
mod governance_wiring;
mod headless;
mod host_contracts_cli;
mod identity_adapter;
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
use agistack_harness::acp_bus::run_acp_stdio_via_kernel;
use agistack_harness::{HarnessConfig, HarnessRuntime, PermissionPreset, PresetCatalog};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_plugins::{PluginBootstrapOptions, PluginManager};
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::HostKernel;
use agistack_sandbox_docker::DockerContainerRuntime;
use agistack_storage_sqlite::SqliteStore;
use agistack_tools_builtin::BuiltinToolsHost;
#[cfg(test)]
use agistack_vault_auth::TenantRole;
use agistack_vault_auth::TenantUserStore;
use serde_json::{json, Value};

use crate::adapters::{
    load_legacy_settings_map, resolve_shared_vault_cipher, HostSandboxConfig,
    HostScopedSandboxAdapter, PgScopedSecretAdapter, SqliteScopedStorageAdapter,
    VaultScopedSecretAdapter,
};
#[cfg(test)]
use crate::auth_bootstrap::{is_strong_jwt_secret, resolve_bootstrap_admin_config};
use crate::auth_bootstrap::{
    open_credential_vault, resolve_cloud_auth_policy, resolve_cors_origins,
    resolve_desktop_ipc_secret,
};
use crate::cli::{HostCli, HostProfile};
use crate::identity_adapter::{HostIdentity, PgIdentityBackend};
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
    match arguments.next().as_deref() {
        Some("plugin") => {
            plugin_cli::run(&arguments.collect::<Vec<_>>())
                .await
                .map_err(std::io::Error::other)?;
            return Ok(());
        }
        Some("migrate") => {
            cloud_bootstrap::run_migrate_cli().await?;
            return Ok(());
        }
        Some("export-contracts") => {
            host_contracts_cli::run(&arguments.collect::<Vec<_>>())
                .map_err(std::io::Error::other)?;
            return Ok(());
        }
        _ => {}
    }

    // 1. Parse CLI, strictly load & validate profile YAML, resolve bind address,
    //    and validate Cloud auth & vault policies BEFORE touching storage (fail-closed security).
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
    let metrics_bind_addr: Option<SocketAddr> = match (&cli.metrics_bind, cli.profile) {
        (Some(raw), HostProfile::Desktop | HostProfile::Cloud) => Some(
            raw.parse()
                .map_err(|e| format!("invalid --metrics-bind address '{raw}': {e}"))?,
        ),
        _ => None,
    };
    let dev_market_fake_dns = cli.dev_market_fake_dns_for(bind_addr)?;
    if cli.profile == HostProfile::Cloud {
        // Stay strict during startup until the profile's persisted policy is available.
        agistack_net_guard::set_global_policy(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
        );
    }
    if dev_market_fake_dns {
        agistack_net_guard::enable_dev_market_fake_dns();
        tracing::warn!(
            "development Fake DNS enabled for the official plugin market on loopback Cloud"
        );
    }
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
    let require_shared_vault = cloud_bootstrap::parse_bool_flag(
        std::env::var("AGISTACK_REQUIRE_SHARED_VAULT")
            .ok()
            .as_deref(),
    )
    .unwrap_or(false);
    let shared_vault_cipher = resolve_shared_vault_cipher(
        require_shared_vault,
        std::env::var("AGISTACK_VAULT_MASTER_KEY").ok().as_deref(),
    )?;
    let desktop_ipc_secret =
        if cli.profile == HostProfile::Desktop || profile_cfg.host.require_ipc_secret {
            let ipc_env = std::env::var("AGISTACK_IPC_SECRET").ok();
            resolve_desktop_ipc_secret(profile_cfg.host.require_ipc_secret, ipc_env.as_deref())?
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
    let cloud_pg = match preconnected_cloud.as_ref() {
        Some(storage_wiring::PreconnectedCloudStorage::PostgresAndS3 { pg, .. }) => {
            Some(pg.clone())
        }
        _ => None,
    };
    if require_shared_vault && cloud_pg.is_none() {
        return Err("AGISTACK_REQUIRE_SHARED_VAULT=1 requires Cloud PostgreSQL storage".into());
    }

    std::fs::create_dir_all(&cli.data_dir)?;
    agistack_sandbox_local::register_default_denied_read_path(
        cli.data_dir.join("credential-vault"),
    );
    let _profile_lock = profile_lock::acquire(cli.profile, &cli.data_dir)?;
    let desktop_watchdog =
        (cli.profile == HostProfile::Desktop).then(desktop_watchdog::arm_desktop_watchdog);
    if desktop_watchdog
        .as_ref()
        .is_some_and(desktop_watchdog::ParentDeathWatchdog::is_triggered)
    {
        return Ok(());
    }

    // 2. Open Host persistence, encrypted vault, and Tenant/User Identity Store.
    let sqlite = SqliteStore::open_with_blobs_dir(
        &cli.data_dir.join("agistack.db"),
        cli.data_dir.join("blobs"),
    )?;
    let state_store = sqlite.state();
    let identity = if let Some(pg) = &cloud_pg {
        let store = Arc::new(TenantUserStore::with_backend(Arc::new(
            PgIdentityBackend::new(pg.identity_store()),
        )));
        let _ = store.ensure_tenant("default", "Default Workspace Tenant");
        store
    } else {
        Arc::new(
            TenantUserStore::open_file(&cli.data_dir.join("identity.db"))
                .map_err(std::io::Error::other)?,
        )
    };
    let vault = if cloud_pg.is_some() && shared_vault_cipher.is_some() {
        None
    } else {
        let local = open_credential_vault(&cli.data_dir);
        migrate_legacy_provider_keys_to_plugin_secrets(local.as_deref());
        local
    };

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
    kernel.events().set_cleanup_spawner(|future| {
        tokio::spawn(future);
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
    kernel.attach_storage_port(
        storage
            .scoped_storage
            .unwrap_or_else(|| Arc::new(SqliteScopedStorageAdapter::new(state_store.clone()))),
    );
    // First-boot provisioning and plugin activation can reach the market before
    // the HTTP server starts. Use the same policy manager as the admin API.
    let cloud_network_policy = if cli.profile == HostProfile::Cloud {
        let policy = agistack_api::HostNetworkPolicyManager::for_profile(cli.profile.as_str());
        policy
            .load_from_storage(&kernel, cli.profile.as_str())
            .await;
        Some(Arc::new(policy))
    } else {
        None
    };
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
    if let (Some(pg), Some(cipher)) = (&cloud_pg, shared_vault_cipher) {
        let adapter = Arc::new(PgScopedSecretAdapter::new(pg.secret_store(), cipher));
        tracing::info!(
            key_fingerprint = %adapter.key_fingerprint(),
            "attached multi-replica PostgreSQL encrypted secret vault"
        );
        kernel.attach_secret_port(adapter);
    } else {
        if cloud_pg.is_some() {
            tracing::warn!(
                "cloud PostgreSQL mode booting without AGISTACK_VAULT_MASTER_KEY; falling back to pod-local ApplicationCredentialVault (set AGISTACK_VAULT_MASTER_KEY + AGISTACK_REQUIRE_SHARED_VAULT=1 for multi-replica)"
            );
        }
        if let Some(v) = vault.clone() {
            kernel.attach_secret_port(Arc::new(VaultScopedSecretAdapter::new(v)));
        }
    }
    cloud_bootstrap::apply_cubesandbox_env_seeding(
        &kernel,
        &cloud_bootstrap::CubeSandboxEnvConfig::from_process_env(),
    )
    .await;

    // 4. Hydrate initial plugin defaults (lossless migration from legacy SQLite rows if present).
    let local_attachments = Arc::new(SqliteAttachmentAdapter(sqlite.attachments()));
    let attachments_port: Arc<dyn agistack_harness::AttachmentStorePort> = storage
        .attachments
        .unwrap_or_else(|| Arc::clone(&local_attachments) as _);
    let image_resolver: Arc<dyn ImageBlobResolver> = storage
        .image_resolver
        .unwrap_or_else(|| Arc::clone(&local_attachments) as _);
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

    let env_u64 = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    let hitl_park_ms = env_u64("AGISTACK_HITL_INLINE_PARK_MS").unwrap_or(300_000);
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
        max_turn_tokens: env_u64("AGISTACK_MAX_TURN_TOKENS").unwrap_or(0),
        max_turn_cost_micro_usd: env_u64("AGISTACK_MAX_TURN_COST_MICRO_USD").unwrap_or(0),
        max_turn_wall_ms: env_u64("AGISTACK_MAX_TURN_WALL_MS").unwrap_or(0),
        approval_inline_park_timeout_ms: (hitl_park_ms > 0).then_some(hitl_park_ms),
        subagent_wall_timeout_ms: env_u64("AGISTACK_SUBAGENT_WALL_TIMEOUT_MS").unwrap_or(0),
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
    .with_attachments(attachments_port)
    .with_audit_persistence(
        storage
            .audit_persistence
            .unwrap_or_else(|| Arc::new(SqliteAuditAdapter(state_store.clone()))),
    )?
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
    let builder = governance_wiring::maybe_attach_turn_quota(builder, cloud_pg.as_ref());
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
    let plugin_manager = PluginManager::new_with_host_version(
        cli.profile.as_str(),
        &cli.data_dir,
        kernel.clone(),
        Arc::clone(&ptc_runtime) as Arc<dyn agistack_runtime::WasmJsExecutorPort>,
        host_contracts_cli::COMPILED_RELEASE_VERSION,
    )?;
    if let Some(ui_lease_backend) = storage.ui_lease_backend {
        plugin_manager.attach_ui_lease_backend(ui_lease_backend);
    }
    plugin_manager.enforce_package_trust();
    session_document::register(
        &plugin_manager,
        storage.plugin_documents.clone(),
        Some(current_identity),
    )?;
    if let Some(dir) = &cli.local_market_dir {
        plugin_manager.market().enable_local_dir(dir)?;
    }
    let sweeper_harness = Arc::clone(&harness);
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
        tunnel_relay: storage.tunnel_relay,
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
    if cli.profile == HostProfile::Desktop && desktop_ipc_secret.is_some() {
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
        HostProfile::Headless => headless::run_headless(&cli, &kernel).await?,
        HostProfile::Acp => run_acp_stdio_via_kernel(&kernel).await?,
        HostProfile::Desktop | HostProfile::Cloud => {
            let bind_addr = bind_addr.expect("bind address validated for HTTP profiles");
            if let Some(cfg) = auth_bootstrap::resolve_bootstrap_admin_config(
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

            let cors_origins = resolve_cors_origins(
                &profile_cfg.host.cors_origins,
                std::env::var("AGISTACK_CORS_ORIGINS").ok().as_deref(),
            );
            let shutdown_token = agistack_api::state::ShutdownSignal::new();
            let _sweeper_handle = sweeper_harness.spawn_idle_sweeper(
                std::time::Duration::from_secs(60),
                shutdown_token.subscribe(),
            );
            let drain_harness = Arc::clone(&sweeper_harness);
            let mut drain_shutdown = shutdown_token.subscribe();
            tokio::spawn(async move {
                let _ = drain_shutdown.changed().await;
                let _ = drain_harness.evict_idle_slots().await;
            });
            let mut state = ApiState::new(
                cli.profile.as_str(),
                kernel.clone(),
                Arc::clone(&plugin_manager),
                identity,
            )
            .with_cors_origins(cors_origins)
            .with_shutdown_token(shutdown_token.clone());
            if let Some(ws_backend) = storage.ws_ticket_backend {
                state.ws_tickets = state.ws_tickets.with_backend(ws_backend);
            }
            if let Some(asset_backend) = storage.asset_ticket_backend {
                state = state.with_asset_ticket_backend(asset_backend);
            }
            if let Some(readiness) = storage.readiness_check {
                state = state.with_readiness_check(readiness);
            }
            if let Some(ref pg) = cloud_pg {
                state = state
                    .with_deterministic_plugin_generations(true)
                    .with_require_plugin_bootstrap_ready(!skip_first_boot)
                    .with_governance_guard(governance_wiring::PgTenantGovernanceGuard::from_pg(pg));
            }
            state.project_id = project_id;
            if let Some(policy) = cloud_network_policy {
                state.network_policy = policy;
            } else {
                state
                    .network_policy
                    .load_from_storage(&kernel, cli.profile.as_str())
                    .await;
            }

            if let Some(secret) = desktop_ipc_secret {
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
                if auth_bootstrap::is_strong_jwt_secret(secret) {
                    state = state.with_jwt_secret(secret.as_bytes().to_vec());
                }
            }

            let static_web = cli.web_dist.or_else(|| {
                let candidate = Path::new("apps/web/dist");
                candidate.exists().then(|| candidate.to_path_buf())
            });
            let app = build_router(state.clone(), static_web);
            let listener = tokio::net::TcpListener::bind(bind_addr).await?;
            let actual_addr = listener.local_addr()?;
            let metrics_listener = match metrics_bind_addr {
                Some(addr) => Some(tokio::net::TcpListener::bind(addr).await?),
                None => None,
            };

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

            let drain_cfg = cloud_bootstrap::resolve_shutdown_drain_config(
                cli.profile,
                bind_addr,
                desktop_watchdog.is_some(),
                std::env::var("AGISTACK_SHUTDOWN_PRE_DRAIN_SECS")
                    .ok()
                    .as_deref(),
                std::env::var("AGISTACK_SHUTDOWN_DRAIN_CAP_SECS")
                    .ok()
                    .as_deref(),
            );
            cloud_bootstrap::serve_http_with_drain(
                listener,
                app,
                state,
                metrics_listener,
                shutdown_token,
                desktop_watchdog.clone(),
                drain_cfg,
            )
            .await?;
        }
    }

    if desktop_watchdog
        .as_ref()
        .is_some_and(desktop_watchdog::ParentDeathWatchdog::is_triggered)
    {
        if tokio::time::timeout(std::time::Duration::from_secs(1), kernel.dispose())
            .await
            .is_err()
        {
            tracing::warn!("desktop shutdown kernel disposal cap (1s) reached; exiting");
        }
    } else {
        kernel.dispose().await;
    }
    Ok(())
}

#[cfg(test)]
#[path = "main_tests.rs"]
mod tests;
