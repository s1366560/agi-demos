mod llm_tool_contracts;
mod plan_tool_contract;
#[cfg(test)]
mod profile_tests;
#[cfg(test)]
mod tool_contract_tests;
mod visual_input_llm;
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering},
        Arc, Mutex, OnceLock,
    },
};

use agistack_adapters_browser::host::BrowserToolHost;
use agistack_adapters_device::SqliteCheckpointStore;
use agistack_adapters_http_llm::{AnthropicLlm, HttpLlm};
use agistack_adapters_local_tools::LocalToolHost;
use agistack_adapters_mem::SystemClock;
use agistack_core::{
    agent::{
        react::{ReActControl, ReActEngine, ReActObserver, RunDirective, SteeringInstruction},
        types::{AgentAction, HitlKind, Role, SessionState, SessionStatus, TranscriptEntry},
    },
    model::{Episode, Memory},
    ports::{
        CheckpointStore, CoreError, CoreResult, LlmPort, MemoryDraft, RelationshipDraft, ToolHost,
    },
};
use async_trait::async_trait;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Extension, Path, Query, State,
    },
    http::{
        header::{AUTHORIZATION, CONTENT_TYPE},
        HeaderMap, HeaderName, HeaderValue, Method, StatusCode,
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use chrono::{Duration as ChronoDuration, Utc};
use futures_util::{SinkExt, StreamExt};
use serde::{de::Visitor, Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::broadcast};
use tower_http::cors::{AllowOrigin, CorsLayer};
use url::{Host, Url};
use uuid::Uuid;

use crate::application_vault::ApplicationCredentialVault;
use crate::sidecar_profile::SidecarProfile;

#[cfg(test)]
use agistack_core::model::Entity;

mod agent_continuation_v2;
mod agent_stop;
mod auth_context;
mod auth_routes;
mod browser_grant_routes;
mod checkpoint_authority;
mod harness_v2;
mod harness_v2_routes;
#[cfg(test)]
mod harness_v2_tests;
mod my_work_routes;
mod provider_validation_helpers;
mod sidecar_seams_v2;
use auth_routes::*;
use browser_grant_routes::*;
use checkpoint_authority::*;
use my_work_routes::*;
use provider_validation_helpers::*;
mod authority_store;
mod authorized_tool_host;
mod automation;
mod automation_dispatcher;
mod automation_dispatcher_schema;
#[cfg(test)]
mod automation_dispatcher_tests;
mod automation_executor;
mod automation_hitl;
mod automation_hitl_reservation;
#[cfg(test)]
mod automation_hitl_tests;
mod automation_ledger_support;
mod automation_schedule;
mod automation_schedule_dispatcher;
mod automation_store;
mod automation_worker;
#[cfg(test)]
mod automation_worker_tests;
mod browser_auth;
mod browser_auth_routes;
pub(crate) mod browser_bridge;
mod browser_caller;
pub(crate) mod browser_cdp;
mod browser_context;
mod browser_preferences;
mod browser_run_tool_host;
mod changes;
mod composer_context;
mod computer_use_v2;
mod conversation_history;
mod conversation_llm_route;
mod cua_repl;
mod device_mcp;
mod device_plugins;
pub(crate) mod execution_authority;
mod execution_profile;
mod execution_selection;
mod execution_selection_patch;
mod fan_out_tool_host;
mod hitl_model_response;
mod knowledge_authority_v2;
#[cfg(feature = "legacy-business")]
mod legacy_http;
mod local_feature_authority_v2;
mod local_history_retirement;
mod local_plugin_instances_v2;
mod local_plugin_routes_v2;
mod local_plugin_tool_host_v2;
#[cfg(all(test, feature = "legacy-business"))]
mod local_route_parity_tests;
mod local_run_upload_command;
#[cfg(all(test, feature = "legacy-business"))]
mod managed_resource_tests;
mod mcp_agent_tool_host;
mod mcp_app_automation;
#[cfg(feature = "legacy-business")]
mod mcp_app_static;
#[cfg(test)]
mod mcp_remote_transport_tests;
mod mcp_supervisor;
#[cfg(test)]
mod mcp_supervisor_tests;
mod message_display;
mod model_request_replay_v2;
mod signed_project_http;
#[cfg(test)]
#[path = "../../../../../crates/plugin-host/tests/support/signed_wasm_runtime.rs"]
mod signed_wasm_fixture;
mod workspace_read;
#[cfg(feature = "legacy-business")]
use legacy_http::*;
#[cfg_attr(not(feature = "legacy-business"), path = "package_mcp_contract.rs")]
mod parity_routes;
mod platform_plugin_authority_v2;
mod platform_plugin_marketplace_v2;
mod platform_plugin_route_admission_v2;
#[cfg(test)]
mod platform_plugin_route_admission_v2_tests;
mod platform_plugin_sync_v2;
mod plugin_marketplace_v3;
pub(crate) use platform_plugin_sync_v2::{
    PlatformPluginAuthorityModeV2, PlatformPluginControlPlaneReconcilerV2,
};
mod approval_config;
mod llm_request_timeout;
mod provider_audio_declaration;
mod provider_credentials;
mod provider_embedding_declaration;
mod provider_management;
mod provider_probe;
mod provider_usage_store;
mod resource_registry;
mod run_control;
mod run_owner_control;
mod runtime_config_patch;
pub(crate) use runtime_config_patch::LocalRuntimeConfigPatch;
mod agent_boundary_v2;
mod audio_sessions;
mod local_tool_control;
mod search_projection;
mod session_projection;
mod session_store;
mod skill_discovery_tool_host;
mod steering;
mod subagent_agent_tool_host;
mod subagent_control;
mod subagent_runtime;
mod subagent_scope;
mod task_session;
#[cfg(all(test, feature = "legacy-business"))]
mod terminal_generation_v2_tests;
mod terminal_pty_v2;
mod timeline_presentation;
mod tool_authority;
mod tool_result_events_v2;
mod workspace_core_bridge;
mod workspace_task_run;
mod workspace_terminal_recovery;
mod worktree;

const RECOVERED_CHECKPOINT_AUTHORITY_ERROR: &str =
    "recovered checkpoint authority does not match the current run";
const CHECKPOINT_TERMINALIZATION_RECOVERY_ERROR_PREFIX: &str =
    "authoritative checkpoint terminalization failed; checkpoint quarantined";
const CHECKPOINT_CONTROL_AUTHORITY_ERROR: &str =
    "checkpoint authority does not match the requested run";
const DEFAULT_TIMELINE_LIMIT: i64 = 50;
const MAX_TIMELINE_LIMIT: i64 = 500;

use auth_context::{AuthContextError, AuthenticatedContext, ContextSwitchRequest};
use authority_store::{
    credential_fill_once_key, full_cdp_once_key, BrowserCapabilityDecision, BrowserCapabilityGrant,
    BrowserOriginDecision, BrowserOriginGrant, BrowserSiteCredential, DesktopArtifactStatus,
    DesktopArtifactVersion, DesktopAuthorityError, DesktopExecutionEnvironment,
    DesktopExecutionEnvironmentKind, DesktopHitlRequest, DesktopHitlStatus,
    DesktopPermissionProfile, DesktopRun, DesktopRunStatus, WorkspaceToolGrant,
    BROWSER_CREDENTIAL_FILL_TARGET_KIND, BROWSER_FULL_CDP_TARGET_KIND, BROWSER_ORIGIN_TARGET_KIND,
    FULL_CDP_CAPABILITY, HITL_PENDING_AUTHORITY_REVISION,
};
use authorized_tool_host::{AuthorizedRunToolHost, RunOnceToolPermissions};
use changes::{ChangeLineKind, ChangeSnapshot, ChangeSnapshotStatus, GitChangesInspector};
use composer_context::{validate_composer_context_items, ComposerContextItem, ComposerContextKind};
use conversation_llm_route::{normalized_conversation_llm_route, workload_role_for_capability};
use mcp_supervisor::{McpSupervisor, SupervisorLimits};
use platform_plugin_authority_v2::{
    ActivePlatformPluginGenerationLeaseV2, PlatformPluginAvailabilityV2Error,
    PlatformPluginGenerationAcquireV2Error,
};
use platform_plugin_route_admission_v2::PlatformPluginRouteAdmissionV2;
#[cfg(test)]
use provider_credentials::ProviderCredentialStore;
use provider_credentials::{
    provider_credential_binding_digest, ProviderCredentialBroker, ProviderCredentialStoreError,
};
use provider_management::{create_llm_provider, delete_llm_provider, update_llm_provider};
use provider_probe::{ProviderProbeOutcome, ProviderProbeRequest, ProviderProbeService};
use provider_usage_store::ProviderUsageRecord;
use resource_registry::{
    ManagedResourceKind, ManagedResourceMutationCommand, ManagedResourceMutationOperation,
    ResourceRegistryError,
};
use session_store::{
    DesktopClientTurnClaimError, DesktopSessionStore, DesktopTimelineCursor, DesktopTimelinePage,
    HitlResponseCommit, HitlResponseCommitError, HitlResponseCommitOutcome,
    LlmProviderCreateReceiptError,
};
use steering::{ChangeReferenceSide, RunInputDelivery, RunInputReference, RunInputStatus};
use worktree::WorktreeManager;

#[derive(Clone)]
pub struct LocalRuntimeService {
    state: Arc<LocalRuntimeState>,
    api_base_url: String,
}

impl LocalRuntimeService {
    pub async fn start(
        app_data_dir: PathBuf,
        workspace_root: PathBuf,
        credential_vault: ApplicationCredentialVault,
        local_knowledge_acceptance: Option<
            crate::local_knowledge_acceptance::LocalKnowledgeAcceptance,
        >,
        profile: SidecarProfile,
    ) -> Result<Self, String> {
        if let Some(qualification) = &local_knowledge_acceptance {
            qualification.require_current(&app_data_dir, &workspace_root)?;
        }
        std::fs::create_dir_all(&app_data_dir).map_err(|error| error.to_string())?;
        std::fs::create_dir_all(&workspace_root).map_err(|error| error.to_string())?;
        let checkpoint_path = app_data_dir.join("agistack-local-agent-checkpoints.db");
        let session_store_path = app_data_dir.join("agistack-desktop-sessions.db");
        let checkpoints = Arc::new(
            SqliteCheckpointStore::open(&checkpoint_path.to_string_lossy())
                .map_err(|error| error.to_string())?,
        );
        let tool_host = LocalToolHost::new(&workspace_root).map_err(|error| error.to_string())?;
        let api_token = generate_capability_token();
        let session_store = DesktopSessionStore::open(&session_store_path)?;
        // Browser action audit retention: one sweep on startup drops rows
        // older than 30 days. Best-effort — a sweep failure never blocks
        // startup.
        let audit_cutoff = Utc::now().timestamp_millis() - 30 * 24 * 60 * 60 * 1_000;
        if let Err(error) = session_store.delete_browser_action_audit_older_than(audit_cutoff) {
            eprintln!("failed to sweep expired browser action audit rows: {error}");
        }
        let speech_credential_vault = credential_vault.clone();
        let mcp_credential_vault = credential_vault.clone();
        let provider_credentials =
            ProviderCredentialBroker::native(credential_vault, session_store.installation_id())
                .map_err(|error| error.to_string())?;
        let mut state = LocalRuntimeState::new_with_provider_credentials(
            workspace_root,
            tool_host,
            checkpoints,
            api_token,
            session_store,
            provider_credentials,
        )?;
        state.profile = profile;
        *state
            .audio_sessions
            .vault
            .lock()
            .map_err(|_| "speech_vault_unavailable")? = Some(speech_credential_vault);
        state.app_data_dir = Some(app_data_dir.clone());
        let harness_v2_db = app_data_dir.join("agistack-session-surface-v2.db");
        let durable_harness = harness_v2::SidecarHarnessV2::open(
            &harness_v2_db,
            "local-tenant",
            "local-project",
            "local-account",
            state.events.clone(),
        )
        .map_err(|error| error.to_string())?;
        *state
            .harness_v2
            .lock()
            .map_err(|_| "harness_v2_lock_poisoned")? = Arc::new(durable_harness);
        state.local_knowledge_acceptance = local_knowledge_acceptance;
        if profile != SidecarProfile::PackageHost {
            state
                .config
                .lock()
                .expect("local runtime config")
                .browser_bridge = browser_preferences::load(&app_data_dir)?;
        }
        let state = Arc::new(state);
        if profile != SidecarProfile::PackageHost {
            if crate::workspace_core_cutover::load_cutover_marker(
                &app_data_dir.join("workspace-core"),
            )
            .await?
            .is_some_and(|marker| marker.state.is_cutover())
            {
                workspace_core_bridge::mark_workspace_core_cutover(&state);
            }
            state
                .mcp_supervisor
                .install_credential_vault(mcp_credential_vault)
                .map_err(|error| error.to_string())?;
            state
                .mcp_supervisor
                .prepare_startup_recovery()
                .map_err(|error| error.to_string())?;
        }
        if profile == SidecarProfile::Compat {
            plugin_marketplace_v3::recover(&state)?;
            state.reconcile_recovered_runs_from_checkpoints().await?;
            state.start_automation_worker_with_config(
                automation_worker::AutomationWorkerConfig::local_default(),
            )?;
        }
        let app = local_router(Arc::clone(&state));
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| error.to_string())?;
        let addr = listener.local_addr().map_err(|error| error.to_string())?;
        let api_base_url = format!("http://{addr}");
        if profile != SidecarProfile::PackageHost {
            state.reconcile_browser_bridge(
                &state
                    .config
                    .lock()
                    .expect("local runtime config")
                    .browser_bridge,
                &api_base_url,
            )?;
            state
                .mcp_supervisor
                .recover_all_enabled()
                .await
                .map_err(|error| error.to_string())?;
        }
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                eprintln!("agistack local runtime stopped: {error}");
            }
        });
        Ok(Self {
            state,
            api_base_url,
        })
    }

    pub(crate) async fn shutdown(&self) {
        self.state.cua_repl.shutdown();
        self.state.computer_use.begin_shutdown();
        self.state.computer_use.shutdown(&self.state).await;
        self.state.stop_automation_worker().await;
        self.state.stop_browser_bridge();
    }

    pub(crate) async fn computer_use_manage_v2(
        &self,
        broker: &crate::trusted_session::TrustedSessionBroker,
        input: Value,
    ) -> Result<Value, String> {
        computer_use_v2::native_operation(&self.state, broker, input).await
    }
    pub(crate) async fn device_plugin_manage_v2(
        &self,
        broker: &crate::trusted_session::TrustedSessionBroker,
        input: Value,
    ) -> Result<Value, String> {
        device_plugins::operation(&self.state, broker, input).await
    }
    pub(crate) async fn device_mcp_manage_v2(
        &self,
        broker: &crate::trusted_session::TrustedSessionBroker,
        input: Value,
    ) -> Result<Value, String> {
        device_mcp::native_operation(&self.state, broker, input).await
    }
    pub(crate) fn subscribe_computer_use_input(
        &self,
    ) -> tokio::sync::watch::Receiver<std::collections::BTreeMap<String, Value>> {
        self.state.computer_use.input_events.subscribe()
    }
    pub(crate) async fn computer_use_cloud_v2(
        &self,
        broker: &crate::trusted_session::TrustedSessionBroker,
        input: Value,
    ) -> Result<Value, String> {
        computer_use_v2::cloud::operation(&self.state, broker, input).await
    }

    pub(crate) fn install_workspace_core_authority(
        &self,
        core_api_base_url: String,
        service_token: String,
        agent_registry_token: String,
        provider_webhook_token: String,
        provider_event_token: String,
    ) -> Result<u64, String> {
        workspace_core_bridge::install_authority(
            &self.state,
            core_api_base_url,
            service_token,
            agent_registry_token,
            provider_webhook_token,
            provider_event_token,
        )
    }

    pub(crate) fn clear_workspace_core_authority(&self, generation: u64) {
        workspace_core_bridge::clear_authority(&self.state, generation);
    }

    pub(crate) fn mark_workspace_core_cutover(&self) {
        workspace_core_bridge::mark_workspace_core_cutover(&self.state);
    }

    pub(crate) async fn replay_workspace_core_terminal_callbacks(&self) -> Result<usize, String> {
        workspace_core_bridge::replay_pending_terminal_callbacks(Arc::clone(&self.state)).await
    }

    pub(crate) async fn resume_workspace_task_runs(&self) -> Result<usize, String> {
        workspace_core_bridge::resume_recovered_workspace_task_runs(Arc::clone(&self.state)).await
    }

    pub(crate) fn retire_local_workspace_history(
        &self,
        cloud_history_ready: bool,
    ) -> Result<serde_json::Value, String> {
        let data_directory = self
            .state
            .app_data_dir
            .clone()
            .ok_or_else(|| "local_history_data_directory_unavailable".to_string())?;
        let connection = self.state.session_store.connection()?;
        local_history_retirement::retire_local_workspace_history(
            &connection,
            &data_directory,
            cloud_history_ready,
        )
    }

    pub(crate) fn purge_legacy_local_login_residue(&self) -> Result<bool, String> {
        self.state.session_store.purge_legacy_local_login_residue()
    }

    /// Dev/diagnostic hook: forward a raw JSON-RPC request to the connected
    /// browser bridge broker (used by the bridge smoke test).
    pub(crate) async fn browser_bridge_dev_call(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let server = {
            let runtime = self
                .state
                .browser_bridge
                .lock()
                .expect("browser bridge runtime");
            let bridge = runtime
                .as_ref()
                .filter(|bridge| bridge.broker_connected())
                .ok_or_else(|| "browser bridge broker is not connected".to_string())?;
            bridge.server()
        };
        server
            .request(method, params)
            .await
            .map_err(|error| error.to_string())
    }

    pub fn status(&self) -> LocalRuntimeStatus {
        let config = self
            .state
            .config
            .lock()
            .expect("local runtime config")
            .clone();
        let mut runtime_providers = {
            let runtime = self
                .state
                .provider_runtime
                .lock()
                .expect("provider runtime state");
            runtime
                .selections
                .iter()
                .filter_map(|(tenant_id, provider_id)| {
                    let key = ProviderRuntimeKey {
                        tenant_id: tenant_id.clone(),
                        provider_id: provider_id.clone(),
                    };
                    runtime
                        .bindings
                        .get(&key)
                        .map(|binding| RuntimeProviderProjection {
                            tenant_id: tenant_id.clone(),
                            provider_id: provider_id.clone(),
                            provider_type: binding.provider_type.clone(),
                            model: binding.model.clone(),
                            credential_configured: binding.auth_method == "none"
                                || runtime.credentials.contains_key(&key),
                        })
                })
                .collect::<Vec<_>>()
        };
        runtime_providers.sort_by(|left, right| {
            (&left.tenant_id, &left.provider_id).cmp(&(&right.tenant_id, &right.provider_id))
        });
        let workspace_root = self
            .state
            .workspace_root
            .lock()
            .expect("local workspace root")
            .to_string_lossy()
            .to_string();
        let tools = self
            .state
            .tool_host
            .lock()
            .expect("local tool host")
            .list_tools();
        LocalRuntimeStatus {
            running: true,
            api_base_url: self.api_base_url.clone(),
            api_token: self.state.api_token.clone(),
            workspace_root,
            tool_count: tools.len(),
            tools,
            runtime_providers,
            browser_bridge: self.state.browser_bridge_status(&config.browser_bridge),
            config,
        }
    }

    pub(crate) async fn start_platform_plugin_control_plane_v2(
        &self,
        trusted_sessions: crate::trusted_session::TrustedSessionBroker,
        plugin_data_plane_credentials_v2: crate::plugin_data_plane_credential_v2::PluginDataPlaneCredentialBrokerV2,
    ) -> Result<platform_plugin_sync_v2::PlatformPluginControlPlaneReconcilerV2, String> {
        self.state
            .platform_plugin_authority_v2
            .install_trusted_sessions(trusted_sessions.clone());
        platform_plugin_sync_v2::PlatformPluginControlPlaneReconcilerV2::start(
            Arc::clone(&self.state),
            plugin_data_plane_credentials_v2,
        )
        .await
    }

    pub(crate) async fn renderer_distribution_current_v2(
        &self,
    ) -> Option<platform_plugin_authority_v2::PlatformPluginRendererDistributionV2> {
        self.state
            .platform_plugin_authority_v2
            .renderer_distribution_current()
            .await
    }

    pub(crate) fn configure(
        &self,
        config: LocalRuntimeConfigPatch,
    ) -> Result<LocalRuntimeStatus, String> {
        if self.state.profile == SidecarProfile::PackageHost && !config.is_workspace_only() {
            return Err("local runtime configuration is invalid".into());
        }
        self.state.configure(config, &self.api_base_url)?;
        Ok(self.status())
    }
}

impl LocalRuntimeState {
    fn configure(
        &self,
        patch: impl Into<LocalRuntimeConfigPatch>,
        api_base_url: &str,
    ) -> Result<(), String> {
        // Merge and apply as one operation: independent workspace and bridge
        // updates must not restore a value read before another update settled.
        let _update = self
            .config_update
            .lock()
            .expect("local runtime config update");
        let current = self.config.lock().expect("local runtime config").clone();
        let previous_browser = current.browser_bridge.clone();
        let mut config = patch.into().apply_to(current);
        config.browser_bridge.validate()?;
        let prepared = self
            .app_data_dir
            .as_deref()
            .filter(|_| previous_browser != config.browser_bridge)
            .map(|root| browser_preferences::Prepared::new(root, &config.browser_bridge))
            .transpose()?;
        if !config.workspace_root.trim().is_empty() {
            let root = PathBuf::from(config.workspace_root.trim());
            if let Some(qualification) = &self.local_knowledge_acceptance {
                qualification.require_current(
                    self.app_data_dir
                        .as_deref()
                        .ok_or("local acceptance data root missing")?,
                    &root,
                )?;
            }
            std::fs::create_dir_all(&root).map_err(|error| error.to_string())?;
            let root = root.canonicalize().map_err(|error| error.to_string())?;
            let host = LocalToolHost::new(&root).map_err(|error| error.to_string())?;
            config.workspace_root = root.to_string_lossy().to_string();
            *self.workspace_root.lock().expect("local workspace root") = root;
            *self.tool_host.lock().expect("local tool host") = host;
        }
        self.reconcile_browser_bridge(&config.browser_bridge, api_base_url)?;
        if let Some(prepared) = prepared {
            if let Err(error) = prepared.commit() {
                if self
                    .reconcile_browser_bridge(&previous_browser, api_base_url)
                    .is_err()
                {
                    self.stop_browser_bridge();
                }
                return Err(error);
            }
        }
        let mut current = self.config.lock().expect("local runtime config");
        *current = config;
        Ok(())
    }

    /// Start/stop the browser bridge so the running service matches `config`.
    /// Every (re)start regenerates the token and rewrites the registry file.
    /// The side-panel session minter rides along so the bridge can answer
    /// broker-initiated `getSidePanelSession` requests.
    fn reconcile_browser_bridge(
        &self,
        config: &browser_bridge::BrowserBridgeConfig,
        api_base_url: &str,
    ) -> Result<(), String> {
        let minter = || {
            browser_bridge::SidePanelSessionMinter::new(
                api_base_url.to_string(),
                self.api_token.clone(),
                self.session_store.clone(),
            )
        };
        let mut slot = self.browser_bridge.lock().expect("browser bridge runtime");
        match (config.enabled, slot.take()) {
            (true, Some(current)) => {
                if current.matches(config) {
                    *slot = Some(current);
                } else {
                    current.stop();
                    *slot = Some(browser_bridge::BrowserBridgeRuntime::start(
                        config,
                        Some(minter()),
                    )?);
                }
            }
            (true, None) => {
                *slot = Some(browser_bridge::BrowserBridgeRuntime::start(
                    config,
                    Some(minter()),
                )?);
            }
            (false, Some(runtime)) => runtime.stop(),
            (false, None) => {}
        }
        Ok(())
    }

    fn stop_browser_bridge(&self) {
        if let Some(runtime) = self
            .browser_bridge
            .lock()
            .expect("browser bridge runtime")
            .take()
        {
            runtime.stop();
        }
    }

    fn browser_bridge_status(
        &self,
        config: &browser_bridge::BrowserBridgeConfig,
    ) -> browser_bridge::BrowserBridgeStatus {
        let runtime = self.browser_bridge.lock().expect("browser bridge runtime");
        let connected_extension = runtime
            .as_ref()
            .and_then(|runtime| runtime.extension_identity());
        browser_bridge::BrowserBridgeStatus {
            enabled: config.enabled,
            port: runtime
                .as_ref()
                .map_or(config.port, |runtime| runtime.port()),
            broker_connected: runtime
                .as_ref()
                .is_some_and(|runtime| runtime.broker_connected()),
            connected_backends: runtime
                .as_ref()
                .map(|runtime| runtime.connected_backends())
                .unwrap_or_default(),
            browser_instances: runtime
                .as_ref()
                .map(|runtime| runtime.browser_instances())
                .unwrap_or_default(),
            cdp_endpoints: runtime
                .as_ref()
                .map(|runtime| runtime.cdp_statuses())
                .unwrap_or_default(),
            extension_ids: config.extension_ids.clone(),
            extension_id: connected_extension
                .as_ref()
                .map(|(extension_id, _)| extension_id.clone())
                .or_else(|| config.extension_ids.first().cloned()),
            extension_version: connected_extension.and_then(|(_, version)| version),
        }
    }

    /// The concrete browser tool host while the bridge is enabled *and* a
    /// broker is connected; `None` otherwise, so browser tools never reach
    /// the engine when the extension is offline. The concrete type is
    /// exposed (not `Arc<dyn ToolHost>`) so the run wrapper can drive the
    /// inherent `current_url` / `turn_ended` helpers.
    fn connected_browser_tool_host(
        &self,
    ) -> Option<Arc<BrowserToolHost<browser_bridge::BrowserBridgeEndpoint>>> {
        self.browser_bridge
            .lock()
            .expect("browser bridge runtime")
            .as_ref()
            .filter(|runtime| !runtime.connected_backends().is_empty())
            .map(|runtime| runtime.browser_tool_host())
    }

    /// Turn-end cleanup for a run that reached a terminal status: ship the
    /// run's tab leases to the extension (`turn_ended`, best-effort) and drop
    /// the run's once-consent cache entries. No-op for non-terminal statuses
    /// and while the bridge is offline.
    async fn browser_run_cleanup(&self, run_id: &str, status: DesktopRunStatus) {
        if !status.is_terminal() {
            return;
        }
        if status != DesktopRunStatus::Completed {
            self.cua_repl.cancel_run(run_id);
        }
        self.clear_run_capabilities(run_id);
        self.run_owners
            .lock()
            .expect("local run owners")
            .retain(|_, owner| owner.run_id.as_deref() != Some(run_id));
        self.computer_use.stop_run(self, run_id).await;
        if let Some(host) = self.connected_browser_tool_host() {
            host.turn_ended(run_id).await;
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalRuntimeConfig {
    #[serde(default)]
    pub workspace_root: String,
    #[serde(default)]
    pub browser_bridge: browser_bridge::BrowserBridgeConfig,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RuntimeProviderProjection {
    pub tenant_id: String,
    pub provider_id: String,
    pub provider_type: String,
    pub model: String,
    pub credential_configured: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct LocalRuntimeStatus {
    pub running: bool,
    pub api_base_url: String,
    pub api_token: String,
    pub workspace_root: String,
    pub tool_count: usize,
    pub tools: Vec<String>,
    pub config: LocalRuntimeConfig,
    pub runtime_providers: Vec<RuntimeProviderProjection>,
    pub browser_bridge: browser_bridge::BrowserBridgeStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ConversationRunMode {
    #[default]
    Plan,
    Build,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConversationCapabilityMode {
    Work,
    Code,
    #[default]
    Unavailable,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LocalConversation {
    id: String,
    project_id: String,
    tenant_id: String,
    title: String,
    workspace_id: Option<String>,
    #[serde(default)]
    capability_mode: ConversationCapabilityMode,
    #[serde(default)]
    current_mode: ConversationRunMode,
    created_at: String,
    updated_at: String,
}

const LOCAL_DEMO_PRIMARY_CONVERSATION_ID: &str = "local-demo-flaky-data-pipeline-test";
const LOCAL_DEMO_CONVERSATION_IDS: &[&str] = &[
    LOCAL_DEMO_PRIMARY_CONVERSATION_ID,
    "local-demo-auth-middleware-review",
    "local-demo-task-search-shortcuts",
    "local-demo-agent-sdk-upgrade",
];

fn is_local_demo_conversation(conversation_id: &str) -> bool {
    LOCAL_DEMO_CONVERSATION_IDS.contains(&conversation_id)
}

const PLAN_MODE_TOOL_NAMES: &[&str] = &[
    "knowledge_search",
    "knowledge_source",
    "read",
    "batch_read",
    "glob",
    "grep",
    "list",
    "list_artifacts",
    "ast_parse",
    "ast_find_symbols",
    "ast_extract_function",
    "ast_get_imports",
    "find_definition",
    "find_references",
    "call_graph",
    "dependency_graph",
    "preview_edit",
    "git_diff",
    "git_log",
    "browser_list_tabs",
    "browser_snapshot",
    "browser_screenshot",
    "browser_console_logs",
];
const SUBMIT_PLAN_TOOL_NAME: &str = "submit_plan";

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SubmitPlanInput {
    Tasks { tasks: Vec<SubmitPlanTaskInput> },
    Steps { steps: Vec<SubmitPlanStepInput> },
    Plan { plan: SubmitPlanBodyInput },
}

#[derive(Debug, Deserialize)]
struct SubmitPlanTaskInput {
    content: String,
    priority: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubmitPlanStepInput {
    description: String,
    priority: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubmitPlanBodyInput {
    steps: Vec<SubmitPlanStepInput>,
}

impl SubmitPlanInput {
    fn into_tasks(self) -> Vec<SubmitPlanTaskInput> {
        match self {
            Self::Tasks { tasks } => tasks,
            Self::Steps { steps }
            | Self::Plan {
                plan: SubmitPlanBodyInput { steps },
            } => steps
                .into_iter()
                .map(|step| SubmitPlanTaskInput {
                    content: step.description,
                    priority: step.priority,
                })
                .collect(),
        }
    }
}

#[derive(Clone)]
struct PlanModeToolHost {
    inner: Arc<dyn ToolHost>,
    session_store: DesktopSessionStore,
    conversation_id: String,
    dynamic_reads: BTreeSet<String>,
}

impl PlanModeToolHost {
    fn new(
        inner: Arc<dyn ToolHost>,
        session_store: DesktopSessionStore,
        conversation_id: String,
    ) -> Self {
        Self {
            inner,
            session_store,
            conversation_id,
            dynamic_reads: BTreeSet::new(),
        }
    }

    fn with_dynamic_metadata(
        mut self,
        metadata: &std::collections::BTreeMap<String, tool_authority::ToolMetadata>,
    ) -> Self {
        self.dynamic_reads = metadata
            .iter()
            .filter(|(name, item)| {
                item.name == **name && item.effect == tool_authority::ToolEffect::Read
            })
            .map(|(name, _)| name.clone())
            .collect();
        self
    }

    fn is_allowed(tool: &str) -> bool {
        PLAN_MODE_TOOL_NAMES.contains(&tool) || tool == SUBMIT_PLAN_TOOL_NAME
    }
    fn accepts_tool(&self, tool: &str) -> bool {
        Self::is_allowed(tool)
            || self.dynamic_reads.contains(tool)
            || computer_use_v2::has_read_operation(&*self.inner, tool)
    }

    fn submit_plan(&self, input_json: &str) -> CoreResult<String> {
        let input: SubmitPlanInput = serde_json::from_str(input_json)
            .map_err(|error| CoreError::Tool(format!("invalid submit_plan input: {error}")))?;
        let input_tasks = input.into_tasks();
        if input_tasks.is_empty() {
            return Err(CoreError::Tool(
                "submit_plan requires at least one task".to_string(),
            ));
        }
        if input_tasks.len() > 50 {
            return Err(CoreError::Tool(
                "submit_plan accepts at most 50 tasks".to_string(),
            ));
        }
        let now = now_iso();
        let mut tasks = Vec::with_capacity(input_tasks.len());
        for (index, task) in input_tasks.into_iter().enumerate() {
            let content = task.content.trim();
            if content.is_empty() {
                return Err(CoreError::Tool(format!(
                    "submit_plan task {index} has empty content"
                )));
            }
            let priority = task.priority.as_deref().unwrap_or("medium");
            if !matches!(priority, "high" | "medium" | "low") {
                return Err(CoreError::Tool(format!(
                    "submit_plan task {index} has invalid priority"
                )));
            }
            tasks.push(json!({
                "id": format!("local-plan-task-{}", Uuid::new_v4()),
                "conversation_id": self.conversation_id,
                "content": content,
                "status": "pending",
                "priority": priority,
                "order_index": index,
                "created_at": now,
                "updated_at": now,
            }));
        }
        self.session_store
            .replace_agent_plan_tasks(&self.conversation_id, &tasks)
            .map_err(CoreError::Tool)?;
        serde_json::to_string(&json!({
            "conversation_id": self.conversation_id,
            "tasks": tasks,
            "total_count": tasks.len(),
        }))
        .map_err(|error| CoreError::Tool(error.to_string()))
    }
}

struct LocalRuntimeState {
    profile: SidecarProfile,
    api_token: String,
    workspace_root: Mutex<PathBuf>,
    tool_host: Mutex<LocalToolHost>,
    checkpoints: Arc<dyn CheckpointStore>,
    clock: Arc<SystemClock>,
    config: Mutex<LocalRuntimeConfig>,
    config_update: Mutex<()>,
    provider_runtime: Mutex<ProviderRuntimeState>,
    provider_credentials: ProviderCredentialBroker,
    provider_probe: ProviderProbeService,
    session_store: DesktopSessionStore,
    mcp_supervisor: Arc<McpSupervisor>,
    mcp_app_automation: mcp_app_automation::McpAppAutomationRegistry,
    cua_repl: cua_repl::ReplRuntime,
    event_counter: AtomicU64,
    terminal_sessions: Mutex<HashMap<String, TerminalSessionLease>>,
    agent_runs: Mutex<HashMap<String, ActiveAgentRun>>,
    run_owners: Mutex<HashMap<String, run_owner_control::OwnedExecution>>,
    suspended_agent_operations_v2:
        Mutex<HashMap<String, agent_continuation_v2::SuspendedAgentOperationV2>>,
    subagent_controls: subagent_control::SubagentControls,
    workspace_core_generation: AtomicU64,
    workspace_core_authority: Mutex<Option<Arc<workspace_core_bridge::WorkspaceCoreAuthority>>>,
    platform_plugin_authority_v2: platform_plugin_authority_v2::PlatformPluginAuthorityV2,
    local_plugin_signing_keys:
        Result<Vec<agistack_plugin_host::protocol_v2::signed_archive::TrustedEd25519KeyV2>, String>,
    local_plugin_changes: tokio::sync::Notify,
    local_plugin_activation_error: Mutex<Option<String>>,
    automation_worker: Mutex<Option<automation_worker::AutomationWorkerHandle>>,
    browser_bridge: Mutex<Option<browser_bridge::BrowserBridgeRuntime>>,
    computer_use: computer_use_v2::ComputerUseRuntimeV2,
    audio_sessions: audio_sessions::Runtime,
    browser_once_consents: browser_run_tool_host::BrowserOnceConsents,
    run_once_tool_permissions: RunOnceToolPermissions,
    site_credentials: provider_credentials::SiteCredentialBroker,
    browser_auth: browser_auth::BrowserAuthBroker,
    /// Application data directory (set by `LocalRuntimeService::start`;
    /// `None` in tests). Backs browser screenshot artifact files.
    app_data_dir: Option<PathBuf>,
    local_knowledge_acceptance: Option<crate::local_knowledge_acceptance::LocalKnowledgeAcceptance>,
    #[cfg(test)]
    agent_run_claim_attempts: AtomicU64,
    #[cfg(test)]
    agent_engine_attempts: AtomicU64,
    #[cfg(test)]
    recovery_fork_prepare_attempts: AtomicU64,
    #[cfg(test)]
    mock_llm_enabled: AtomicU8,
    #[cfg(test)]
    test_llm_override: Mutex<Option<Arc<dyn LlmPort>>>,
    harness_v2: Mutex<Arc<harness_v2::SidecarHarnessV2>>,
    events: broadcast::Sender<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct ProviderRuntimeKey {
    tenant_id: String,
    provider_id: String,
}

#[derive(Clone, Debug)]
struct ProviderRuntimeBinding {
    provider_type: String,
    base_url: String,
    model: String,
    auth_method: String,
    audio_input_models: BTreeSet<String>,
    request_timeout: std::time::Duration,
}

#[derive(Clone, Debug)]
struct ProviderProbeSnapshot {
    provider_revision: u64,
    binding_digest: String,
    status: String,
    detail: String,
    last_check: String,
    response_time_ms: u64,
    error_code: Option<String>,
}

#[derive(Clone)]
struct ProviderProbeBindingSnapshot {
    provider_type: String,
    base_url: String,
    auth_method: String,
    binding_digest: String,
}

#[derive(Default)]
struct ProviderRuntimeState {
    bindings: HashMap<ProviderRuntimeKey, ProviderRuntimeBinding>,
    credentials: HashMap<ProviderRuntimeKey, String>,
    configured_credentials: HashSet<ProviderRuntimeKey>,
    selections: HashMap<String, String>,
    probes: HashMap<ProviderRuntimeKey, ProviderProbeSnapshot>,
}

#[derive(Clone)]
struct ActiveAgentRun {
    run_id: Option<String>,
    control: Arc<LocalRunControl>,
}

#[derive(Clone, Debug, Serialize)]
struct TerminalSessionLease {
    session_id: String,
    run_id: String,
    run_revision: u64,
    conversation_id: String,
    project_id: String,
    environment_id: String,
    auth_session_id: String,
    user_id: String,
    context_revision: u64,
    cwd: PathBuf,
    created_at: String,
    expires_at: String,
}

struct LocalRunControl {
    directive: AtomicU8,
    interrupted: tokio::sync::Notify,
    released: AtomicBool,
    release_notification: tokio::sync::Notify,
    session_store: DesktopSessionStore,
    run_id: Option<String>,
    message_id: Mutex<Option<String>>,
}

impl LocalRunControl {
    const CONTINUE: u8 = 0;
    const PAUSE: u8 = 1;
    const CANCEL: u8 = 2;

    fn new(session_store: DesktopSessionStore, run_id: Option<&str>) -> Self {
        Self {
            directive: AtomicU8::new(Self::CONTINUE),
            interrupted: tokio::sync::Notify::new(),
            released: AtomicBool::new(false),
            release_notification: tokio::sync::Notify::new(),
            session_store,
            run_id: run_id.map(ToString::to_string),
            message_id: Mutex::new(None),
        }
    }

    fn request_pause(&self) {
        // Cancellation is final; a racing pause must never restore a revoked run.
        if self
            .directive
            .compare_exchange(
                Self::CONTINUE,
                Self::PAUSE,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            self.interrupted.notify_waiters();
        }
    }

    fn request_cancel(&self) {
        self.directive.store(Self::CANCEL, Ordering::Release);
        self.interrupted.notify_waiters();
    }

    fn mark_released(&self) {
        self.released.store(true, Ordering::Release);
        self.release_notification.notify_waiters();
    }

    async fn wait_until_released(&self) {
        loop {
            let notified = self.release_notification.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.released.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}

#[async_trait]
impl ReActControl for LocalRunControl {
    async fn wait_for_interrupt(&self, _session_id: &str, _round: u64) -> CoreResult<()> {
        loop {
            let notified = self.interrupted.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.directive.load(Ordering::Acquire) != Self::CONTINUE {
                return Ok(());
            }
            notified.await;
        }
    }

    async fn directive(&self, _session_id: &str, _round: u64) -> CoreResult<RunDirective> {
        match self.directive.load(Ordering::Acquire) {
            Self::PAUSE => return Ok(RunDirective::Pause),
            Self::CANCEL => return Ok(RunDirective::Cancel),
            Self::CONTINUE => {}
            _ => return Ok(RunDirective::Cancel),
        }
        let Some(run_id) = self.run_id.as_deref() else {
            return Ok(RunDirective::Continue);
        };
        let pending = self
            .session_store
            .pending_steering(run_id)
            .map_err(CoreError::Tool)?;
        Ok(pending
            .map(|input| {
                let content = input.steering_content();
                RunDirective::Steer(SteeringInstruction {
                    id: input.id,
                    content,
                })
            })
            .unwrap_or(RunDirective::Continue))
    }

    async fn acknowledge_steering(
        &self,
        _session_id: &str,
        instruction_id: &str,
        round: u64,
    ) -> CoreResult<()> {
        self.session_store
            .acknowledge_steering(instruction_id, round, &now_iso())
            .map(|_| ())
            .map_err(CoreError::Tool)
    }
}

impl LocalRuntimeState {
    #[cfg(test)]
    fn new(
        workspace_root: PathBuf,
        tool_host: LocalToolHost,
        checkpoints: Arc<dyn CheckpointStore>,
        api_token: String,
        session_store: DesktopSessionStore,
    ) -> Result<Self, String> {
        let provider_credentials =
            ProviderCredentialBroker::in_memory(session_store.installation_id())
                .map_err(|error| error.to_string())?;
        Self::new_with_provider_credentials(
            workspace_root,
            tool_host,
            checkpoints,
            api_token,
            session_store,
            provider_credentials,
        )
    }

    fn new_with_provider_credentials(
        workspace_root: PathBuf,
        tool_host: LocalToolHost,
        checkpoints: Arc<dyn CheckpointStore>,
        api_token: String,
        session_store: DesktopSessionStore,
        provider_credentials: ProviderCredentialBroker,
    ) -> Result<Self, String> {
        if provider_credentials.installation_id() != session_store.installation_id() {
            return Err(
                "provider credential storage does not match this desktop installation".to_string(),
            );
        }
        let (events, _) = broadcast::channel(256);
        let mut provider_bindings = HashMap::new();
        let mut provider_values = HashMap::new();
        let mut provider_credential_records = Vec::new();
        for (tenant_id, provider) in session_store.list_runtime_provider_connections()? {
            let Some(provider_id) = provider.get("id").and_then(Value::as_str) else {
                continue;
            };
            let key = ProviderRuntimeKey {
                tenant_id,
                provider_id: provider_id.to_string(),
            };
            if let Some(binding_digest) = provider_credential_binding(&provider) {
                let provider_revision = provider
                    .get("revision")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                provider_credential_records.push((key.clone(), provider_revision, binding_digest));
            }
            let Some(binding) = runtime_binding_from_provider(&provider) else {
                continue;
            };
            provider_values.insert(key.clone(), provider);
            provider_bindings.insert(key, binding);
        }
        if let Err(error) =
            provider_credentials.recover_pending(provider_credential_records.iter().map(
                |(key, provider_revision, binding_digest)| {
                    (
                        key.tenant_id.as_str(),
                        key.provider_id.as_str(),
                        *provider_revision,
                        binding_digest.as_str(),
                    )
                },
            ))
        {
            eprintln!("failed to recover pending provider credential cleanup: {error}");
        }
        let mut provider_selections = HashMap::new();
        for (tenant_id, provider_id) in session_store.list_selected_llm_providers()? {
            let key = ProviderRuntimeKey {
                tenant_id: tenant_id.clone(),
                provider_id: provider_id.clone(),
            };
            if provider_bindings.contains_key(&key) {
                provider_selections.insert(tenant_id, provider_id);
            } else {
                session_store.clear_llm_provider_selection_if_matches(&tenant_id, &provider_id)?;
            }
        }
        let mut runtime_credentials = HashMap::new();
        let mut configured_credentials = HashSet::new();
        for (key, provider_revision, binding_digest) in provider_credential_records {
            if let Ok(Some(credential)) = provider_credentials.load(
                &key.tenant_id,
                &key.provider_id,
                provider_revision,
                &binding_digest,
            ) {
                configured_credentials.insert(key.clone());
                if provider_bindings.contains_key(&key) {
                    runtime_credentials.insert(key, credential);
                }
            }
        }
        for (key, provider) in &provider_values {
            if let Some(credential) = resolved_environment_credential(provider) {
                configured_credentials.insert(key.clone());
                if provider_bindings.contains_key(key) {
                    runtime_credentials.insert(key.clone(), credential);
                }
            }
        }
        let mcp_supervisor = Arc::new(McpSupervisor::new(
            session_store.clone(),
            workspace_root.clone(),
            None,
            SupervisorLimits::default(),
        )?);
        let site_credentials = provider_credentials.site_credential_broker();
        let harness_v2 = Arc::new(
            harness_v2::SidecarHarnessV2::open_in_memory(events.clone())
                .map_err(|error| error.to_string())?,
        );
        Ok(Self {
            profile: if cfg!(feature = "legacy-business") {
                SidecarProfile::Compat
            } else {
                SidecarProfile::Full
            },
            api_token,
            workspace_root: Mutex::new(workspace_root),
            tool_host: Mutex::new(tool_host),
            checkpoints,
            clock: Arc::new(SystemClock),
            config: Mutex::new(LocalRuntimeConfig::default()),
            config_update: Mutex::new(()),
            provider_runtime: Mutex::new(ProviderRuntimeState {
                bindings: provider_bindings,
                credentials: runtime_credentials,
                configured_credentials,
                selections: provider_selections,
                probes: HashMap::new(),
            }),
            provider_credentials,
            provider_probe: ProviderProbeService::default(),
            session_store,
            mcp_supervisor,
            mcp_app_automation: Default::default(),
            cua_repl: Default::default(),
            event_counter: AtomicU64::new(1),
            terminal_sessions: Mutex::new(HashMap::new()),
            agent_runs: Mutex::new(HashMap::new()),
            run_owners: Mutex::new(HashMap::new()),
            suspended_agent_operations_v2: Mutex::new(HashMap::new()),
            subagent_controls: subagent_control::SubagentControls::default(),
            workspace_core_generation: AtomicU64::new(0),
            workspace_core_authority: Mutex::new(None),
            platform_plugin_authority_v2:
                platform_plugin_authority_v2::PlatformPluginAuthorityV2::default(),
            local_plugin_signing_keys: crate::local_plugin_packages_v2::trusted_keys(),
            local_plugin_changes: tokio::sync::Notify::new(),
            local_plugin_activation_error: Mutex::new(None),
            automation_worker: Mutex::new(None),
            browser_bridge: Mutex::new(None),
            computer_use: computer_use_v2::ComputerUseRuntimeV2::default(),
            audio_sessions: audio_sessions::Runtime::default(),
            browser_once_consents: browser_run_tool_host::new_browser_once_consents(),
            run_once_tool_permissions: Arc::new(Mutex::new(BTreeSet::new())),
            site_credentials,
            browser_auth: browser_auth::BrowserAuthBroker::default(),
            app_data_dir: None,
            local_knowledge_acceptance: None,
            #[cfg(test)]
            agent_run_claim_attempts: AtomicU64::new(0),
            #[cfg(test)]
            agent_engine_attempts: AtomicU64::new(0),
            #[cfg(test)]
            recovery_fork_prepare_attempts: AtomicU64::new(0),
            #[cfg(test)]
            mock_llm_enabled: AtomicU8::new(0),
            #[cfg(test)]
            test_llm_override: Mutex::new(None),
            harness_v2: Mutex::new(harness_v2),
            events,
        })
    }

    pub(super) fn harness_v2(&self) -> Arc<harness_v2::SidecarHarnessV2> {
        Arc::clone(
            &self
                .harness_v2
                .lock()
                .expect("local runtime harness_v2 lock"),
        )
    }

    fn start_automation_worker_with_config(
        self: &Arc<Self>,
        config: automation_worker::AutomationWorkerConfig,
    ) -> Result<(), String> {
        let mut slot = self
            .automation_worker
            .lock()
            .expect("local automation worker");
        if slot
            .as_ref()
            .is_some_and(automation_worker::AutomationWorkerHandle::is_running)
        {
            return Ok(());
        }
        let executor = Arc::new(automation_executor::LocalAutomationAgentExecutor::new(
            Arc::downgrade(self),
        ));
        let worker = automation_worker::AutomationWorker::new(
            self.session_store.clone(),
            executor,
            Arc::new(automation_dispatcher::SystemAutomationClock),
            config,
        )
        .map_err(|error| error.to_string())?;
        *slot = Some(automation_worker::AutomationWorkerHandle::spawn(worker));
        Ok(())
    }

    async fn stop_automation_worker(&self) {
        let handle = self
            .automation_worker
            .lock()
            .expect("local automation worker")
            .take();
        if let Some(handle) = handle {
            handle.shutdown().await;
        }
    }

    fn automation_worker_running(&self) -> bool {
        self.automation_worker
            .lock()
            .expect("local automation worker")
            .as_ref()
            .is_some_and(automation_worker::AutomationWorkerHandle::is_running)
    }

    async fn automation_runtime_available_for_workspace(
        &self,
        tenant_id: &str,
        project_id: &str,
        workspace_id: &str,
    ) -> bool {
        if !self.automation_worker_running() {
            return false;
        }
        automation_executor::validate_workspace_scope(self, tenant_id, project_id, workspace_id)
            .await
            .is_ok()
            && self
                .automation_agent_authority_for_workspace(tenant_id, project_id, workspace_id)
                .await
    }

    async fn validate_automation_execution_authority(
        &self,
        tenant_id: &str,
        project_id: &str,
        job_snapshot: &Value,
        command_conversation_id: Option<&str>,
    ) -> Result<(), &'static str> {
        if !self.automation_worker_running() {
            return Err("durable_automation_execution_unavailable");
        }
        let workspace_id = automation_executor::execution_workspace_id(
            self,
            tenant_id,
            project_id,
            job_snapshot,
            command_conversation_id,
        )
        .await?;
        if !self
            .automation_agent_authority_for_workspace(tenant_id, project_id, &workspace_id)
            .await
        {
            return Err("local_automation_provider_unavailable");
        }
        Ok(())
    }

    async fn automation_agent_authority_for_workspace(
        &self,
        tenant_id: &str,
        project_id: &str,
        workspace_id: &str,
    ) -> bool {
        #[cfg(test)]
        if self.mock_llm_enabled.load(Ordering::Acquire) != 0 {
            return true;
        }
        let policy = match workspace_core_bridge::workspace_policy(
            self,
            tenant_id,
            project_id,
            workspace_id,
        )
        .await
        {
            Ok(policy) => policy,
            Err(_) => return false,
        };
        let targets = match routing_targets_for_role(&policy, LlmWorkloadRole::Default) {
            Ok(targets) => targets,
            Err(_) => return false,
        };
        let runtime = self
            .provider_runtime
            .lock()
            .expect("provider runtime state");
        targets.into_iter().any(|target| {
            let key = ProviderRuntimeKey {
                tenant_id: tenant_id.to_string(),
                provider_id: target.provider_id,
            };
            let Some(mut binding) = runtime.bindings.get(&key).cloned() else {
                return false;
            };
            binding.model = target.model_id;
            llm_from_runtime_binding(binding, runtime.credentials.get(&key).cloned()).is_some()
        })
    }

    fn create_terminal_session(
        &self,
        run: &DesktopRun,
        environment: &DesktopExecutionEnvironment,
        authenticated: &AuthenticatedContext,
        cwd: PathBuf,
        created_at: String,
        expires_at: String,
    ) -> TerminalSessionLease {
        let session_id = format!("local-terminal-{}", Uuid::new_v4());
        let lease = TerminalSessionLease {
            session_id: session_id.clone(),
            run_id: run.id.clone(),
            run_revision: run.revision,
            conversation_id: run.conversation_id.clone(),
            project_id: run.project_id.clone(),
            environment_id: environment.id.clone(),
            auth_session_id: authenticated.session_id.clone(),
            user_id: authenticated.user.user_id.clone(),
            context_revision: authenticated.workspace.revision,
            cwd,
            created_at,
            expires_at,
        };
        self.terminal_sessions
            .lock()
            .expect("local terminal sessions")
            .insert(session_id, lease.clone());
        lease
    }

    fn take_terminal_session(&self, session_id: &str) -> Option<TerminalSessionLease> {
        self.terminal_sessions
            .lock()
            .expect("local terminal sessions")
            .remove(session_id)
    }

    fn next_event_counter(&self) -> u64 {
        self.event_counter.fetch_add(1, Ordering::SeqCst)
    }

    fn claim_agent_run(
        &self,
        conversation_id: &str,
        run_id: Option<&str>,
    ) -> Option<Arc<LocalRunControl>> {
        self.claim_agent_run_with_owner(
            conversation_id,
            run_id,
            knowledge_authority_v2::agent_access::current_auth(),
        )
    }

    fn claim_agent_run_owned(
        &self,
        conversation_id: &str,
        run_id: Option<&str>,
        auth: &AuthenticatedContext,
    ) -> Option<Arc<LocalRunControl>> {
        self.claim_agent_run_with_owner(conversation_id, run_id, Some(auth.clone()))
    }

    fn claim_agent_run_with_owner(
        &self,
        conversation_id: &str,
        run_id: Option<&str>,
        auth: Option<AuthenticatedContext>,
    ) -> Option<Arc<LocalRunControl>> {
        #[cfg(test)]
        self.agent_run_claim_attempts.fetch_add(1, Ordering::SeqCst);
        let mut runs = self.agent_runs.lock().expect("local agent runs");
        if runs.contains_key(conversation_id) {
            return None;
        }
        let control = Arc::new(LocalRunControl::new(self.session_store.clone(), run_id));
        runs.insert(
            conversation_id.to_string(),
            ActiveAgentRun {
                run_id: run_id.map(ToString::to_string),
                control: Arc::clone(&control),
            },
        );
        if let Some(auth) = auth {
            self.record_run_owner(conversation_id, run_id, &control, auth);
        } else {
            // A service-principal execution must not inherit a prior browser owner.
            self.run_owners
                .lock()
                .expect("local run owners")
                .remove(conversation_id);
        }
        Some(control)
    }

    fn release_agent_run(&self, conversation_id: &str) {
        let released = self
            .agent_runs
            .lock()
            .expect("local agent runs")
            .remove(conversation_id);
        if let Some(released) = released {
            self.subagent_controls.release_parent(&released.control);
            released.control.mark_released();
        }
    }

    fn release_agent_run_if_control(&self, conversation_id: &str, control: &Arc<LocalRunControl>) {
        let mut runs = self.agent_runs.lock().expect("local agent runs");
        let owns_claim = runs
            .get(conversation_id)
            .is_some_and(|active| Arc::ptr_eq(&active.control, control));
        if owns_claim {
            runs.remove(conversation_id);
        }
        drop(runs);
        if owns_claim {
            self.subagent_controls.release_parent(control);
            control.mark_released();
        }
    }

    fn control_for_run(&self, run: &DesktopRun) -> Option<Arc<LocalRunControl>> {
        self.agent_runs
            .lock()
            .expect("local agent runs")
            .get(&run.conversation_id)
            .filter(|active| active.run_id.as_deref() == Some(run.id.as_str()))
            .map(|active| Arc::clone(&active.control))
    }

    fn append_timeline(&self, conversation_id: &str, item: Value) {
        if let Err(error) = self.session_store.append_timeline(conversation_id, &item) {
            eprintln!("failed to persist local timeline item: {error}");
            return;
        }
        let _ = self.events.send(item);
    }

    fn publish_run_status(&self, run: &DesktopRun) {
        let mut payload = serde_json::to_value(run)
            .unwrap_or_else(|error| json!({ "run_id": run.id, "error": error.to_string() }));
        payload["timestamp"] = json!(run.updated_at);
        payload["source"] = json!("local_agent_runtime");
        payload["execution_id"] = json!(run.id);
        let item = self.timeline_item(
            "run_status",
            run.conversation_id.clone(),
            Some(run.message_id.clone()),
            None,
            None,
            payload,
        );
        self.append_timeline(&run.conversation_id, item);
    }

    async fn ensure_authoritative_launch_checkpoint(
        &self,
        run: &DesktopRun,
    ) -> Result<bool, String> {
        let conversation_id = run.conversation_id.as_str();
        // Persist round zero before exposing Running. A crash after the database transition can
        // then use the ordinary disconnected-run resume path without repeating any agent work.
        let existing = self
            .checkpoints
            .load(conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        let authority = self.session_store.checkpoint_authority(conversation_id)?;
        let needs_seed = match existing {
            Some(checkpoint)
                if matches!(
                    checkpoint.status,
                    SessionStatus::Finished | SessionStatus::Failed | SessionStatus::Cancelled
                ) =>
            {
                if run.status == DesktopRunStatus::Queued {
                    // A still-queued run has not launched yet, so a terminal checkpoint belongs to
                    // the previous authoritative run and can be retired before seeding round zero.
                    self.delete_checkpoint_and_authority(conversation_id, None)
                        .await?;
                    true
                } else {
                    return Err(
                        "recovered launch checkpoint is already terminal and must be reconciled"
                            .to_string(),
                    );
                }
            }
            Some(checkpoint)
                if checkpoint.status == SessionStatus::Running
                    && checkpoint_matches_run(&checkpoint, run)
                    && authority
                        .as_ref()
                        .is_some_and(|authority| authority.matches_run(run)) =>
            {
                false
            }
            Some(checkpoint) => {
                return Err(format!(
                    "authoritative launch checkpoint conflicts with {:?} session state",
                    checkpoint.status
                ));
            }
            None => true,
        };
        if needs_seed {
            let checkpoint = self.conversation_turn_checkpoint(
                conversation_id,
                run.project_id.as_str(),
                run.message_id.as_str(),
                run.request_message.as_str(),
            )?;
            self.checkpoints
                .save(&checkpoint)
                .await
                .map_err(|error| error.to_string())?;
            if let Err(error) = self
                .session_store
                .bind_checkpoint_authority(run, &now_iso())
            {
                return match self
                    .delete_checkpoint_and_authority(conversation_id, None)
                    .await
                {
                    Ok(()) => Err(format!(
                        "failed to persist authoritative checkpoint attribution: {error}"
                    )),
                    Err(cleanup_error) => Err(format!(
                        "failed to persist authoritative checkpoint attribution: {error}; \
                         failed to quarantine unattributed checkpoint: {cleanup_error}"
                    )),
                };
            }
        }
        Ok(needs_seed)
    }

    async fn delete_checkpoint_and_authority(
        &self,
        conversation_id: &str,
        expected_run_id: Option<&str>,
    ) -> Result<(), String> {
        self.checkpoints
            .delete(conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        self.session_store
            .clear_checkpoint_authority(conversation_id, expected_run_id)?;
        self.clear_suspended_operation_v2(conversation_id, expected_run_id);
        Ok(())
    }

    async fn load_authoritative_checkpoint_for_run(
        &self,
        run: &DesktopRun,
    ) -> Result<Option<SessionState>, String> {
        let authority = self
            .session_store
            .checkpoint_authority(&run.conversation_id)?;
        if !authority
            .as_ref()
            .is_some_and(|authority| authority.matches_run(run))
        {
            return Ok(None);
        }
        let checkpoint = self
            .checkpoints
            .load(&run.conversation_id)
            .await
            .map_err(|error| error.to_string())?;
        Ok(checkpoint.filter(|checkpoint| checkpoint_matches_run(checkpoint, run)))
    }

    async fn terminalize_authoritative_checkpoint(
        &self,
        run: &DesktopRun,
        status: SessionStatus,
    ) -> Result<(), String> {
        let Some(mut checkpoint) = self.load_authoritative_checkpoint_for_run(run).await? else {
            return Err(
                "authoritative launch checkpoint is missing or does not match the run".to_string(),
            );
        };
        if checkpoint.status == status {
            return Ok(());
        }
        if matches!(
            checkpoint.status,
            SessionStatus::Finished | SessionStatus::Failed | SessionStatus::Cancelled
        ) {
            return Err(format!(
                "authoritative launch checkpoint is already {:?}, cannot commit {status:?}",
                checkpoint.status
            ));
        }
        checkpoint.status = status;
        self.checkpoints
            .save(&checkpoint)
            .await
            .map_err(|error| error.to_string())
    }

    async fn has_terminal_authoritative_checkpoint(
        &self,
        run: &DesktopRun,
    ) -> Result<bool, String> {
        let checkpoint = self.load_authoritative_checkpoint_for_run(run).await?;
        Ok(checkpoint.is_some_and(|checkpoint| {
            matches!(
                checkpoint.status,
                SessionStatus::Finished | SessionStatus::Failed | SessionStatus::Cancelled
            )
        }))
    }

    async fn persist_authoritative_run_outcome(
        &self,
        run: &DesktopRun,
        status: DesktopRunStatus,
        error: Option<String>,
        now: &str,
    ) -> Result<DesktopRun, String> {
        if status != DesktopRunStatus::Running {
            self.computer_use
                .release_locked_run(self, &run.id, "run_not_running")
                .await;
        }
        let checkpoint_status = match status {
            DesktopRunStatus::ReadyReview => Some(SessionStatus::Finished),
            DesktopRunStatus::Failed => Some(SessionStatus::Failed),
            DesktopRunStatus::Cancelled => Some(SessionStatus::Cancelled),
            _ => None,
        };
        if let Some(checkpoint_status) = checkpoint_status {
            if let Err(checkpoint_error) = self
                .terminalize_authoritative_checkpoint(run, checkpoint_status)
                .await
            {
                let recovery_error = format!(
                    "{CHECKPOINT_TERMINALIZATION_RECOVERY_ERROR_PREFIX}: {checkpoint_error}"
                );
                let disconnected = self.session_store.transition_run(
                    &run.id,
                    run.revision,
                    DesktopRunStatus::Disconnected,
                    Some(recovery_error.clone()),
                    now,
                );
                if let Ok(disconnected) = disconnected.as_ref() {
                    self.publish_run_status(disconnected);
                }
                let cleanup = self
                    .delete_checkpoint_and_authority(&run.conversation_id, None)
                    .await;
                return match (disconnected, cleanup) {
                    (Ok(_), Ok(())) => Err(recovery_error),
                    (Ok(_), Err(cleanup_error)) => Err(format!(
                        "{recovery_error}; failed to quarantine stale checkpoint: {cleanup_error}"
                    )),
                    (Err(transition_error), Ok(())) => Err(format!(
                        "{recovery_error}; failed to preserve disconnected run: {transition_error}"
                    )),
                    (Err(transition_error), Err(cleanup_error)) => Err(format!(
                        "{recovery_error}; failed to preserve disconnected run: {transition_error}; \
                         failed to quarantine stale checkpoint: {cleanup_error}"
                    )),
                };
            }
        }
        let outcome = self
            .session_store
            .transition_run(&run.id, run.revision, status, error, now);
        if outcome.is_ok() {
            // Turn-end cleanup (browser tab leases + once-consent cache) on
            // every authoritative terminal transition; covers both
            // run_agent_message and continue_after_hitl finalization paths.
            self.browser_run_cleanup(&run.id, status).await;
        }
        outcome
    }

    async fn reconcile_recovered_runs_from_checkpoints(&self) -> Result<(), String> {
        // The desktop run and the core checkpoint live in separate SQLite stores. A crash after
        // persisting the quarantine but before deleting the checkpoint must retry cleanup on the
        // next startup.
        for quarantined in self.session_store.list_current_checkpoint_quarantines(
            RECOVERED_CHECKPOINT_AUTHORITY_ERROR,
            CHECKPOINT_TERMINALIZATION_RECOVERY_ERROR_PREFIX,
        )? {
            // This also repairs a database written by the pre-atomic implementation where the
            // terminal quarantine committed before its queued inputs were settled.
            self.session_store.settle_queued_run_inputs(
                &quarantined.id,
                quarantined.status,
                &quarantined.updated_at,
            )?;
            // Runs recovered as terminal at startup get the same turn-end
            // cleanup best-effort (orphan tabs from a crashed run).
            self.browser_run_cleanup(&quarantined.id, quarantined.status)
                .await;
            self.delete_checkpoint_and_authority(&quarantined.conversation_id, None)
                .await?;
        }
        for run in self.session_store.list_recoverable_runs()? {
            let checkpoint = self
                .checkpoints
                .load(&run.conversation_id)
                .await
                .map_err(|error| error.to_string())?;
            let authority = self
                .session_store
                .checkpoint_authority(&run.conversation_id)?;
            let Some(checkpoint) = checkpoint else {
                if authority.is_some() {
                    self.session_store
                        .clear_checkpoint_authority(&run.conversation_id, None)?;
                }
                continue;
            };
            if !checkpoint_matches_run(&checkpoint, &run)
                || !authority
                    .as_ref()
                    .is_some_and(|authority| authority.matches_run(&run))
            {
                // Checkpoints are conversation-scoped. Quarantine a stale or externally replaced
                // checkpoint before serving routes so it cannot later inherit this run's tool
                // authority through reconnect, fork, or cancel.
                let reconciled = self.session_store.reconcile_recovered_run(
                    &run.id,
                    run.revision,
                    DesktopRunStatus::Failed,
                    Some(RECOVERED_CHECKPOINT_AUTHORITY_ERROR.to_string()),
                    &now_iso(),
                )?;
                self.browser_run_cleanup(&reconciled.id, reconciled.status)
                    .await;
                self.delete_checkpoint_and_authority(&run.conversation_id, None)
                    .await?;
                self.publish_run_status(&reconciled);
                continue;
            }
            if checkpoint.status == SessionStatus::Running {
                continue;
            }
            if run.started_at.is_none()
                && !matches!(
                    checkpoint.status,
                    SessionStatus::Finished | SessionStatus::Failed | SessionStatus::Cancelled
                )
            {
                continue;
            }
            if checkpoint.status == SessionStatus::AwaitingInput {
                self.persist_pending_hitl(&run.conversation_id, Some(&run.id), &checkpoint)?;
            }
            let (status, error) = desktop_run_outcome(&checkpoint);
            let reconciled = self.session_store.reconcile_recovered_run(
                &run.id,
                run.revision,
                status,
                error,
                &now_iso(),
            )?;
            self.browser_run_cleanup(&reconciled.id, reconciled.status)
                .await;
            self.publish_run_status(&reconciled);
        }
        Ok(())
    }

    async fn prepare_authoritative_run_for_execution(
        &self,
        run_id: &str,
        conversation_id: &str,
        project_id: &str,
        message: &str,
        now: &str,
    ) -> Result<Option<DesktopRun>, String> {
        let Some(run) = self.session_store.run(run_id)? else {
            return Ok(None);
        };
        if run.conversation_id != conversation_id
            || run.project_id != project_id
            || run.request_message != message
        {
            return Err("authoritative run request does not match persisted authority".to_string());
        }
        let needs_launch_checkpoint = run.started_at.is_none()
            && matches!(
                run.status,
                DesktopRunStatus::Queued | DesktopRunStatus::Interrupted
            );
        let seeded_checkpoint = if needs_launch_checkpoint {
            self.ensure_authoritative_launch_checkpoint(&run).await?
        } else {
            false
        };
        match self.session_store.prepare_run_for_execution(run_id, now) {
            Ok(Some(prepared)) if prepared.status == DesktopRunStatus::Running => {
                Ok(Some(prepared))
            }
            Ok(prepared) => {
                if seeded_checkpoint {
                    self.delete_checkpoint_and_authority(conversation_id, Some(&run.id))
                        .await?;
                }
                Ok(prepared)
            }
            Err(error) => {
                if seeded_checkpoint {
                    self.delete_checkpoint_and_authority(conversation_id, Some(&run.id))
                        .await
                        .map_err(|cleanup_error| {
                            format!("{error}; failed to clean launch checkpoint: {cleanup_error}")
                        })?;
                }
                Err(error)
            }
        }
    }

    #[cfg(test)]
    async fn run_agent_message(
        self: Arc<Self>,
        conversation_id: String,
        project_id: String,
        message: String,
        message_id: String,
        authoritative_run_id: Option<String>,
        claimed_control: Option<Arc<LocalRunControl>>,
    ) {
        self.run_agent_message_for_role(
            conversation_id,
            project_id,
            message,
            message_id,
            None,
            authoritative_run_id,
            claimed_control,
        )
        .await;
    }

    #[cfg(test)]
    #[expect(
        clippy::too_many_arguments,
        reason = "test helper mirrors the generation-bound runner"
    )]
    async fn run_agent_message_on_generation(
        self: Arc<Self>,
        conversation_id: String,
        project_id: String,
        message: String,
        message_id: String,
        authoritative_run_id: Option<String>,
        claimed_control: Option<Arc<LocalRunControl>>,
        plugin_generation: Arc<ActivePlatformPluginGenerationLeaseV2>,
    ) {
        self.run_agent_message_for_role_with_generation(
            conversation_id,
            project_id,
            message,
            message_id,
            None,
            authoritative_run_id,
            claimed_control,
            Some(plugin_generation),
            None,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_agent_message_for_role(
        self: Arc<Self>,
        conversation_id: String,
        project_id: String,
        message: String,
        message_id: String,
        workload_role: Option<LlmWorkloadRole>,
        authoritative_run_id: Option<String>,
        claimed_control: Option<Arc<LocalRunControl>>,
    ) {
        let plugin_generation = match self.acquire_agent_operation_generation_v2() {
            Ok(plugin_generation) => plugin_generation,
            Err(error) => {
                self.reject_unpinned_agent_operation(
                    &conversation_id,
                    &message_id,
                    claimed_control.as_ref(),
                    &error,
                );
                return;
            }
        };
        self.run_agent_message_for_role_with_generation(
            conversation_id,
            project_id,
            message,
            message_id,
            workload_role,
            authoritative_run_id,
            claimed_control,
            plugin_generation,
            None,
        )
        .await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_agent_message_for_role_with_generation(
        self: Arc<Self>,
        conversation_id: String,
        project_id: String,
        message: String,
        message_id: String,
        workload_role: Option<LlmWorkloadRole>,
        authoritative_run_id: Option<String>,
        claimed_control: Option<Arc<LocalRunControl>>,
        plugin_generation: Option<Arc<ActivePlatformPluginGenerationLeaseV2>>,
        display_content: Option<String>,
    ) {
        let generation_descriptor = plugin_generation
            .as_ref()
            .map(|generation| generation.descriptor().clone());

        let conversation = match self.session_store.conversation(&conversation_id) {
            Ok(Some(conversation)) => conversation,
            Ok(None) => {
                if let Some(control) = claimed_control.as_ref() {
                    self.release_agent_run_if_control(&conversation_id, control);
                }
                return;
            }
            Err(error) => {
                eprintln!("failed to read local conversation authority: {error}");
                if let Some(control) = claimed_control.as_ref() {
                    self.release_agent_run_if_control(&conversation_id, control);
                }
                return;
            }
        };
        if conversation.project_id != project_id {
            let item = self.timeline_item(
                "error",
                conversation_id.clone(),
                None,
                None,
                Some("conversation project mismatch".to_string()),
                json!({ "error": "conversation project mismatch" }),
            );
            self.append_timeline(&conversation_id, item);
            if let Some(control) = claimed_control.as_ref() {
                self.release_agent_run_if_control(&conversation_id, control);
            }
            return;
        }
        if conversation.current_mode == ConversationRunMode::Build && authoritative_run_id.is_none()
        {
            let item = self.timeline_item(
                "error",
                conversation_id.clone(),
                None,
                None,
                Some("build mode requires an approved authoritative run".to_string()),
                json!({ "error": "approved run required" }),
            );
            self.append_timeline(&conversation_id, item);
            if let Some(control) = claimed_control.as_ref() {
                self.release_agent_run_if_control(&conversation_id, control);
            }
            return;
        }
        let control = if let Some(control) = claimed_control {
            control
        } else {
            let Some(control) =
                self.claim_agent_run(&conversation_id, authoritative_run_id.as_deref())
            else {
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some("a local run is already active for this conversation".to_string()),
                    json!({ "error": "conversation already running", "error_code": "runtime_conflict" }),
                );
                self.append_timeline(&conversation_id, item);
                return;
            };
            control
        };
        *control.message_id.lock().expect("local run message") = Some(message_id.clone());
        self.bind_current_run_owner(&conversation_id, authoritative_run_id.as_deref(), &control);
        let authoritative_run = if let Some(run_id) = authoritative_run_id.as_deref() {
            match self
                .prepare_authoritative_run_for_execution(
                    run_id,
                    &conversation_id,
                    &project_id,
                    &message,
                    &now_iso(),
                )
                .await
            {
                Ok(Some(run)) => {
                    self.publish_run_status(&run);
                    if run.status != DesktopRunStatus::Running {
                        self.release_agent_run(&conversation_id);
                        return;
                    }
                    Some(run)
                }
                Ok(None) => {
                    self.release_agent_run(&conversation_id);
                    return;
                }
                Err(error) => {
                    eprintln!("failed to prepare authoritative local run: {error}");
                    self.release_agent_run(&conversation_id);
                    return;
                }
            }
        } else {
            None
        };
        let authoritative_revision = authoritative_run.as_ref().map(|run| run.revision);

        let mut user_payload = json!({ "plugin_generation": generation_descriptor });
        if let Some(display) = display_content {
            user_payload["display_content"] = json!(display);
        }
        let user_item = self.timeline_item(
            "user_message",
            conversation_id.clone(),
            Some(message_id.clone()),
            Some("user"),
            Some(message.clone()),
            user_payload,
        );
        self.append_timeline(&conversation_id, user_item);

        let profile = match self.execution_profile(&conversation) {
            Ok(profile) => profile,
            Err(error) => {
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some(error.clone()),
                    json!({ "error": error }),
                );
                self.append_timeline(&conversation_id, item);
                if let Some(run) = authoritative_run.as_ref() {
                    if let Ok(failed) = self
                        .persist_authoritative_run_outcome(
                            run,
                            DesktopRunStatus::Failed,
                            Some("execution profile is unavailable".to_string()),
                            &now_iso(),
                        )
                        .await
                    {
                        self.publish_run_status(&failed);
                    }
                }
                self.release_agent_run(&conversation_id);
                return;
            }
        };
        let observer = Arc::new(LocalTimelineObserver::new(
            Arc::clone(&self),
            conversation_id.clone(),
            message_id.clone(),
            profile,
            message.clone(),
        ));
        let (engine, plugin_metadata) = match self
            .agent_engine_for_role_with_boundary(
                &conversation,
                authoritative_run.as_ref(),
                workload_role,
                &message_id,
                plugin_generation.clone(),
            )
            .await
        {
            Ok(engine) => engine,
            Err(error) => {
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some(error.clone()),
                    json!({ "error": error }),
                );
                self.append_timeline(&conversation_id, item);
                if let Some(run) = authoritative_run.as_ref() {
                    match self
                        .persist_authoritative_run_outcome(
                            run,
                            DesktopRunStatus::Failed,
                            Some("execution environment is unavailable".to_string()),
                            &now_iso(),
                        )
                        .await
                    {
                        Ok(failed) => self.publish_run_status(&failed),
                        Err(error) => {
                            eprintln!("failed to persist authoritative launch failure: {error}")
                        }
                    }
                }
                self.release_agent_run(&conversation_id);
                return;
            }
        };
        observer.set_plugin_metadata(plugin_metadata);
        let checkpoint_cleanup = match self.checkpoints.load(&conversation_id).await {
            Ok(Some(checkpoint))
                if matches!(
                    checkpoint.status,
                    SessionStatus::Finished | SessionStatus::Failed | SessionStatus::Cancelled
                ) =>
            {
                self.delete_checkpoint_and_authority(&conversation_id, None)
                    .await
                    .map_err(CoreError::Checkpoint)
            }
            Ok(_) => Ok(()),
            Err(error) => Err(error),
        };
        let checkpoint_cleanup = match checkpoint_cleanup {
            Ok(()) => match self.checkpoints.load(&conversation_id).await {
                Ok(None) => match self.conversation_turn_checkpoint(
                    &conversation_id,
                    &project_id,
                    &message_id,
                    &message,
                ) {
                    Ok(checkpoint) => self.checkpoints.save(&checkpoint).await,
                    Err(error) => Err(CoreError::Checkpoint(error)),
                },
                Ok(Some(_)) => Ok(()),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        };
        let result = match checkpoint_cleanup {
            Ok(()) => {
                engine
                    .run_observed_controlled(
                        &conversation_id,
                        &message,
                        Some(&project_id),
                        observer.clone(),
                        control,
                    )
                    .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = result.as_ref() {
            observer.complete_profile(&error.to_string(), false);
        }
        let mut run_result = match result {
            Ok(state) => Ok(state),
            Err(error) => {
                let conversation_id_for_error = conversation_id.clone();
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some(error.to_string()),
                    json!({ "error": error.to_string() }),
                );
                self.append_timeline(&conversation_id_for_error, item);
                Err(error.to_string())
            }
        };
        if authoritative_run.is_none()
            && run_result
                .as_ref()
                .is_ok_and(|state| state.status == SessionStatus::Cancelled)
        {
            let item = self.timeline_item(
                "cancelled", conversation_id.clone(), Some(message_id.clone()), None, None,
                json!({"status":"cancelled", "conversation_id":conversation_id, "message_id":message_id}),
            );
            self.append_timeline(&conversation_id, item);
        }
        self.retain_suspended_operation_v2(
            &conversation_id,
            &message_id,
            authoritative_run.as_ref().map(|run| run.id.as_str()),
            run_result.as_ref().ok(),
            plugin_generation.as_ref(),
        );
        let hitl_persistence_error = run_result.as_ref().ok().and_then(|state| {
            self.persist_pending_hitl(&conversation_id, authoritative_run_id.as_deref(), state)
                .err()
        });
        if let Some(error) = hitl_persistence_error {
            eprintln!("failed to persist local HITL request: {error}");
            run_result = Err(format!("failed to persist HITL request: {error}"));
            self.clear_suspended_operation_v2(&conversation_id, authoritative_run_id.as_deref());
        }
        if run_result.as_ref().map_or(true, |state| {
            matches!(
                state.status,
                SessionStatus::Finished | SessionStatus::Failed | SessionStatus::Cancelled
            )
        }) {
            self.computer_use
                .stop_conversation(&self, &conversation_id)
                .await;
        }
        if let (Some(run), Some(expected_revision)) =
            (authoritative_run.as_ref(), authoritative_revision)
        {
            debug_assert_eq!(run.revision, expected_revision);
            let (status, error) = match run_result {
                Ok(state) => desktop_run_outcome(&state),
                Err(error) => (DesktopRunStatus::Failed, Some(error)),
            };
            match self
                .persist_authoritative_run_outcome(run, status, error, &now_iso())
                .await
            {
                Ok(run) => self.publish_run_status(&run),
                Err(error) => {
                    eprintln!("failed to persist authoritative local run result: {error}");
                }
            }
        }
        self.release_agent_run(&conversation_id);
    }

    fn acquire_agent_operation_generation_v2(
        &self,
    ) -> Result<
        Option<Arc<ActivePlatformPluginGenerationLeaseV2>>,
        PlatformPluginGenerationAcquireV2Error,
    > {
        #[cfg(test)]
        {
            // Unit fixtures may omit plugin bootstrapping. Fixtures that publish a
            // generation must retain it for native WebSocket operation authority.
            Ok(self
                .platform_plugin_authority_v2
                .acquire_generation()
                .ok()
                .map(Arc::new))
        }
        #[cfg(not(test))]
        {
            self.platform_plugin_authority_v2
                .acquire_generation()
                .map(Arc::new)
                .map(Some)
        }
    }

    fn reject_unpinned_agent_operation(
        &self,
        conversation_id: &str,
        message_id: &str,
        claimed_control: Option<&Arc<LocalRunControl>>,
        error: &PlatformPluginGenerationAcquireV2Error,
    ) {
        let reason = error.reason();
        let item = self.timeline_item(
            "error",
            conversation_id.to_owned(),
            Some(message_id.to_owned()),
            None,
            Some(reason.message().to_owned()),
            json!({
                "error": {
                    "code": reason.code(),
                    "message": reason.message(),
                    "target": "desktop-sidecar",
                    "generation": error.descriptor(),
                }
            }),
        );
        self.append_timeline(conversation_id, item);
        if let Some(control) = claimed_control {
            self.release_agent_run_if_control(conversation_id, control);
        }
    }

    fn worktree_manager(&self) -> WorktreeManager {
        WorktreeManager::new(
            self.workspace_root
                .lock()
                .expect("local workspace root")
                .clone(),
        )
    }

    async fn agent_engine(
        self: &Arc<Self>,
        conversation: &LocalConversation,
        run: Option<&DesktopRun>,
    ) -> Result<ReActEngine, String> {
        self.agent_engine_for_role(conversation, run, None).await
    }

    async fn agent_engine_for_role(
        self: &Arc<Self>,
        conversation: &LocalConversation,
        run: Option<&DesktopRun>,
        workload_role: Option<LlmWorkloadRole>,
    ) -> Result<ReActEngine, String> {
        self.agent_engine_for_role_with_plugin_metadata(conversation, run, workload_role)
            .await
            .map(|(engine, _)| engine)
    }

    async fn agent_engine_for_role_with_plugin_metadata(
        self: &Arc<Self>,
        conversation: &LocalConversation,
        run: Option<&DesktopRun>,
        workload_role: Option<LlmWorkloadRole>,
    ) -> Result<
        (
            ReActEngine,
            local_plugin_tool_host_v2::PluginTimelineMetadataV2,
        ),
        String,
    > {
        self.agent_engine_for_role_with_boundary(
            conversation,
            run,
            workload_role,
            run.map(|run| run.message_id.as_str())
                .unwrap_or(&conversation.id),
            None,
        )
        .await
    }

    async fn agent_engine_for_role_with_boundary(
        self: &Arc<Self>,
        conversation: &LocalConversation,
        run: Option<&DesktopRun>,
        workload_role: Option<LlmWorkloadRole>,
        message_id: &str,
        plugin_generation: Option<Arc<ActivePlatformPluginGenerationLeaseV2>>,
    ) -> Result<
        (
            ReActEngine,
            local_plugin_tool_host_v2::PluginTimelineMetadataV2,
        ),
        String,
    > {
        #[cfg(test)]
        self.agent_engine_attempts.fetch_add(1, Ordering::SeqCst);
        let boundary = plugin_generation
            .map(|generation| {
                agent_boundary_v2::AgentBoundaryV2::new(
                    self,
                    conversation,
                    message_id,
                    run.map(|run| run.id.as_str()).unwrap_or(message_id),
                    generation,
                )
            })
            .transpose()?;
        let mut profile = self.execution_profile(conversation)?;
        let local_tool_host: Arc<dyn ToolHost> = match run.and_then(|run| run.environment.as_ref())
        {
            Some(environment) => {
                self.worktree_manager().validate(environment)?;
                Arc::new(
                    LocalToolHost::new(&environment.workspace_path)
                        .map_err(|error| error.to_string())?,
                )
            }
            None => Arc::new(self.tool_host.lock().expect("local tool host").clone()),
        };
        // The browser bridge joins the tool surface only while its broker is
        // connected; offline, the model never sees browser tools. The run
        // wrapper injects `_run_id` and enforces origin consent (§4.3).
        let mut tool_hosts = vec![local_tool_host];
        if let Some(cua_host) = computer_use_v2::tool_host(self, conversation, run) {
            tool_hosts.push(cua_host);
        }
        if let Some(browser_host) = self.connected_browser_tool_host() {
            tool_hosts.push(Arc::new(
                browser_run_tool_host::BrowserRunToolHost::new(
                    browser_host,
                    self.session_store.clone(),
                    run.cloned(),
                    Arc::clone(&self.browser_once_consents),
                    self.config
                        .lock()
                        .expect("local runtime config")
                        .browser_bridge
                        .full_cdp_access_enabled,
                    self.site_credentials.clone(),
                    self.app_data_dir
                        .as_ref()
                        .map(|dir| dir.join("browser-screenshots")),
                )
                .with_browser_auth(self.browser_auth.clone())
                .with_blocked_file_roots(self.app_data_dir.iter().cloned().collect()),
            ));
        }
        let child_base_tool_hosts = tool_hosts.clone();
        if let Some(host) = knowledge_authority_v2::agent_access::tool_host(
            self,
            conversation,
            run,
            &profile.agent.id,
        ) {
            tool_hosts.push(host);
        }
        let mut dynamic_metadata =
            std::collections::BTreeMap::<String, tool_authority::ToolMetadata>::new();
        let mut permission_request_tools = Vec::new();
        for (name, effect) in [
            ("browser_read_operation", tool_authority::ToolEffect::Read),
            (
                "browser_write_operation",
                tool_authority::ToolEffect::Mutate,
            ),
            ("browser_cdp_operation", tool_authority::ToolEffect::Mutate),
        ] {
            dynamic_metadata.insert(
                name.into(),
                tool_authority::ToolMetadata {
                    name: name.into(),
                    effect,
                    sensitive_input_fields: Default::default(),
                },
            );
        }
        for (name, effect) in agistack_adapters_cua::tool_effects() {
            dynamic_metadata.insert(
                name.to_string(),
                tool_authority::ToolMetadata {
                    name: name.to_string(),
                    effect: match effect {
                        agistack_adapters_cua::CuaToolEffect::Read => {
                            tool_authority::ToolEffect::Read
                        }
                        agistack_adapters_cua::CuaToolEffect::Mutate => {
                            tool_authority::ToolEffect::Mutate
                        }
                    },
                    sensitive_input_fields: Default::default(),
                },
            );
        }
        let mut plugin_metadata = local_plugin_tool_host_v2::PluginTimelineMetadataV2::default();
        let plugin_host = match run {
            Some(run) => {
                local_plugin_tool_host_v2::LocalPluginToolHostV2::new(self, conversation, run)
                    .await?
            }
            None => {
                local_plugin_tool_host_v2::LocalPluginToolHostV2::new_plan(self, conversation)
                    .await?
            }
        };
        if let Some(host) = plugin_host {
            let host = Arc::new(host);
            dynamic_metadata.extend(host.metadata());
            plugin_metadata = host.timeline_metadata();
            tool_hosts.push(host);
        }
        if let Some(run) = run {
            let mcp_host = mcp_agent_tool_host::McpAgentToolHost::new(
                Arc::clone(&self.mcp_supervisor),
                mcp_supervisor::McpScope {
                    tenant_id: conversation.tenant_id.clone(),
                    project_id: conversation.project_id.clone(),
                },
                run.id.clone(),
                Some(&profile.allowed_mcp_servers),
            )?
            .with_app_events(
                Arc::clone(self),
                conversation.id.clone(),
                run.message_id.clone(),
            );
            permission_request_tools.extend(mcp_host.list_tools());
            dynamic_metadata.extend(mcp_host.authority_metadata_by_name());
            tool_hosts.push(Arc::new(mcp_host));
        }
        let combined_tool_host: Arc<dyn ToolHost> =
            Arc::new(fan_out_tool_host::FanOutToolHost::new(tool_hosts));
        let combined_tool_host = if let Some(run) = run {
            mcp_app_automation::wrap_tools(combined_tool_host, Arc::downgrade(self), run.id.clone())
        } else {
            combined_tool_host
        };
        let profiled_tool_host: Arc<dyn ToolHost> = Arc::new(
            execution_profile::ProfiledToolHost::new(combined_tool_host, &profile),
        );
        let policy = if let Some(workspace_id) = conversation.workspace_id.as_deref() {
            #[cfg(test)]
            if self.mock_llm_enabled.load(Ordering::Acquire) != 0 {
                None
            } else {
                Some(
                    workspace_core_bridge::workspace_policy(
                        self,
                        &conversation.tenant_id,
                        &conversation.project_id,
                        workspace_id,
                    )
                    .await
                    .map_err(|_| "Workspace Core policy authority is unavailable".to_string())?,
                )
            }
            #[cfg(not(test))]
            Some(
                workspace_core_bridge::workspace_policy(
                    self,
                    &conversation.tenant_id,
                    &conversation.project_id,
                    workspace_id,
                )
                .await
                .map_err(|_| "Workspace Core policy authority is unavailable".to_string())?,
            )
        } else {
            None
        };
        let role = workload_role
            .unwrap_or_else(|| workload_role_for_capability(conversation.capability_mode));
        let base_llm = self.llm_for_role(conversation, role).await?;
        let vision_llm = self
            .llm_for_role(conversation, LlmWorkloadRole::Vision)
            .await?;
        let base_llm: Arc<dyn LlmPort> = Arc::new(visual_input_llm::VisualInputLlm::new(
            self,
            conversation,
            run,
            boundary.clone(),
            base_llm,
            vision_llm,
        ));
        let base_llm = boundary.as_ref().map_or_else(
            || base_llm.clone(),
            |boundary| boundary.wrap_llm(base_llm.clone()),
        );
        let max_rounds = policy
            .as_ref()
            .and_then(|policy| {
                policy
                    .get("reasoning_effort")
                    .and_then(Value::as_str)
                    .map(|effort| match effort {
                        "low" => 4,
                        "high" => 16,
                        _ => 8,
                    })
            })
            .unwrap_or(8);
        let skill_available: Arc<dyn ToolHost> = if run.is_none() {
            Arc::new(
                PlanModeToolHost::new(
                    profiled_tool_host.clone(),
                    self.session_store.clone(),
                    conversation.id.clone(),
                )
                .with_dynamic_metadata(&dynamic_metadata),
            )
        } else {
            profiled_tool_host.clone()
        };
        let mut profiled_tool_hosts = vec![profiled_tool_host];
        if let Some(host) = skill_discovery_tool_host::SkillDiscoveryToolHost::new(
            self,
            conversation,
            run,
            &profile,
            skill_available,
        )? {
            for name in ["skill_list", "skill_loader"] {
                if let Some(metadata) = authorized_tool_host::tool_metadata(name) {
                    dynamic_metadata.insert(name.into(), metadata);
                }
            }
            profiled_tool_hosts.push(Arc::new(host));
        }
        if conversation.current_mode == ConversationRunMode::Build {
            let run = run.ok_or_else(|| {
                "build mode requires an authoritative run for tool execution".to_string()
            })?;
            if let Some(subagent_host) = self
                .subagent_agent_tool_host_with_boundary(
                    conversation,
                    run,
                    &profile,
                    &child_base_tool_hosts,
                    Arc::clone(&base_llm),
                    max_rounds,
                    boundary.clone(),
                )
                .await?
            {
                dynamic_metadata.extend(subagent_host.authority_metadata_by_name());
                profiled_tool_hosts.push(Arc::new(subagent_host));
            }
            profile
                .instructions
                .push_str(&plan_tool_contract::approved_build_instructions(
                    &self.session_store,
                    run,
                )?);
        }
        let combined_tool_host: Arc<dyn ToolHost> =
            Arc::new(fan_out_tool_host::FanOutToolHost::new(profiled_tool_hosts));
        let tool_host: Arc<dyn ToolHost> = match conversation.current_mode {
            ConversationRunMode::Plan => Arc::new(
                PlanModeToolHost::new(
                    combined_tool_host,
                    self.session_store.clone(),
                    conversation.id.clone(),
                )
                .with_dynamic_metadata(&dynamic_metadata),
            ),
            ConversationRunMode::Build => Arc::new(
                AuthorizedRunToolHost::with_dynamic_metadata(
                    combined_tool_host,
                    self.session_store.clone(),
                    run.cloned().ok_or_else(|| {
                        "build mode requires an authoritative run for tool execution".to_string()
                    })?,
                    dynamic_metadata,
                )
                .with_permission_request_tools(permission_request_tools)
                .with_once_permissions(Arc::clone(&self.run_once_tool_permissions)),
            ),
        };
        let tool_host = if let Some(run) = run {
            cua_repl::wrap_tools(
                self,
                tool_host,
                conversation,
                run,
                &profile,
                boundary.clone(),
            )
        } else {
            tool_host
        };
        let llm: Arc<dyn LlmPort> = {
            computer_use_v2::apply_guidance(&mut profile, &*tool_host);
            Arc::new(execution_profile::ProfiledLlm::new(base_llm, &profile))
        };
        let plugin_metadata = plugin_metadata.restrict_to(&tool_host.list_tools());
        let marketplace_hooks = plugin_marketplace_v3::hooks::Hooks::capture(
            self,
            &conversation.tenant_id,
            &conversation.project_id,
        )?;
        marketplace_hooks
            .run("session_start")
            .await
            .map_err(|error| error.to_string())?;
        let llm = marketplace_hooks.wrap_llm(llm);
        let tool_host = marketplace_hooks.wrap_tools(tool_host);
        let engine = ReActEngine::new(llm, tool_host, self.checkpoints.clone(), self.clock.clone())
            .with_hitl_validation(
                computer_use_v2::hitl_validation::NativeHitlValidation::capture(
                    self,
                    conversation,
                    run,
                    message_id,
                    None,
                ),
            )
            .with_max_rounds(max_rounds)
            .with_terminal_tools(
                (conversation.current_mode == ConversationRunMode::Plan)
                    .then_some(SUBMIT_PLAN_TOOL_NAME),
            );
        let engine = if let Some(boundary) = boundary {
            boundary.wrap_engine(engine)
        } else {
            engine
        };
        Ok((engine, plugin_metadata))
    }

    fn execution_profile(
        &self,
        conversation: &LocalConversation,
    ) -> Result<execution_profile::ExecutionProfile, String> {
        let selection = self
            .session_store
            .execution_selection(&conversation.id)?
            .unwrap_or_default();
        let agent_id = selection
            .agent_id
            .as_deref()
            .unwrap_or("builtin:all-access");
        let agent = self
            .session_store
            .managed_resource(
                ManagedResourceKind::Agent,
                "project",
                &conversation.project_id,
                agent_id,
            )?
            .ok_or_else(|| format!("selected Agent was not found: {agent_id}"))?;
        let skill = selection
            .forced_skill_id
            .as_deref()
            .map(|selected| self.resolve_selected_skill(conversation, selected))
            .transpose()?;
        let subagent = selection
            .subagent_id
            .as_deref()
            .map(|selected| {
                let resource = self
                    .session_store
                    .managed_resource(
                        ManagedResourceKind::SubAgent,
                        "tenant",
                        &conversation.tenant_id,
                        selected,
                    )?
                    .ok_or_else(|| format!("selected Sub Agent was not found: {selected}"))?;
                if !subagent_scope::is_visible_in_project(&resource, &conversation.project_id) {
                    return Err(format!("selected Sub Agent was not found: {selected}"));
                }
                Ok(resource)
            })
            .transpose()?;
        if let Some(subagent) = subagent.as_ref() {
            execution_profile::ExecutionProfile::resolve(
                agent_id,
                &agent,
                skill.as_ref(),
                Some(subagent),
            )?;
        }
        execution_profile::ExecutionProfile::resolve(agent_id, &agent, skill.as_ref(), None)
    }

    fn resolve_selected_skill(
        &self,
        conversation: &LocalConversation,
        selected: &str,
    ) -> Result<Value, String> {
        let mut matches = Vec::new();
        for (scope_kind, scope_id) in [
            ("tenant", conversation.tenant_id.as_str()),
            ("project", conversation.project_id.as_str()),
        ] {
            matches.extend(
                self.session_store
                    .list_managed_resources(ManagedResourceKind::Skill, scope_kind, scope_id)?
                    .into_iter()
                    .filter(|resource| {
                        resource.get("id").and_then(Value::as_str) == Some(selected)
                            || resource.get("name").and_then(Value::as_str) == Some(selected)
                    }),
            );
        }
        match matches.len() {
            0 => Err(format!("selected Skill was not found: {selected}")),
            1 => Ok(matches.remove(0)),
            _ => Err(format!("selected Skill is ambiguous: {selected}")),
        }
    }

    fn persist_pending_hitl(
        &self,
        conversation_id: &str,
        run_id: Option<&str>,
        state: &SessionState,
    ) -> Result<Option<DesktopHitlRequest>, String> {
        if state.status != SessionStatus::AwaitingInput {
            return Ok(None);
        }
        let Some(pending) = state.pending_hitl.as_ref() else {
            return Err("session is awaiting input without a pending HITL request".to_string());
        };
        validate_pending_hitl_authority(pending)?;
        computer_use_v2::hitl::validate_creation(
            self,
            conversation_id,
            run_id,
            &state.session_id,
            pending,
        )?;
        cua_repl::permission_for_request(
            &self.cua_repl,
            conversation_id,
            run_id,
            Some(&state.session_id),
            pending.kind,
            pending.decision.as_deref(),
        )?;
        let request = DesktopHitlRequest {
            id: pending.id.clone(),
            conversation_id: conversation_id.to_string(),
            run_id: run_id.map(ToString::to_string),
            round: state.round,
            kind: pending.kind,
            prompt: pending.prompt.clone(),
            decision: pending.decision.as_deref().cloned(),
            a2ui_action: pending.a2ui_action.as_deref().cloned(),
            status: DesktopHitlStatus::Pending,
            authority_revision: HITL_PENDING_AUTHORITY_REVISION,
            created_at: now_iso(),
            responded_at: None,
            response_data: None,
            response_actor: None,
            response_revision: None,
            idempotency_key: None,
        };
        if let Some(existing) = self.session_store.hitl_request(&request.id)? {
            if existing.conversation_id == request.conversation_id
                && existing.run_id == request.run_id
                && existing.kind == request.kind
                && existing.prompt == request.prompt
                && existing.decision == request.decision
                && existing.a2ui_action == request.a2ui_action
            {
                return Ok(Some(existing));
            }
            return Err(format!("HITL request id collision: {}", request.id));
        }
        self.session_store.insert_hitl_request(&request)?;
        let mut payload = json!({
            "request_id": request.id,
            "requestId": request.id,
            "hitl_type": hitl_kind_name(request.kind),
            "question": request.prompt,
            "answered": false,
            "round": request.round,
            "run_id": request.run_id,
            "decision": request.decision,
            "authority_revision": request.authority_revision,
        });
        if let Some(authority) = request.a2ui_action.as_ref() {
            payload["surface_id"] = json!(authority.surface_id);
            payload["block_id"] = json!(authority.block_id);
            payload["title"] = json!(authority.title);
            payload["timeout_seconds"] = json!(authority.timeout_seconds);
            payload["allowed_actions"] = json!(authority.allowed_actions);
            payload["surface_data"] = json!({
                "surface_id": authority.surface_id,
                "allowed_actions": authority.allowed_actions,
            });
        }
        let mut item = self.timeline_item(
            hitl_timeline_type(request.kind),
            conversation_id.to_string(),
            None,
            None,
            Some(request.prompt.clone()),
            payload,
        );
        item["requestId"] = json!(request.id);
        item["question"] = json!(request.prompt);
        item["answered"] = json!(false);
        self.append_timeline(conversation_id, item);
        Ok(Some(request))
    }

    #[allow(clippy::too_many_arguments)]
    async fn continue_after_hitl_with_generation(
        self: Arc<Self>,
        conversation: LocalConversation,
        message_id: String,
        goal: String,
        authoritative_run: Option<DesktopRun>,
        control: Arc<LocalRunControl>,
        plugin_generation: Option<Arc<ActivePlatformPluginGenerationLeaseV2>>,
    ) {
        let conversation_id = conversation.id.clone();
        *control.message_id.lock().expect("local run message") = Some(message_id.clone());
        self.bind_current_run_owner(
            &conversation_id,
            authoritative_run.as_ref().map(|run| run.id.as_str()),
            &control,
        );
        self.clear_suspended_operation_v2(
            &conversation_id,
            authoritative_run.as_ref().map(|run| run.id.as_str()),
        );
        let profile = match self.execution_profile(&conversation) {
            Ok(profile) => profile,
            Err(error) => {
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some(error.clone()),
                    json!({ "error": error }),
                );
                self.append_timeline(&conversation_id, item);
                self.release_agent_run(&conversation_id);
                return;
            }
        };
        let observer = Arc::new(LocalTimelineObserver::new(
            Arc::clone(&self),
            conversation_id.clone(),
            message_id.clone(),
            profile,
            goal.clone(),
        ));
        let (engine, plugin_metadata) = match self
            .agent_engine_for_role_with_boundary(
                &conversation,
                authoritative_run.as_ref(),
                None,
                &message_id,
                plugin_generation.clone(),
            )
            .await
        {
            Ok(engine) => engine,
            Err(error) => {
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some(error.clone()),
                    json!({ "error": error }),
                );
                self.append_timeline(&conversation_id, item);
                if let Some(run) = authoritative_run {
                    match self
                        .persist_authoritative_run_outcome(
                            &run,
                            DesktopRunStatus::Failed,
                            Some("execution environment is unavailable".to_string()),
                            &now_iso(),
                        )
                        .await
                    {
                        Ok(failed) => self.publish_run_status(&failed),
                        Err(error) => {
                            eprintln!("failed to persist resumed launch failure: {error}")
                        }
                    }
                }
                self.release_agent_run(&conversation_id);
                return;
            }
        };
        observer.set_plugin_metadata(plugin_metadata);
        let result = engine
            .run_observed_controlled(
                &conversation_id,
                &goal,
                Some(&conversation.project_id),
                observer.clone(),
                control,
            )
            .await;
        if let Err(error) = result.as_ref() {
            observer.complete_profile(&error.to_string(), false);
        }
        let mut run_result = match result {
            Ok(state) => Ok(state),
            Err(error) => {
                let message = error.to_string();
                let item = self.timeline_item(
                    "error",
                    conversation_id.clone(),
                    None,
                    None,
                    Some(message.clone()),
                    json!({ "error": message }),
                );
                self.append_timeline(&conversation_id, item);
                Err(message)
            }
        };
        if authoritative_run.is_none()
            && run_result
                .as_ref()
                .is_ok_and(|state| state.status == SessionStatus::Cancelled)
        {
            let item = self.timeline_item(
                "cancelled", conversation_id.clone(), Some(message_id.clone()), None, None,
                json!({"status":"cancelled", "conversation_id":conversation_id, "message_id":message_id}),
            );
            self.append_timeline(&conversation_id, item);
        }
        self.retain_suspended_operation_v2(
            &conversation_id,
            &message_id,
            authoritative_run.as_ref().map(|run| run.id.as_str()),
            run_result.as_ref().ok(),
            plugin_generation.as_ref(),
        );
        let hitl_persistence_error = run_result.as_ref().ok().and_then(|state| {
            self.persist_pending_hitl(
                &conversation_id,
                authoritative_run.as_ref().map(|run| run.id.as_str()),
                state,
            )
            .err()
        });
        if let Some(error) = hitl_persistence_error {
            eprintln!("failed to persist resumed HITL request: {error}");
            run_result = Err(format!("failed to persist resumed HITL request: {error}"));
            self.clear_suspended_operation_v2(
                &conversation_id,
                authoritative_run.as_ref().map(|run| run.id.as_str()),
            );
        }
        if let Some(run) = authoritative_run {
            let (status, error) = match run_result {
                Ok(state) => desktop_run_outcome(&state),
                Err(error) => (DesktopRunStatus::Failed, Some(error)),
            };
            match self
                .persist_authoritative_run_outcome(&run, status, error, &now_iso())
                .await
            {
                Ok(run) => self.publish_run_status(&run),
                Err(error) => eprintln!("failed to persist resumed local run result: {error}"),
            }
        }
        self.release_agent_run(&conversation_id);
    }

    #[cfg(test)]
    async fn llm(&self, tenant_id: &str) -> Result<Arc<dyn LlmPort>, String> {
        self.llm_for_scope(
            tenant_id,
            "local-project",
            "local-workspace",
            LlmWorkloadRole::Default,
        )
        .await
    }

    async fn llm_for_role(
        &self,
        conversation: &LocalConversation,
        role: LlmWorkloadRole,
    ) -> Result<Arc<dyn LlmPort>, String> {
        #[cfg(test)]
        if let Some(llm) = self
            .test_llm_override
            .lock()
            .expect("test LLM override")
            .clone()
        {
            return Ok(llm);
        }
        #[cfg(test)]
        if self.mock_llm_enabled.load(Ordering::Acquire) != 0 {
            return Ok(Arc::new(MockLocalLlm));
        }
        let Some(workspace_id) = conversation.workspace_id.as_deref() else {
            return Ok(self.llm_for_unbound_conversation(conversation));
        };
        if matches!(
            self.session_store.conversation_llm_route(&conversation.id),
            Ok(Some(_))
        ) {
            return Ok(self.llm_for_unbound_conversation(conversation));
        }
        self.llm_for_scope(
            &conversation.tenant_id,
            &conversation.project_id,
            workspace_id,
            role,
        )
        .await
    }

    async fn llm_for_scope(
        &self,
        tenant_id: &str,
        project_id: &str,
        workspace_id: &str,
        role: LlmWorkloadRole,
    ) -> Result<Arc<dyn LlmPort>, String> {
        #[cfg(test)]
        if self.mock_llm_enabled.load(Ordering::Acquire) != 0 {
            return Ok(Arc::new(MockLocalLlm));
        }
        let policy =
            workspace_core_bridge::workspace_policy(self, tenant_id, project_id, workspace_id)
                .await
                .map_err(|_| "Workspace Core policy authority is unavailable".to_string())?;
        Ok(self.llm_for_policy(tenant_id, &policy, role))
    }

    fn llm_for_policy(
        &self,
        tenant_id: &str,
        policy: &Value,
        role: LlmWorkloadRole,
    ) -> Arc<dyn LlmPort> {
        // Explicit workspace targets keep priority, and the tenant-level
        // runtime default (explicit selection, or the sole active binding in
        // local mode) always rides as the last-resort failover candidate. A
        // stale policy — targets referencing providers that no longer exist,
        // or roles that fail validation — must never disable a configured
        // tenant default: the user-visible state would be model_unconfigured
        // even though the provider catalog shows a healthy provider.
        let mut targets = routing_targets_for_role(policy, role).unwrap_or_default();
        if let Some(route) = self.selected_provider_route(tenant_id) {
            if !targets.contains(&route) {
                targets.push(route);
            }
        }
        let runtime = self
            .provider_runtime
            .lock()
            .expect("provider runtime state");
        let candidates = targets
            .into_iter()
            .filter_map(|target| {
                let provider_id = target.provider_id;
                let model_name = target.model_id;
                let key = ProviderRuntimeKey {
                    tenant_id: tenant_id.to_string(),
                    provider_id: provider_id.clone(),
                };
                let mut binding = runtime.bindings.get(&key)?.clone();
                binding.model = model_name.clone();
                llm_from_runtime_binding(binding, runtime.credentials.get(&key).cloned()).map(
                    |inner| {
                        Arc::new(MeteredLlm {
                            inner,
                            session_store: self.session_store.clone(),
                            provider_id,
                            tenant_id: tenant_id.to_string(),
                            model_name,
                        }) as Arc<dyn LlmPort>
                    },
                )
            })
            .collect::<Vec<_>>();
        drop(runtime);
        if !candidates.is_empty() {
            return FailoverLlm::from_candidates(candidates);
        }
        #[cfg(test)]
        if self.mock_llm_enabled.load(Ordering::Acquire) != 0 {
            return Arc::new(MockLocalLlm);
        }
        Arc::new(UnconfiguredLocalLlm)
    }

    fn timeline_item(
        &self,
        kind: &str,
        conversation_id: String,
        message_id: Option<String>,
        role: Option<&str>,
        content: Option<String>,
        payload: Value,
    ) -> Value {
        let event_time_us = Utc::now().timestamp_micros();
        let event_counter = self.next_event_counter();
        let mut item = json!({
            "id": format!("{kind}-{event_time_us}-{event_counter}"),
            "type": kind,
            "event_type": kind,
            "conversation_id": conversation_id,
            "eventTimeUs": event_time_us,
            "eventCounter": event_counter,
            "event_time_us": event_time_us,
            "event_counter": event_counter,
            "time_us": event_time_us,
            "counter": event_counter,
            "timestamp": event_time_us / 1000,
            "message_id": message_id,
            "payload": payload.clone(),
            "data": payload,
        });
        if let Some(role) = role {
            item["role"] = json!(role);
            item["data"]["role"] = json!(role);
        }
        if let Some(content) = content {
            item["content"] = json!(content);
            item["data"]["content"] = json!(item["content"].clone());
        }
        item
    }

    fn conversation_value(&self, conversation: &LocalConversation) -> Value {
        let execution_selection = self
            .session_store
            .execution_selection(&conversation.id)
            .ok()
            .flatten()
            .unwrap_or_default();
        let selected_agent_id = self
            .session_store
            .execution_selection(&conversation.id)
            .ok()
            .flatten()
            .and_then(|selection| selection.agent_id)
            .unwrap_or_else(|| "builtin:all-access".to_string());
        let latest_run = self
            .session_store
            .list_runs(&conversation.id)
            .ok()
            .and_then(|runs| runs.into_iter().next());
        let run_metadata = latest_run
            .as_ref()
            .and_then(|run| serde_json::to_value(run).ok())
            .unwrap_or(Value::Null);
        let environment_metadata = latest_run
            .as_ref()
            .and_then(|run| run.environment.as_ref())
            .and_then(|environment| serde_json::to_value(environment).ok())
            .unwrap_or_else(|| json!({ "kind": "local", "label": "Local runtime" }));
        let workspace_name: Option<String> = None;
        let llm_route_override = self
            .session_store
            .conversation_llm_route(&conversation.id)
            .ok()
            .flatten();
        let llm_model_override = llm_route_override
            .as_ref()
            .map(|route| route.model_id.as_str());
        json!({
            "id": conversation.id,
            "project_id": conversation.project_id,
            "tenant_id": conversation.tenant_id,
            "user_id": "local-user",
            "title": conversation.title,
            "status": "active",
            "message_count": self
                .session_store
                .timeline_count(&conversation.id)
                .unwrap_or(0),
            "created_at": conversation.created_at,
            "updated_at": conversation.updated_at,
            "summary": null,
            "agent_config": {
                "selected_agent_id": selected_agent_id,
                "capability_mode": conversation.capability_mode,
                "approval_mode": self.session_store.conversation_approval_mode(&conversation.id).ok().flatten(),
                "llm_model_override": llm_model_override,
                "llm_route_override": llm_route_override,
            },
            "execution_selection": execution_selection,
            "metadata": {
                "runtime": "local",
                "capability_mode": conversation.capability_mode,
                "run": run_metadata,
                "environment": environment_metadata,
            },
            "conversation_mode": "workspace",
            "current_mode": conversation.current_mode,
            "workspace_id": conversation.workspace_id,
            "linked_workspace_task_id": null,
            "workspace_name": workspace_name,
            "participant_agents": std::iter::once(selected_agent_id.clone())
                .chain(self.subagent_controls.participants(&conversation.id))
                .collect::<Vec<_>>(),
            "coordinator_agent_id": selected_agent_id,
            "focused_agent_id": selected_agent_id,
        })
    }
}

#[cfg(feature = "legacy-business")]
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../plugins/business/workspace/desktop-sidecar/workspaces.rs"
));
#[cfg(feature = "legacy-business")]
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../plugins/business/agent/desktop-sidecar/providers.rs"
));
#[cfg(feature = "legacy-business")]
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../plugins/business/agent/desktop-sidecar/conversations.rs"
));
#[cfg(feature = "legacy-business")]
include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../../plugins/business/environments/desktop-sidecar/sandbox.rs"
));

// Both profiles use the production router with mandatory generation admission here.
#[cfg(all(test, not(feature = "legacy-business")))]
use local_router as local_router_with_generation_required;

fn local_router(state: Arc<LocalRuntimeState>) -> Router {
    #[cfg(feature = "legacy-business")]
    if state.profile == SidecarProfile::Compat {
        #[cfg(test)]
        {
            let admission =
                PlatformPluginRouteAdmissionV2::optional_for_unit_tests(Arc::clone(&state));
            return local_router_with_generation_admission(state, admission);
        }
        #[cfg(not(test))]
        return local_router_with_generation_required(state);
    }
    let health = Router::new().route("/health", get(|| async { StatusCode::NO_CONTENT }));
    let public_routes = if state.profile == SidecarProfile::Full {
        let scoped = Router::new()
            .merge(local_plugin_routes_v2::router())
            .merge(local_plugin_instances_v2::router())
            .merge(harness_v2_routes::router())
            .fallback(signed_project_http::dispatch)
            .layer(middleware::from_fn_with_state(
                PlatformPluginRouteAdmissionV2::required(Arc::clone(&state)),
                platform_plugin_route_admission_v2::require_generation_v2,
            ))
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state),
                require_active_scope,
            ))
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state),
                require_user_session,
            ))
            .layer(middleware::from_fn_with_state(
                Arc::clone(&state),
                signed_project_http::cloud,
            ));
        health.merge(scoped)
    } else {
        health
    };
    let app = public_routes
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_launch_capability,
        ))
        .layer(local_cors_layer())
        .with_state(Arc::clone(&state));
    if state.profile == SidecarProfile::Full {
        app.merge(workspace_core_bridge::router(state))
    } else {
        app
    }
}

#[derive(Debug, Default, Deserialize)]
struct ManagedResourceListQuery {
    tenant_id: Option<String>,
    project_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LlmProviderMutation {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    provider_type: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    auth_method: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    environment_variable: Option<String>,
    #[serde(default)]
    llm_model: Option<String>,
    #[serde(default)]
    allowed_models: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    embedding_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_input_models: Option<Vec<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "llm_request_timeout::deserialize_milliseconds"
    )]
    request_timeout_ms: Option<u64>,
    #[serde(default)]
    is_active: Option<bool>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmProviderDeleteAction {
    expected_revision: u64,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmProviderDraftProbe {
    name: String,
    provider_type: String,
    base_url: String,
    #[serde(default = "default_provider_auth_method")]
    auth_method: String,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    environment_variable: Option<String>,
    #[serde(default, rename = "is_active")]
    _is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LlmProviderProbeAction {
    expected_revision: u64,
}

fn default_provider_auth_method() -> String {
    "api_key".to_string()
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
struct LlmRouteTarget {
    provider_id: String,
    model_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LlmRoutingRoles {
    default: Option<LlmRouteTarget>,
    fast: Option<LlmRouteTarget>,
    coding: Option<LlmRouteTarget>,
    vision: Option<LlmRouteTarget>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum LlmWorkloadRole {
    Default,
    Fast,
    Coding,
    Vision,
}

impl LlmWorkloadRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Fast => "fast",
            Self::Coding => "coding",
            Self::Vision => "vision",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
struct LlmProviderTypeDescriptor {
    provider_type: &'static str,
    operation_type: &'static str,
    probe_supported: bool,
    auth_methods: &'static [&'static str],
    unavailable_auth_methods: &'static [&'static str],
}

const LOCAL_LLM_PROVIDER_TYPES: &[LlmProviderTypeDescriptor] = &[
    LlmProviderTypeDescriptor {
        provider_type: "openai",
        operation_type: "llm",
        probe_supported: true,
        auth_methods: &["api_key", "environment", "none"],
        unavailable_auth_methods: &["oauth"],
    },
    LlmProviderTypeDescriptor {
        provider_type: "anthropic",
        operation_type: "llm",
        probe_supported: true,
        auth_methods: &["api_key", "environment", "none"],
        unavailable_auth_methods: &["oauth"],
    },
    LlmProviderTypeDescriptor {
        provider_type: "openai_compatible",
        operation_type: "llm",
        probe_supported: true,
        auth_methods: &["api_key", "environment", "none"],
        unavailable_auth_methods: &[],
    },
];

#[derive(Debug, Default, Serialize)]
struct LocalLlmProviderModels {
    chat: Vec<String>,
    embedding: Vec<String>,
    rerank: Vec<String>,
}

#[derive(Debug, Serialize)]
struct LocalLlmProviderModelsResponse {
    provider_type: String,
    models: LocalLlmProviderModels,
    source: Option<&'static str>,
}

#[cfg(feature = "legacy-business")]
fn static_local_roster(provider_type: &str) -> LocalLlmProviderModels {
    const ROSTER_JSON: &str =
        include_str!("../../../../../../src/infrastructure/llm/static_provider_models.json");
    static ROSTER: OnceLock<serde_json::Map<String, Value>> = OnceLock::new();
    let roster = ROSTER.get_or_init(|| {
        serde_json::from_str(ROSTER_JSON).expect("static provider model roster must parse")
    });
    let Some(entry) = roster.get(provider_type).and_then(Value::as_object) else {
        return LocalLlmProviderModels::default();
    };
    LocalLlmProviderModels {
        chat: string_list(entry.get("chat")),
        embedding: string_list(entry.get("embedding")),
        rerank: string_list(entry.get("rerank")),
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RuntimeProviderSelectionRequest {
    expected_revision: u64,
    #[serde(default, rename = "expected_policy_revision")]
    _expected_policy_revision: Option<u64>,
}

async fn select_llm_provider_runtime(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(provider_id): Path<String>,
    Json(request): Json<RuntimeProviderSelectionRequest>,
) -> LocalJsonResult {
    ensure_provider_manager(&authenticated)?;
    let tenant_id = &authenticated.workspace.tenant_id;
    let mut runtime = state
        .provider_runtime
        .lock()
        .map_err(|error| local_store_error(error.to_string()))?;
    let provider = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            tenant_id,
            &provider_id,
        )
        .map_err(local_store_error)?
        .ok_or_else(|| resource_registry_error(ResourceRegistryError::NotFound))?;
    let binding = runtime_binding_from_provider(&provider).ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": "provider connection must be active and configured before runtime selection"
            })),
        )
    })?;
    let key = ProviderRuntimeKey {
        tenant_id: tenant_id.clone(),
        provider_id: provider_id.clone(),
    };
    if binding.auth_method != "none" && !runtime.credentials.contains_key(&key) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": "provider credentials are required before runtime selection"
            })),
        ));
    }
    let stored = state
        .session_store
        .select_llm_provider(
            tenant_id,
            &provider_id,
            request.expected_revision,
            Utc::now().timestamp_millis(),
        )
        .map_err(resource_registry_error)?;
    runtime.bindings.insert(key.clone(), binding.clone());
    runtime.selections.insert(tenant_id.clone(), provider_id);
    let credential_configured = runtime.configured_credentials.contains(&key);
    Ok(Json(provider_with_runtime_state(
        stored,
        true,
        Some(&binding),
        credential_configured,
        runtime.probes.get(&key),
    )))
}

fn provider_credential_store_error(
    error: ProviderCredentialStoreError,
) -> (StatusCode, Json<Value>) {
    let status = match error {
        ProviderCredentialStoreError::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
        ProviderCredentialStoreError::InvalidKey
        | ProviderCredentialStoreError::InvalidRecord
        | ProviderCredentialStoreError::UnsupportedVersion
        | ProviderCredentialStoreError::CorruptRecord => StatusCode::INTERNAL_SERVER_ERROR,
    };
    let (code, detail) = match error {
        ProviderCredentialStoreError::Unavailable => (
            "provider_credential_store_unavailable",
            "the encrypted application vault is unavailable; check desktop app-data access and retry",
        ),
        ProviderCredentialStoreError::InvalidKey
        | ProviderCredentialStoreError::InvalidRecord => (
            "provider_credential_store_invalid_record",
            "the provider credential record is invalid; reconnect the provider credential",
        ),
        ProviderCredentialStoreError::UnsupportedVersion => (
            "provider_credential_store_unsupported_version",
            "the provider credential record version is unsupported; update the desktop client and reconnect the provider credential",
        ),
        ProviderCredentialStoreError::CorruptRecord => (
            "provider_credential_store_integrity_failure",
            "the provider credential record failed integrity validation; reconnect the provider credential",
        ),
    };
    (
        status,
        Json(json!({
            "code": code,
            "detail": detail,
        })),
    )
}

async fn validate_llm_provider(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(provider_id): Path<String>,
    Json(request): Json<LlmProviderProbeAction>,
) -> LocalJsonResult {
    ensure_provider_manager(&authenticated)?;
    let result = probe_saved_llm_provider(
        Arc::clone(&state),
        &authenticated,
        &provider_id,
        request.expected_revision,
    )
    .await?;
    let runtime = state
        .provider_runtime
        .lock()
        .map_err(|error| local_store_error(error.to_string()))?;
    let key = ProviderRuntimeKey {
        tenant_id: authenticated.workspace.tenant_id.clone(),
        provider_id,
    };
    let binding = runtime.bindings.get(&key);
    let credential_configured = runtime.configured_credentials.contains(&key);
    let selected = runtime
        .selections
        .get(&authenticated.workspace.tenant_id)
        .is_some_and(|selected| selected == &key.provider_id);
    let catalog = provider_probe_catalog(
        &result.provider_type,
        Some(&key.provider_id),
        &result.outcome,
        &result.last_check,
        Some(&result.provider),
    );
    Ok(Json(json!({
        "provider": provider_with_runtime_state(
            result.provider,
            selected,
            binding,
            credential_configured,
            runtime.probes.get(&key),
        ),
        "status": result.outcome.status,
        "probed": result.probed,
        "detail": result.outcome.detail,
        "last_check": result.last_check,
        "response_time_ms": result.outcome.response_time_ms,
        "error_code": result.outcome.error_code,
        "error_message": result.outcome.error_code.map(|_| result.outcome.detail),
        "catalog": catalog,
    })))
}

async fn discover_llm_provider_models(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(provider_id): Path<String>,
    Json(request): Json<LlmProviderProbeAction>,
) -> LocalJsonResult {
    ensure_provider_manager(&authenticated)?;
    let result = probe_saved_llm_provider(
        state,
        &authenticated,
        &provider_id,
        request.expected_revision,
    )
    .await?;
    Ok(Json(provider_probe_catalog(
        &result.provider_type,
        Some(&provider_id),
        &result.outcome,
        &result.last_check,
        Some(&result.provider),
    )))
}

struct SavedProviderProbeResult {
    provider: Value,
    provider_type: String,
    outcome: ProviderProbeOutcome,
    last_check: String,
    probed: bool,
}

async fn probe_saved_llm_provider(
    state: Arc<LocalRuntimeState>,
    authenticated: &AuthenticatedContext,
    provider_id: &str,
    expected_revision: u64,
) -> Result<SavedProviderProbeResult, (StatusCode, Json<Value>)> {
    let tenant_id = authenticated.workspace.tenant_id.clone();
    let provider = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            &tenant_id,
            provider_id,
        )
        .map_err(local_store_error)?
        .ok_or_else(|| resource_registry_error(ResourceRegistryError::NotFound))?;
    let revision = provider
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if revision != expected_revision {
        return Err(provider_probe_revision_conflict(
            expected_revision,
            revision,
        ));
    }
    let binding_snapshot = provider_probe_binding(&provider)?;
    let provider_type = binding_snapshot.provider_type.clone();
    let base_url = binding_snapshot.base_url.clone();
    let auth_method = binding_snapshot.auth_method.clone();
    let binding_digest = binding_snapshot.binding_digest.clone();
    let key = ProviderRuntimeKey {
        tenant_id: tenant_id.clone(),
        provider_id: provider_id.to_string(),
    };
    let credential = if auth_method == "api_key" {
        let runtime_credential = {
            let runtime = state
                .provider_runtime
                .lock()
                .map_err(|error| local_store_error(error.to_string()))?;
            runtime.credentials.get(&key).cloned()
        };
        if runtime_credential.is_some() {
            runtime_credential
        } else {
            let broker = state.provider_credentials.clone();
            let tenant_id = tenant_id.clone();
            let provider_id = provider_id.to_string();
            let binding_digest = binding_digest.clone();
            tokio::task::spawn_blocking(move || {
                broker.load(&tenant_id, &provider_id, revision, &binding_digest)
            })
            .await
            .map_err(|_| {
                provider_credential_store_error(ProviderCredentialStoreError::Unavailable)
            })?
            .map_err(provider_credential_store_error)?
        }
    } else if auth_method == "environment" {
        resolved_environment_credential(&provider)
    } else {
        None
    };
    let (outcome, probed) = if matches!(auth_method.as_str(), "api_key" | "environment")
        && credential.is_none()
    {
        (
            ProviderProbeOutcome {
                status: "needs_credentials",
                detail: if auth_method == "environment" {
                    "The referenced environment variable is unavailable in this runtime."
                } else {
                    "The saved provider credential is unavailable. Enter it again before testing."
                },
                error_code: Some("credential_unavailable"),
                response_time_ms: 0,
                models: Vec::new(),
            },
            false,
        )
    } else {
        (
            state
                .provider_probe
                .probe(ProviderProbeRequest {
                    provider_type: provider_type.clone(),
                    base_url,
                    auth_method: provider_probe_auth_method(&auth_method).to_string(),
                    credential,
                })
                .await,
            true,
        )
    };
    // Provider mutations acquire the same runtime mutex before changing SQLite. Holding it for
    // this final synchronous compare-and-store closes the revision recheck/write race without
    // ever carrying a std::sync::MutexGuard across an await.
    let mut runtime = state
        .provider_runtime
        .lock()
        .map_err(|error| local_store_error(error.to_string()))?;
    let current = state
        .session_store
        .managed_resource(
            ManagedResourceKind::Provider,
            "tenant",
            &tenant_id,
            provider_id,
        )
        .map_err(local_store_error)?
        .ok_or_else(|| resource_registry_error(ResourceRegistryError::NotFound))?;
    let current_revision = current.get("revision").and_then(Value::as_u64).unwrap_or(0);
    let current_digest = provider_probe_binding(&current)
        .ok()
        .map(|binding| binding.binding_digest);
    if current_revision != revision || current_digest.as_deref() != Some(&binding_digest) {
        return Err(provider_probe_revision_conflict(revision, current_revision));
    }
    let last_check = now_iso();
    runtime.probes.insert(
        key,
        ProviderProbeSnapshot {
            provider_revision: revision,
            binding_digest,
            status: outcome.status.to_string(),
            detail: outcome.detail.to_string(),
            last_check: last_check.clone(),
            response_time_ms: outcome.response_time_ms,
            error_code: outcome.error_code.map(str::to_string),
        },
    );
    drop(runtime);
    Ok(SavedProviderProbeResult {
        provider: current,
        provider_type,
        outcome,
        last_check,
        probed,
    })
}

fn provider_probe_binding(
    provider: &Value,
) -> Result<ProviderProbeBindingSnapshot, (StatusCode, Json<Value>)> {
    let provider_type = provider
        .get("provider_type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if !runtime_provider_supported(&provider_type) {
        return Err(provider_probe_request_error(
            "unsupported local provider type",
        ));
    }
    let base_url = provider
        .get("base_url")
        .and_then(Value::as_str)
        .ok_or_else(|| provider_probe_request_error("provider base URL is required"))?;
    let base_url = normalized_runtime_provider_base_url(&provider_type, base_url)?;
    let auth_method = provider
        .get("auth_method")
        .and_then(Value::as_str)
        .unwrap_or("api_key")
        .trim()
        .to_lowercase();
    if !matches!(auth_method.as_str(), "api_key" | "environment" | "none") {
        return Err(provider_probe_request_error(
            "unsupported local provider auth method",
        ));
    }
    let environment_variable = if auth_method == "environment" {
        let variable = provider_environment_variable(provider)
            .ok_or_else(|| provider_probe_request_error("environment variable name is required"))?;
        Some(normalized_provider_environment_variable(
            &provider_type,
            &base_url,
            variable,
        )?)
    } else {
        None
    };
    let digest = provider_connection_binding_digest(
        &provider_type,
        &base_url,
        &auth_method,
        environment_variable.as_deref(),
    );
    Ok(ProviderProbeBindingSnapshot {
        provider_type,
        base_url,
        auth_method,
        binding_digest: digest,
    })
}

fn provider_probe_catalog(
    provider_type: &str,
    provider_id: Option<&str>,
    outcome: &ProviderProbeOutcome,
    discovered_at: &str,
    provider: Option<&Value>,
) -> Value {
    let embedding = if outcome.healthy() {
        provider.and_then(provider_embedding_declaration::model)
    } else {
        None
    };
    let audio_input = if outcome.healthy() {
        provider
            .map(provider_audio_declaration::models)
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let source = outcome
        .healthy()
        .then_some(if embedding.is_some() || !audio_input.is_empty() {
            "provider-api+explicit-configuration"
        } else {
            "provider-api"
        });
    let chat = outcome
        .models
        .iter()
        .map(|model| model.id.as_str())
        .collect::<Vec<_>>();
    json!({
        "provider_type": provider_type,
        "provider_id": provider_id,
        "availability": if outcome.healthy() { "available" } else { "unavailable" },
        "source": source,
        "discovered_at": discovered_at,
        "detail": outcome.detail,
        "models": {
            "chat": chat,
            "embedding": embedding.into_iter().collect::<Vec<_>>(),
            "audio_input": audio_input,
            "rerank": [],
        },
    })
}

fn provider_configuration_status(
    provider: &Value,
    binding: Option<&ProviderRuntimeBinding>,
    credential_configured: bool,
) -> &'static str {
    if provider.get("is_active").and_then(Value::as_bool) != Some(true) {
        return "disabled";
    }
    if runtime_binding_from_provider(provider).is_none() {
        return "not_configured";
    }
    let Some(binding) = binding else {
        return "not_configured";
    };
    let auth_method = provider
        .get("auth_method")
        .and_then(Value::as_str)
        .unwrap_or("api_key");
    if auth_method != "none" && !credential_configured {
        return "needs_credentials";
    }
    debug_assert_eq!(binding.auth_method, auth_method);
    "configuration_valid"
}

fn provider_with_runtime_state(
    mut provider: Value,
    selected: bool,
    binding: Option<&ProviderRuntimeBinding>,
    credential_configured: bool,
    probe: Option<&ProviderProbeSnapshot>,
) -> Value {
    let auth_method = provider
        .get("auth_method")
        .and_then(Value::as_str)
        .unwrap_or("api_key");
    let credential_configured = auth_method == "none" || credential_configured;
    let status = provider_configuration_status(&provider, binding, credential_configured);
    let provider_revision = provider
        .get("revision")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let current_binding_digest = provider_probe_binding(&provider)
        .ok()
        .map(|binding| binding.binding_digest);
    let probe = probe.filter(|probe| {
        probe.provider_revision == provider_revision
            && current_binding_digest.as_deref() == Some(probe.binding_digest.as_str())
    });
    let credential_source = match auth_method {
        "none" => "none",
        "environment" => "environment",
        _ => "application_vault",
    };
    if let Some(object) = provider.as_object_mut() {
        object
            .entry("request_timeout_ms")
            .or_insert(json!(llm_request_timeout::DEFAULT_REQUEST_TIMEOUT_MS));
        object.insert("credential_source".to_string(), json!(credential_source));
        object.insert(
            "credential_configured".to_string(),
            json!(credential_configured),
        );
        object.insert("runtime_selected".to_string(), json!(selected));
        object.insert(
            "health_status".to_string(),
            json!(probe.map_or(status, |probe| probe.status.as_str())),
        );
        if let Some(probe) = probe {
            object.insert("health_last_check".to_string(), json!(probe.last_check));
            object.insert(
                "response_time_ms".to_string(),
                json!(probe.response_time_ms),
            );
            object.insert("health_detail".to_string(), json!(probe.detail));
            object.insert("error_code".to_string(), json!(probe.error_code));
            object.insert(
                "error_message".to_string(),
                json!(probe.error_code.as_ref().map(|_| probe.detail.as_str())),
            );
        }
    }
    provider
}

#[derive(Deserialize)]
struct ListConversationsQuery {
    project_id: Option<String>,
    workspace_id: Option<String>,
    #[serde(default)]
    unbound_only: bool,
    limit: Option<usize>,
    offset: Option<usize>,
}

#[derive(Deserialize)]
struct CreateConversationBody {
    project_id: String,
    title: Option<String>,
    #[serde(default)]
    agent_config: CreateConversationAgentConfig,
}

#[derive(Default, Deserialize)]
struct CreateConversationAgentConfig {
    #[serde(default)]
    capability_mode: ConversationCapabilityMode,
    selected_agent_id: Option<String>,
    #[serde(default)]
    llm_model_override: Option<String>,
    #[serde(default)]
    llm_route_override: Option<LlmRouteTarget>,
}

#[derive(Debug, Default, PartialEq, Eq)]
enum WorkspaceIdPatch {
    #[default]
    Missing,
    Null,
    Value(String),
}

impl<'de> Deserialize<'de> for WorkspaceIdPatch {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct WorkspaceIdPatchVisitor;

        impl<'de> Visitor<'de> for WorkspaceIdPatchVisitor {
            type Value = WorkspaceIdPatch;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a workspace ID string or null")
            }

            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(WorkspaceIdPatch::Null)
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(WorkspaceIdPatch::Null)
            }

            fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
            where
                D: Deserializer<'de>,
            {
                String::deserialize(deserializer).map(WorkspaceIdPatch::Value)
            }
        }

        deserializer.deserialize_option(WorkspaceIdPatchVisitor)
    }
}

#[derive(Deserialize)]
struct ConversationModeBody {
    #[serde(default)]
    workspace_id: WorkspaceIdPatch,
    capability_mode: Option<ConversationCapabilityMode>,
}

#[derive(Default, Deserialize)]
struct ConversationConfigBody {
    #[serde(
        default,
        deserialize_with = "execution_selection_patch::deserialize_patch"
    )]
    execution_selection: Option<execution_selection_patch::ExecutionSelectionPatch>,
    #[serde(default)]
    selected_agent_id: Option<String>,
    #[serde(default)]
    #[serde(deserialize_with = "approval_config::deserialize_present")]
    llm_model_override: Option<Option<String>>,
    #[serde(default, deserialize_with = "approval_config::deserialize_present")]
    llm_route_override: Option<Option<LlmRouteTarget>>,
    #[serde(default, deserialize_with = "approval_config::deserialize_mode")]
    approval_mode: Option<approval_config::ApprovalMode>,
}

#[derive(Deserialize)]
struct ConversationMessagesQuery {
    project_id: String,
    limit: Option<i64>,
    from_time_us: Option<i64>,
    from_counter: Option<i64>,
    before_time_us: Option<i64>,
    before_counter: Option<i64>,
}

struct ValidatedConversationMessagesQuery {
    project_id: String,
    limit: usize,
    from: Option<DesktopTimelineCursor>,
    before: Option<DesktopTimelineCursor>,
}

impl ConversationMessagesQuery {
    fn validated(&self) -> Result<ValidatedConversationMessagesQuery, (StatusCode, Json<Value>)> {
        let project_id = self.project_id.trim();
        if project_id.is_empty() {
            return Err(conversation_messages_query_error("project_id is required"));
        }
        let limit = self.limit.unwrap_or(DEFAULT_TIMELINE_LIMIT);
        if !(1..=MAX_TIMELINE_LIMIT).contains(&limit) {
            return Err(conversation_messages_query_error(
                "limit must be between 1 and 500",
            ));
        }
        let from_time_us = self.from_time_us.unwrap_or_default();
        let from_counter = self.from_counter.unwrap_or_default();
        if from_time_us < 0 || from_counter < 0 {
            return Err(conversation_messages_query_error(
                "from cursors must be greater than or equal to 0",
            ));
        }
        if self.before_time_us.is_some_and(|value| value < 0)
            || self.before_counter.is_some_and(|value| value < 0)
        {
            return Err(conversation_messages_query_error(
                "before cursors must be greater than or equal to 0",
            ));
        }
        let limit = usize::try_from(limit)
            .map_err(|_| conversation_messages_query_error("limit must be between 1 and 500"))?;
        let before = self.before_time_us.map(|time_us| DesktopTimelineCursor {
            time_us,
            counter: self.before_counter.unwrap_or_default(),
        });
        let from = (from_time_us > 0).then_some(DesktopTimelineCursor {
            time_us: from_time_us,
            counter: from_counter,
        });
        Ok(ValidatedConversationMessagesQuery {
            project_id: project_id.to_string(),
            limit,
            from,
            before,
        })
    }
}

fn conversation_messages_query_error(detail: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "detail": detail })),
    )
}

#[derive(Deserialize)]
struct SwitchPlanModeBody {
    conversation_id: String,
    mode: ConversationRunMode,
}

#[derive(Deserialize)]
struct RunConversationBody {
    message: String,
    #[serde(default, deserialize_with = "message_display::deserialize")]
    display_content: Option<String>,
    message_id: Option<String>,
    project_id: Option<String>,
    #[serde(default)]
    workload_role: Option<LlmWorkloadRole>,
    agent_id: Option<String>,
    forced_skill_name: Option<String>,
    subagent_id: Option<String>,
}

fn client_turn_payload_hash(
    conversation_id: &str,
    project_id: &str,
    message: &str,
    workload_role: Option<LlmWorkloadRole>,
    selection: &execution_selection::ExecutionSelection,
    display_content: Option<&str>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"agistack-local-client-turn:v2\0");
    for value in [
        conversation_id,
        project_id,
        message,
        workload_role.map_or("auto", LlmWorkloadRole::as_str),
        selection.agent_id.as_deref().unwrap_or(""),
        selection.forced_skill_id.as_deref().unwrap_or(""),
        selection.subagent_id.as_deref().unwrap_or(""),
    ] {
        hasher.update((value.len() as u64).to_be_bytes());
        hasher.update(value.as_bytes());
    }
    // Omitted metadata keeps the legacy request fingerprint for persisted retries.
    if let Some(display) = display_content {
        hasher.update(b"display_content\0");
        hasher.update((display.len() as u64).to_be_bytes());
        hasher.update(display.as_bytes());
    }
    format!("{:x}", hasher.finalize())
}

async fn run_conversation_message(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    plugin_generation: Option<Extension<Arc<ActivePlatformPluginGenerationLeaseV2>>>,
    Path(conversation_id): Path<String>,
    Json(body): Json<RunConversationBody>,
) -> LocalJsonResult {
    let message_id = match body.message_id {
        Some(message_id) if message_id.trim().is_empty() || message_id.chars().count() > 255 => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "code": "INVALID_MESSAGE_ID",
                    "detail": "message_id must be a non-empty string of at most 255 characters",
                })),
            ));
        }
        Some(message_id) => message_id,
        None => format!("local-message-{}", Uuid::new_v4()),
    };
    let conversation = scoped_conversation(&state, &authenticated, &conversation_id)?;
    local_feature_authority_v2::require_feature(
        &state,
        &authenticated,
        "builtin-desktop-feature-agent-workspace-tenant-agent-workspace",
    )
    .map_err(|code| {
        (
            StatusCode::CONFLICT,
            Json(json!({"code":code,"detail":"Agent workspace is unavailable"})),
        )
    })?;
    if let Some(project_id) = body.project_id.as_deref() {
        ensure_active_project(&authenticated, project_id)?;
    }
    let project_id = conversation.project_id.clone();
    let selection = execution_selection::ExecutionSelection {
        agent_id: body.agent_id,
        forced_skill_id: body.forced_skill_name,
        subagent_id: body.subagent_id,
    }
    .normalized()
    .map_err(local_bad_request)?;
    if conversation.current_mode == ConversationRunMode::Build {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "build messages require /api/v1/agent/plans/approve-and-start"
            })),
        ));
    }
    let payload_hash = client_turn_payload_hash(
        &conversation_id,
        &project_id,
        &body.message,
        body.workload_role,
        &selection,
        body.display_content.as_deref(),
    );
    let created = state
        .session_store
        .claim_client_turn(&conversation_id, &message_id, &payload_hash, &now_iso())
        .map_err(|error| match error {
            DesktopClientTurnClaimError::PayloadConflict => (
                StatusCode::CONFLICT,
                Json(json!({
                    "code": "MESSAGE_ID_CONFLICT",
                    "detail": "message_id is already bound to a different request",
                    "message_id": message_id,
                })),
            ),
            DesktopClientTurnClaimError::Storage(error) => local_store_error(error),
        })?;
    if !created {
        return Ok(Json(json!({
            "queued": false,
            "created": false,
            "replayed": true,
            "message_id": message_id,
        })));
    }
    state
        .session_store
        .save_execution_selection(&conversation_id, &message_id, &selection, &now_iso())
        .map_err(local_store_error)?;
    let run_state = Arc::clone(&state);
    let response_message_id = message_id.clone();
    let plugin_generation = plugin_generation.map(|Extension(generation)| generation);
    let knowledge_authorization = knowledge_authority_v2::agent_access::RunAuthorization::capture(
        authenticated,
        plugin_generation.clone(),
        &conversation,
        &message_id,
        None,
    );
    tokio::spawn(async move {
        knowledge_authority_v2::agent_access::scope(knowledge_authorization, async move {
            run_state
                .run_agent_message_for_role_with_generation(
                    conversation_id,
                    project_id,
                    body.message,
                    message_id,
                    body.workload_role,
                    None,
                    None,
                    plugin_generation,
                    body.display_content,
                )
                .await;
        })
        .await;
    });
    Ok(Json(json!({
        "queued": true,
        "created": true,
        "replayed": false,
        "message_id": response_message_id,
    })))
}

#[derive(Deserialize)]
struct ApprovePlanAndStartBody {
    conversation_id: String,
    project_id: String,
    plan_version_id: String,
    expected_plan_version: i64,
    permission_profile: DesktopPermissionProfile,
    message: String,
    message_id: String,
    idempotency_key: String,
    #[serde(default)]
    environment: Option<ExecutionEnvironmentBody>,
}

#[derive(Deserialize)]
struct ExecutionEnvironmentBody {
    kind: DesktopExecutionEnvironmentKind,
}

#[derive(Deserialize)]
struct RunChangesQuery {
    expected_revision: u64,
}

#[derive(Deserialize)]
struct CreateRunInputBody {
    expected_run_revision: u64,
    message: String,
    message_id: String,
    idempotency_key: String,
    delivery: RunInputDelivery,
    #[serde(default)]
    references: Vec<RunInputReference>,
    #[serde(default)]
    context_items: Vec<ComposerContextItem>,
}

fn invalid_composer_context(detail: &'static str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "detail": detail })),
    )
}

fn unavailable_plugin_composer_context(
    error: PlatformPluginAvailabilityV2Error,
    generation: Option<&platform_plugin_authority_v2::ActivePlatformPluginGenerationDescriptorV2>,
) -> (StatusCode, Json<Value>) {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "detail": {
                "code": error.code(),
                "message": error.message(),
                "target": "desktop-sidecar",
                "generation": generation,
            },
        })),
    )
}

fn validate_composer_context_authority(
    state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    workspace_id: &str,
    items: &[ComposerContextItem],
    plugin_generation: Option<&ActivePlatformPluginGenerationLeaseV2>,
) -> Result<(), (StatusCode, Json<Value>)> {
    for item in items {
        let available = match item.kind {
            ComposerContextKind::Attachment => item.resource_id.starts_with("file:"),
            ComposerContextKind::Command => {
                matches!(
                    item.resource_id.as_str(),
                    "/plan" | "/review" | "/verify" | "/summarize"
                )
            }
            ComposerContextKind::Thread => state
                .session_store
                .conversation(&item.resource_id)
                .map_err(local_store_error)?
                .is_some_and(|thread| {
                    thread.project_id == authenticated.workspace.project_id
                        && thread.workspace_id.as_deref() == Some(workspace_id)
                }),
            ComposerContextKind::Agent => {
                let execution_slot = item
                    .metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("execution_slot"))
                    .and_then(Value::as_str);
                if execution_slot == Some("subagent") {
                    state
                        .session_store
                        .managed_resource(
                            ManagedResourceKind::SubAgent,
                            "tenant",
                            &authenticated.workspace.tenant_id,
                            &item.resource_id,
                        )
                        .map_err(local_store_error)?
                        .is_some_and(|resource| {
                            subagent_scope::is_visible_in_project(
                                &resource,
                                &authenticated.workspace.project_id,
                            ) && resource.get("enabled").and_then(Value::as_bool) == Some(true)
                                && resource.get("status").and_then(Value::as_str) == Some("active")
                        })
                } else {
                    state
                        .session_store
                        .managed_resource(
                            ManagedResourceKind::Agent,
                            "project",
                            &authenticated.workspace.project_id,
                            &item.resource_id,
                        )
                        .map_err(local_store_error)?
                        .is_some_and(|resource| {
                            resource.get("enabled").and_then(Value::as_bool) != Some(false)
                                && resource.get("status").and_then(Value::as_str)
                                    != Some("disabled")
                        })
                }
            }
            ComposerContextKind::Skill => {
                let tenant_skill = state
                    .session_store
                    .managed_resource(
                        ManagedResourceKind::Skill,
                        "tenant",
                        &authenticated.workspace.tenant_id,
                        &item.resource_id,
                    )
                    .map_err(local_store_error)?;
                let project_skill = state
                    .session_store
                    .managed_resource(
                        ManagedResourceKind::Skill,
                        "project",
                        &authenticated.workspace.project_id,
                        &item.resource_id,
                    )
                    .map_err(local_store_error)?;
                [tenant_skill, project_skill]
                    .into_iter()
                    .flatten()
                    .any(|resource| {
                        resource.get("status").and_then(Value::as_str) == Some("active")
                    })
            }
            ComposerContextKind::Plugin => {
                let generation = plugin_generation.ok_or_else(|| {
                    unavailable_plugin_composer_context(
                        PlatformPluginAvailabilityV2Error::GenerationUnavailable,
                        None,
                    )
                })?;
                generation
                    .plugin_availability(
                        &item.resource_id,
                        &authenticated.workspace.tenant_id,
                        &authenticated.workspace.project_id,
                    )
                    .map_err(|error| {
                        unavailable_plugin_composer_context(error, Some(generation.descriptor()))
                    })?;
                true
            }
        };
        if !available {
            return Err(invalid_composer_context(
                "context resource is unavailable in the active workspace",
            ));
        }
    }
    Ok(())
}

async fn list_run_inputs(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    Path(run_id): Path<String>,
) -> LocalJsonResult {
    let run = state
        .session_store
        .run(&run_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "run not found" })),
            )
        })?;
    ensure_active_project(&authenticated, &run.project_id)?;
    let inputs = state
        .session_store
        .list_run_inputs(&run_id)
        .map_err(local_store_error)?;
    Ok(Json(json!({
        "run_id": run.id,
        "run_revision": run.revision,
        "inputs": inputs,
        "total_count": inputs.len(),
    })))
}

#[derive(Deserialize)]
struct PromoteRunInputBody {
    expected_source_run_revision: u64,
    idempotency_key: String,
}

async fn promote_run_input_to_plan(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    plugin_generation: Option<Extension<Arc<ActivePlatformPluginGenerationLeaseV2>>>,
    Path(input_id): Path<String>,
    Json(body): Json<PromoteRunInputBody>,
) -> LocalJsonResult {
    if body.idempotency_key.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "idempotency_key is required" })),
        ));
    }
    let existing = state
        .session_store
        .run_input(&input_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "run input not found" })),
            )
        })?;
    let source_run = state
        .session_store
        .run(&existing.run_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "source run not found" })),
            )
        })?;
    ensure_active_project(&authenticated, &source_run.project_id)?;

    let claimed_control = if existing.status == RunInputStatus::PromotedToPlan {
        None
    } else {
        Some(
            state
                .claim_agent_run_owned(&existing.conversation_id, None, &authenticated)
                .ok_or_else(|| {
                    (
                        StatusCode::CONFLICT,
                        Json(json!({ "detail": "conversation already running" })),
                    )
                })?,
        )
    };
    let promoted_at = now_iso();
    let outcome = state.session_store.promote_queued_run_input(
        &input_id,
        body.expected_source_run_revision,
        body.idempotency_key.trim(),
        &promoted_at,
    );
    let (input, conversation, created) = match outcome {
        Ok(value) => value,
        Err(error) => {
            if claimed_control.is_some() {
                state.release_agent_run(&existing.conversation_id);
            }
            if error.contains("conflict")
                || error.contains("not ready")
                || error.contains("not completed")
            {
                return Err((StatusCode::CONFLICT, Json(json!({ "detail": error }))));
            }
            return Err(local_store_error(error));
        }
    };
    if created {
        let item = state.timeline_item(
            "run_input_promoted",
            conversation.id.clone(),
            Some(format!("promoted-{}", input.id)),
            None,
            Some(input.content.clone()),
            json!({
                "run_input_id": input.id,
                "source_run_id": source_run.id,
                "source_run_revision": source_run.revision,
                "delivery_mode": input.delivery,
                "input_status": input.status,
                "references": input.references,
            }),
        );
        state.append_timeline(&conversation.id, item);
        let run_state = Arc::clone(&state);
        let conversation_id = conversation.id.clone();
        let project_id = conversation.project_id.clone();
        let message = input.steering_content();
        let message_id = format!("promoted-{}", input.id);
        let control = claimed_control.expect("new promotion reserves the conversation");
        let plugin_generation = plugin_generation.map(|Extension(generation)| generation);
        let native_authorization = knowledge_authority_v2::agent_access::RunAuthorization::capture(
            authenticated.clone(),
            plugin_generation.clone(),
            &conversation,
            &message_id,
            None,
        );
        tokio::spawn(async move {
            knowledge_authority_v2::agent_access::scope(native_authorization, async move {
                run_state
                    .run_agent_message_for_role_with_generation(
                        conversation_id,
                        project_id,
                        message,
                        message_id,
                        None,
                        None,
                        Some(control),
                        plugin_generation,
                        None,
                    )
                    .await;
            })
            .await;
        });
    }
    Ok(Json(json!({
        "accepted": true,
        "created": created,
        "action": "start_plan_turn",
        "input": input,
        "conversation": state.conversation_value(&conversation),
        "source_run": source_run,
    })))
}

fn validate_run_input_references(
    snapshot: &ChangeSnapshot,
    references: &[RunInputReference],
) -> Result<(), &'static str> {
    if snapshot.status != ChangeSnapshotStatus::Ready {
        return Err("authoritative change snapshot is unavailable");
    }
    let Some(environment_id) = snapshot.environment_id.as_deref() else {
        return Err("change snapshot is not bound to an environment");
    };
    for reference in references {
        match reference {
            RunInputReference::CodeRange {
                snapshot_id,
                environment_id: reference_environment_id,
                path,
                start_line,
                end_line,
                side,
                patch_digest,
            } => {
                if snapshot_id != &snapshot.id {
                    return Err("change snapshot is stale");
                }
                if reference_environment_id != environment_id {
                    return Err("change reference environment mismatch");
                }
                if *start_line == 0 || end_line < start_line {
                    return Err("change reference line range is invalid");
                }
                let Some(file) = snapshot
                    .files
                    .iter()
                    .find(|file| file.path == *path && file.patch_digest == *patch_digest)
                else {
                    return Err("change reference file is stale");
                };
                let line_exists = file.hunks.iter().flat_map(|hunk| &hunk.lines).any(|line| {
                    let line_number = match side {
                        ChangeReferenceSide::Old => line.old_line,
                        ChangeReferenceSide::New => line.new_line,
                    };
                    line_number.is_some_and(|line| line >= *start_line && line <= *end_line)
                        && match side {
                            ChangeReferenceSide::Old => line.kind != ChangeLineKind::Addition,
                            ChangeReferenceSide::New => line.kind != ChangeLineKind::Deletion,
                        }
                });
                if !line_exists {
                    return Err("change reference line is stale");
                }
            }
        }
    }
    Ok(())
}

#[derive(Deserialize)]
struct ReviewArtifactVersionBody {
    action: String,
    expected_revision: u64,
    #[serde(default)]
    run_expected_revision: Option<u64>,
    #[serde(default)]
    feedback: Option<String>,
}

async fn review_artifact_version(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    plugin_generation: Option<Extension<Arc<ActivePlatformPluginGenerationLeaseV2>>>,
    Path(artifact_version_id): Path<String>,
    Json(body): Json<ReviewArtifactVersionBody>,
) -> LocalJsonResult {
    let version = state
        .session_store
        .artifact_version(&artifact_version_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "artifact version not found" })),
            )
        })?;
    scoped_conversation(&state, &authenticated, &version.conversation_id)?;
    ensure_artifact_revision(&version, body.expected_revision)?;
    match body.action.as_str() {
        "approve" => {
            if !matches!(
                version.status,
                DesktopArtifactStatus::Draft
                    | DesktopArtifactStatus::Ready
                    | DesktopArtifactStatus::Approved
            ) {
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({ "detail": "artifact version is not ready for approval" })),
                ));
            }
            let reviewed = state
                .session_store
                .review_artifact_version(&version.id, version.revision, "approve", None, &now_iso())
                .map_err(local_store_error)?;
            append_artifact_event(&state, &reviewed, "artifact_approved", None, None);
            Ok(Json(json!({
                "accepted": true,
                "status": "approved",
                "artifact_version": reviewed,
                "run": null,
            })))
        }
        "request_changes" => {
            let feedback = body
                .feedback
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| {
                    (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "detail": "artifact review feedback is required" })),
                    )
                })?
                .to_string();
            let run_id = version.run_id.as_deref().ok_or_else(|| {
                (
                    StatusCode::CONFLICT,
                    Json(json!({ "detail": "artifact version is not bound to a run" })),
                )
            })?;
            let run = state
                .session_store
                .run(run_id)
                .map_err(local_store_error)?
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({ "detail": "artifact run not found" })),
                    )
                })?;
            let run_expected_revision = body.run_expected_revision.ok_or_else(|| {
                (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "detail": "run_expected_revision is required" })),
                )
            })?;
            ensure_run_revision(&run, run_expected_revision)?;
            ensure_checkpoint_run_ownership(&state, &run)?;
            if run.status != DesktopRunStatus::ReadyReview {
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({ "detail": "artifact run is not ready for review" })),
                ));
            }
            let conversation = state
                .session_store
                .conversation(&version.conversation_id)
                .map_err(local_store_error)?
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({ "detail": "conversation not found" })),
                    )
                })?;
            let engine = state
                .agent_engine(&conversation, Some(&run))
                .await
                .map_err(execution_environment_error)?;
            let Some(control) =
                state.claim_agent_run_owned(&conversation.id, Some(&run.id), &authenticated)
            else {
                return Err((
                    StatusCode::CONFLICT,
                    Json(json!({ "detail": "conversation already running" })),
                ));
            };
            if let Err(error) = ensure_checkpoint_control_authority(&state, &run).await {
                state.release_agent_run_if_control(&conversation.id, &control);
                return Err(error);
            }
            let accepted = match engine
                .accept_review_changes(&conversation.id, &feedback)
                .await
            {
                Ok(accepted) => accepted,
                Err(error) => {
                    state.release_agent_run(&conversation.id);
                    return Err((
                        StatusCode::CONFLICT,
                        Json(json!({ "detail": error.to_string() })),
                    ));
                }
            };
            let (reviewed, running, decision) =
                match state.session_store.request_artifact_changes_and_resume_run(
                    &version.id,
                    version.revision,
                    &run.id,
                    run.revision,
                    &feedback,
                    &now_iso(),
                ) {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        state.release_agent_run(&conversation.id);
                        return Err(local_store_error(error));
                    }
                };
            state.publish_run_status(&running);
            append_review_decision(
                &state,
                &running,
                &decision,
                "request_changes",
                Some(&feedback),
            );
            append_artifact_event(
                &state,
                &reviewed,
                "artifact_changes_requested",
                Some(&feedback),
                None,
            );
            let goal = accepted.goal;
            let message_id = running.message_id.clone();
            let runtime = Arc::clone(&state);
            let running_for_task = running.clone();
            let plugin_generation = plugin_generation.map(|Extension(generation)| generation);
            let native_authorization =
                knowledge_authority_v2::agent_access::RunAuthorization::capture(
                    authenticated.clone(),
                    plugin_generation.clone(),
                    &conversation,
                    &message_id,
                    Some(&running.id),
                );
            tokio::spawn(async move {
                knowledge_authority_v2::agent_access::scope(native_authorization, async move {
                    runtime
                        .continue_after_hitl_with_generation(
                            conversation,
                            message_id,
                            goal,
                            Some(running_for_task),
                            control,
                            plugin_generation,
                        )
                        .await;
                })
                .await;
            });
            Ok(Json(json!({
                "accepted": true,
                "status": "changes_requested",
                "artifact_version": reviewed,
                "run": running,
            })))
        }
        _ => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "artifact review action must be approve or request_changes" })),
        )),
    }
}

#[derive(Deserialize)]
struct DeliverArtifactVersionBody {
    expected_revision: u64,
    idempotency_key: String,
    #[serde(default = "default_local_artifact_destination")]
    destination: String,
}

fn default_local_artifact_destination() -> String {
    "local_workspace".to_string()
}

fn ensure_artifact_revision(
    version: &DesktopArtifactVersion,
    expected_revision: u64,
) -> Result<(), (StatusCode, Json<Value>)> {
    if version.revision == expected_revision {
        return Ok(());
    }
    Err((
        StatusCode::CONFLICT,
        Json(json!({
            "detail": format!(
                "artifact revision conflict: expected {expected_revision}, found {}",
                version.revision
            )
        })),
    ))
}

fn append_artifact_event(
    state: &LocalRuntimeState,
    version: &DesktopArtifactVersion,
    event_type: &str,
    feedback: Option<&str>,
    receipt: Option<&Value>,
) {
    let item = state.timeline_item(
        event_type,
        version.conversation_id.clone(),
        None,
        Some("user"),
        feedback.map(ToString::to_string),
        json!({
            "artifact_id": version.artifact_id,
            "artifact_version_id": version.id,
            "version": version.version,
            "revision": version.revision,
            "status": version.status,
            "filename": version.filename,
            "feedback": feedback,
            "receipt": receipt,
            "source": "local_user",
        }),
    );
    state.append_timeline(&version.conversation_id, item);
}

fn ensure_run_revision(
    run: &DesktopRun,
    expected_revision: u64,
) -> Result<(), (StatusCode, Json<Value>)> {
    if run.revision == expected_revision {
        return Ok(());
    }
    Err((
        StatusCode::CONFLICT,
        Json(json!({
            "detail": format!(
                "run revision conflict: expected {expected_revision}, found {}",
                run.revision
            )
        })),
    ))
}

fn append_review_decision(
    state: &LocalRuntimeState,
    run: &DesktopRun,
    decision: &Value,
    action: &str,
    feedback: Option<&str>,
) {
    let item = state.timeline_item(
        "review_decision",
        run.conversation_id.clone(),
        Some(run.message_id.clone()),
        Some("user"),
        feedback.map(ToString::to_string),
        json!({
            "run_id": run.id,
            "revision": run.revision,
            "decision_id": decision.get("id"),
            "action": action,
            "feedback": feedback,
            "source": "local_user",
        }),
    );
    state.append_timeline(&run.conversation_id, item);
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HitlResponseBody {
    #[serde(default, rename = "approval_mode")]
    _approval_mode: Option<approval_config::ApprovalMode>,
    request_id: String,
    hitl_type: String,
    #[serde(default)]
    response_data: Value,
    expected_revision: Option<u64>,
    idempotency_key: Option<String>,
}

async fn respond_to_hitl(
    State(state): State<Arc<LocalRuntimeState>>,
    Extension(authenticated): Extension<AuthenticatedContext>,
    plugin_generation: Option<Extension<Arc<ActivePlatformPluginGenerationLeaseV2>>>,
    Json(body): Json<HitlResponseBody>,
) -> LocalJsonResult {
    let expected_authority_revision = body
        .expected_revision
        .filter(|revision| *revision > 0)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "expected_revision must be a positive HITL authority revision",
                    "reason_code": "hitl_authority_revision_required",
                })),
            )
        })?;
    let idempotency_key = body
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|key| (8..=255).contains(&key.len()))
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "idempotency_key must contain 8 to 255 characters",
                    "reason_code": "hitl_idempotency_key_required",
                })),
            )
        })?;
    let request = state
        .session_store
        .hitl_request(&body.request_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "HITL request not found" })),
            )
        })?;
    scoped_conversation(&state, &authenticated, &request.conversation_id)?;
    if body.hitl_type != hitl_kind_name(request.kind) {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "detail": "HITL request type mismatch" })),
        ));
    }
    if request.kind == HitlKind::EnvVar {
        return Err((
            StatusCode::NOT_IMPLEMENTED,
            Json(json!({
                "detail": "Secure environment-variable responses are not available in the local runtime",
                "reason_code": "local_secure_env_response_unavailable",
            })),
        ));
    }
    if request.kind == HitlKind::Permission
        && !valid_permission_response(&request, &body.response_data)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "invalid permission response" })),
        ));
    }
    if request.kind == HitlKind::A2uiAction {
        validate_a2ui_action_response(&request, &body.response_data)?;
    }
    let is_automation_request =
        match automation_hitl::authority_for_request(&state.session_store, &request.id) {
            Ok(authority) => authority.is_some(),
            Err(_) => {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({
                        "detail": "automation HITL authority is unavailable",
                        "reason_code": "local_automation_hitl_authority_unavailable",
                    })),
                ));
            }
        };
    if request.status == DesktopHitlStatus::Responded {
        if request.response_actor.as_deref() == Some("local_automation_expiry") {
            return Err((
                StatusCode::GONE,
                Json(json!({
                    "detail": "automation HITL request expired",
                    "reason_code": automation_hitl::AUTOMATION_HITL_EXPIRED_REASON,
                    "request_id": request.id,
                })),
            ));
        }
        if !is_automation_request {
            return answered_hitl_outcome(
                &request,
                &body.response_data,
                expected_authority_revision,
                idempotency_key,
            );
        }
    }
    let answer = hitl_response_answer(request.kind, &body.response_data).ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({ "detail": "A valid HITL response is required" })),
        )
    })?;
    if hitl_response_approves(request.kind, &body.response_data)
        && !request
            .decision
            .as_ref()
            .is_some_and(agistack_core::agent::types::DecisionContext::is_complete)
    {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "detail": "Approval requires complete action, target, data, reason, risk, reversibility, scope, and evidence"
            })),
        ));
    }
    if expected_authority_revision != request.authority_revision {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "HITL authority revision conflict",
                "reason_code": "hitl_authority_revision_conflict",
                "expected_revision": expected_authority_revision,
                "authority_revision": request.authority_revision,
                "authority_status": "pending",
            })),
        ));
    }
    if let Some(run_id) = request.run_id.as_deref() {
        let run = state
            .session_store
            .run(run_id)
            .map_err(local_store_error)?
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({ "detail": "run not found" })),
                )
            })?;
        if !matches!(
            run.status,
            DesktopRunStatus::NeedsInput | DesktopRunStatus::NeedsApproval
        ) {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": "run is not awaiting human input",
                    "reason_code": "hitl_run_not_waiting",
                })),
            ));
        }
    }
    let conversation = state
        .session_store
        .conversation(&request.conversation_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "conversation not found" })),
            )
        })?;
    match automation_hitl::respond_to_request(
        &state,
        &request.id,
        &answer,
        &body.response_data,
        Some(idempotency_key),
        Utc::now(),
    )
    .await
    {
        Ok(automation_hitl::AutomationHitlResponse::NotAutomation) => {}
        Ok(automation_hitl::AutomationHitlResponse::Expired { run_id }) => {
            return Err((
                StatusCode::GONE,
                Json(json!({
                    "detail": "automation HITL request expired",
                    "reason_code": automation_hitl::AUTOMATION_HITL_EXPIRED_REASON,
                    "request_id": request.id,
                    "automation_run_id": run_id,
                })),
            ));
        }
        Ok(automation_hitl::AutomationHitlResponse::Queued {
            authority,
            duplicate,
        }) => {
            let responded_request = state
                .session_store
                .hitl_request(&request.id)
                .map_err(local_store_error)?
                .ok_or_else(|| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({
                            "detail": "automation HITL response authority is missing",
                            "reason_code": "local_automation_hitl_authority_unavailable",
                        })),
                    )
                })?;
            if !duplicate {
                let mut item = state.timeline_item(
                    "hitl_responded",
                    conversation.id.clone(),
                    None,
                    Some("user"),
                    None,
                    json!({
                        "request_id": request.id,
                        "requestId": request.id,
                        "hitl_type": hitl_kind_name(request.kind),
                        "answered": true,
                        "run_id": null,
                        "automation_run_id": authority.run_id,
                        "decision": request.decision,
                        "response_actor": "local_user",
                    }),
                );
                item["requestId"] = json!(request.id);
                item["answered"] = json!(true);
                state.append_timeline(&conversation.id, item);
            }
            let mut receipt = hitl_response_receipt(&responded_request, duplicate);
            receipt["automation_run_id"] = json!(authority.run_id);
            receipt["execution_status"] = json!(if duplicate { "responded" } else { "queued" });
            return Ok(Json(receipt));
        }
        Err(automation_hitl::AutomationHitlResponseError::Checkpoint(reason_code)) => {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": "automation HITL checkpoint rejected",
                    "reason_code": reason_code,
                })),
            ));
        }
        Err(automation_hitl::AutomationHitlResponseError::Ledger(
            automation_dispatcher::AutomationLedgerError::IdempotencyConflict,
        )) => {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": "HITL request was already answered with a different payload"
                })),
            ));
        }
        Err(automation_hitl::AutomationHitlResponseError::Ledger(_)) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "detail": "automation HITL authority is unavailable",
                    "reason_code": "local_automation_hitl_authority_unavailable",
                })),
            ));
        }
    }
    let engine_run = if let Some(run_id) = request.run_id.as_deref() {
        Some(
            state
                .session_store
                .run(run_id)
                .map_err(local_store_error)?
                .ok_or_else(|| {
                    (
                        StatusCode::NOT_FOUND,
                        Json(json!({ "detail": "run not found" })),
                    )
                })?,
        )
    } else {
        None
    };
    let workspace_tool_grant = workspace_tool_grant_from_hitl(
        &authenticated,
        &request,
        &conversation,
        &body.response_data,
    )?;
    let browser_origin_consent = browser_origin_grant_from_hitl(&request, &body.response_data)?;
    let computer_use_consent =
        computer_use_v2::hitl::prepare(&state, &authenticated, &request, &body.response_data)
            .map_err(local_bad_request)?;
    let browser_capability_consent =
        browser_capability_grant_from_hitl(&request, &body.response_data)?;
    let engine = state
        .agent_engine(&conversation, engine_run.as_ref())
        .await
        .map_err(execution_environment_error)?;

    let Some(control) =
        state.claim_agent_run_owned(&conversation.id, request.run_id.as_deref(), &authenticated)
    else {
        return wait_for_competing_hitl_response(
            &state,
            &request.id,
            &body.response_data,
            expected_authority_revision,
            idempotency_key,
        )
        .await;
    };
    if let Some(run) = engine_run.as_ref() {
        if let Err(error) = ensure_checkpoint_control_authority(&state, run).await {
            state.release_agent_run_if_control(&conversation.id, &control);
            return Err(error);
        }
    }

    // A prior cancellation can have persisted its terminal checkpoint before
    // the desktop run transition is reconciled. Never commit a grant or human
    // answer against that checkpoint, even while the run row still waits.
    let pending_checkpoint = match state.checkpoints.load(&conversation.id).await {
        Ok(checkpoint) => checkpoint.filter(|checkpoint| {
            checkpoint.status == SessionStatus::AwaitingInput
                && checkpoint
                    .pending_hitl
                    .as_ref()
                    .is_some_and(|pending| pending.id == request.id)
        }),
        Err(error) => {
            state.release_agent_run_if_control(&conversation.id, &control);
            return Err(local_store_error(error.to_string()));
        }
    };
    let Some(pending_checkpoint) = pending_checkpoint else {
        state.release_agent_run_if_control(&conversation.id, &control);
        return Err(hitl_response_commit_error(
            HitlResponseCommitError::RunNotWaiting,
        ));
    };
    let repl_tool_permission = match cua_repl::permission_for_request(
        &state.cua_repl,
        &request.conversation_id,
        request.run_id.as_deref(),
        None,
        request.kind,
        request.decision.as_ref(),
    ) {
        Ok(permission) => permission,
        Err(error) => {
            state.release_agent_run_if_control(&conversation.id, &control);
            return Err(local_bad_request(error));
        }
    };
    let pending_mcp_continuation = request
        .run_id
        .as_deref()
        .zip(request.decision.as_ref())
        .filter(|(_, decision)| {
            request.kind == HitlKind::Permission
                && decision.target.kind == "repl_step"
                && hitl_response_approves(request.kind, &body.response_data)
        })
        .and_then(|(run, decision)| {
            state.cua_repl.pending_permission_scope(
                &request.conversation_id,
                run,
                &decision.target.id,
                &decision.action.name,
            )
        });
    let pending_mcp_surfaces = engine_run.as_ref().and_then(|waiting| {
        state.mcp_app_automation.capture_local_human_response(
            waiting,
            &request,
            &conversation.tenant_id,
            &pending_checkpoint.session_id,
        )
    });
    let response_commit = state.session_store.mark_hitl_responded(
        &request.id,
        HitlResponseCommit {
            expected_authority_revision,
            response_data: &body.response_data,
            response_actor: "local_user",
            response_revision: None,
            idempotency_key,
            workspace_tool_grant: workspace_tool_grant.as_ref(),
            now: &now_iso(),
        },
    );
    let committed_request = match response_commit {
        Ok(HitlResponseCommitOutcome::Committed(request)) => request,
        Ok(HitlResponseCommitOutcome::Duplicate(request)) => {
            state.release_agent_run(&conversation.id);
            return Ok(Json(hitl_response_receipt(&request, true)));
        }
        Err(error) => {
            state.release_agent_run(&conversation.id);
            return Err(hitl_response_commit_error(error));
        }
    };
    if let Some((run_id, canonical_tool_name)) =
        run_once_tool_permission_from_hitl(&request, &body.response_data)
    {
        state
            .run_once_tool_permissions
            .lock()
            .expect("run once tool permissions")
            .insert(repl_tool_permission.unwrap_or((run_id, canonical_tool_name)));
    }
    if let Some((owner, input)) = computer_use_consent {
        if let Err(error) = computer_use_v2::apply_management(&state, &owner, input).await {
            state.release_agent_run_if_control(&conversation.id, &control);
            return Err(local_bad_request(error));
        }
    }
    // The HITL response is committed; apply the browser-origin consent.
    // Persisted scopes go to the grant table; `once` joins the run-scoped
    // in-memory cache only (never persisted). A duplicate response replays
    // the first application, so nothing happens here on the duplicate path.
    if let Some(consent) = browser_origin_consent {
        match consent {
            BrowserOriginConsent::Persist(grant) => {
                if let Err(error) = state.session_store.insert_browser_origin_grant(&grant) {
                    eprintln!("failed to persist browser origin grant: {error}");
                }
            }
            BrowserOriginConsent::Once { run_id, host } => {
                state
                    .browser_once_consents
                    .lock()
                    .expect("browser once consents")
                    .insert((run_id, host));
            }
        }
    }
    // Same application rules for the M3 capability consents (full-CDP
    // site/decline rows, run-scoped once keys for full CDP and credential
    // fills).
    if let Some(consent) = browser_capability_consent {
        match consent {
            BrowserCapabilityConsent::Persist(grant) => {
                if let Err(error) = state.session_store.insert_browser_capability_grant(&grant) {
                    eprintln!("failed to persist browser capability grant: {error}");
                }
            }
            BrowserCapabilityConsent::Once { run_id, key } => {
                state
                    .browser_once_consents
                    .lock()
                    .expect("browser once consents")
                    .insert((run_id, key));
            }
        }
    }
    let answered_timeline_type = if request.kind == HitlKind::A2uiAction {
        "a2ui_action_answered"
    } else {
        "hitl_responded"
    };
    let mut answered_payload = json!({
        "request_id": request.id,
        "requestId": request.id,
        "hitl_type": hitl_kind_name(request.kind),
        "answered": true,
        "run_id": request.run_id,
        "decision": request.decision,
        "response_actor": "local_user",
        "authority_revision": committed_request.authority_revision,
    });
    if request.kind == HitlKind::A2uiAction {
        answered_payload["action_name"] = body.response_data["action_name"].clone();
        answered_payload["source_component_id"] = body.response_data["source_component_id"].clone();
        answered_payload["surface_id"] = body.response_data["surface_id"].clone();
    }
    let mut item = state.timeline_item(
        answered_timeline_type,
        conversation.id.clone(),
        None,
        Some("user"),
        None,
        answered_payload,
    );
    item["requestId"] = json!(request.id);
    item["answered"] = json!(true);
    state.append_timeline(&conversation.id, item);

    // Project the committed record, after all exact grants have been applied.
    // A bare "approved" loses the action, target and once-only scope that the
    // model needs to continue the pending operation without asking again.
    let answer = hitl_model_response::answer(&committed_request, &answer);
    let accepted = match engine
        .accept_human_response(&conversation.id, &request.id, &answer)
        .await
    {
        Ok(accepted) => accepted,
        Err(error) => {
            state.release_agent_run(&conversation.id);
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "detail": error.to_string(),
                    "reason_code": "hitl_answered_resume_failed",
                    "authority_revision": committed_request.authority_revision,
                    "authority_status": "answered",
                })),
            ));
        }
    };
    let authoritative_run = if let Some(run_id) = request.run_id.as_deref() {
        let run = match state.session_store.run(run_id) {
            Ok(Some(run)) => run,
            Ok(None) => {
                state.release_agent_run(&conversation.id);
                return Err((
                    StatusCode::NOT_FOUND,
                    Json(json!({ "detail": "run not found" })),
                ));
            }
            Err(error) => {
                state.release_agent_run(&conversation.id);
                return Err(local_store_error(error));
            }
        };
        let run = if matches!(
            run.status,
            DesktopRunStatus::NeedsInput | DesktopRunStatus::NeedsApproval
        ) {
            match state.session_store.transition_run(
                &run.id,
                run.revision,
                DesktopRunStatus::Running,
                None,
                &now_iso(),
            ) {
                Ok(run) => run,
                Err(error) => {
                    state.release_agent_run(&conversation.id);
                    return Err(local_store_error(error));
                }
            }
        } else if run.status == DesktopRunStatus::Running {
            run
        } else {
            state.release_agent_run(&conversation.id);
            return Err((
                StatusCode::CONFLICT,
                Json(json!({ "detail": "run is not awaiting human input" })),
            ));
        };
        state.publish_run_status(&run);
        Some(run)
    } else {
        None
    };

    if let (Some(waiting), Some(resumed)) = (engine_run.as_ref(), authoritative_run.as_ref()) {
        state.mcp_app_automation.resume_local_permission(
            waiting,
            resumed,
            &committed_request,
            pending_mcp_continuation.as_ref(),
        );
    }
    let mut response = hitl_response_receipt(&committed_request, false);
    response["execution_status"] = json!("running");
    response["revision"] = json!(authoritative_run.as_ref().map(|run| run.revision));
    let goal = accepted.goal;
    let message_id = authoritative_run
        .as_ref()
        .map(|run| run.message_id.clone())
        .unwrap_or_else(|| format!("local-resume-{}", request.id));
    let run_state = Arc::clone(&state);
    let (message_id, plugin_generation) = state.continuation_operation_v2(
        &conversation.id,
        message_id,
        authoritative_run.as_ref().map(|run| run.id.as_str()),
        Some(&request.id),
        plugin_generation.map(|Extension(generation)| generation),
    );
    if let (Some(waiting), Some(resumed), Some(captured), Some(generation)) = (
        engine_run.as_ref(),
        authoritative_run.as_ref(),
        pending_mcp_surfaces.as_ref(),
        plugin_generation.as_ref(),
    ) {
        state.mcp_app_automation.resume_local_human_response(
            &state,
            waiting,
            resumed,
            &committed_request,
            captured,
            &accepted.session_id,
            generation,
        );
    }
    let native_authorization = knowledge_authority_v2::agent_access::RunAuthorization::capture(
        authenticated.clone(),
        plugin_generation.clone(),
        &conversation,
        &message_id,
        authoritative_run.as_ref().map(|run| run.id.as_str()),
    );
    tokio::spawn(async move {
        knowledge_authority_v2::agent_access::scope(native_authorization, async move {
            run_state
                .continue_after_hitl_with_generation(
                    conversation,
                    message_id,
                    goal,
                    authoritative_run,
                    control,
                    plugin_generation,
                )
                .await;
        })
        .await;
    });
    Ok(Json(response))
}

async fn wait_for_competing_hitl_response(
    state: &LocalRuntimeState,
    request_id: &str,
    response_data: &Value,
    expected_authority_revision: u64,
    idempotency_key: &str,
) -> LocalJsonResult {
    for _ in 0..50 {
        let request = state
            .session_store
            .hitl_request(request_id)
            .map_err(local_store_error)?
            .ok_or_else(|| {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({
                        "detail": "HITL request not found",
                        "reason_code": "hitl_request_not_found",
                    })),
                )
            })?;
        if request.status == DesktopHitlStatus::Responded {
            return answered_hitl_outcome(
                &request,
                response_data,
                expected_authority_revision,
                idempotency_key,
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    Err((
        StatusCode::CONFLICT,
        Json(json!({
            "detail": "HITL response authority is being claimed",
            "reason_code": "hitl_response_in_progress",
            "authority_revision": expected_authority_revision,
            "authority_status": "pending",
        })),
    ))
}

fn hitl_response_receipt(request: &DesktopHitlRequest, duplicate: bool) -> Value {
    json!({
        "success":true,"message":"HITL response received","status":"answered",
        "duplicate":duplicate,"request_id":request.id,"conversation_id":request.conversation_id,
        "run_id":request.run_id,"revision":request.response_revision,
        "authority_revision":request.authority_revision,"authority_status":"answered",
        "created_at":request.created_at,"answered_at":request.responded_at,
        "expires_at":null,"observed_at":now_iso(),
    })
}

fn answered_hitl_outcome(
    request: &DesktopHitlRequest,
    response_data: &Value,
    expected_authority_revision: u64,
    idempotency_key: &str,
) -> LocalJsonResult {
    if expected_authority_revision.checked_add(1) != Some(request.authority_revision) {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "HITL authority revision conflict",
                "reason_code": "hitl_authority_revision_conflict",
                "expected_revision": expected_authority_revision,
                "authority_revision": request.authority_revision,
                "authority_status": "answered",
            })),
        ));
    }
    let same_payload = request.response_data.as_ref() == Some(response_data);
    let same_key = request.idempotency_key.as_deref() == Some(idempotency_key);
    if same_payload && same_key {
        return Ok(Json(hitl_response_receipt(request, true)));
    }
    let reason_code = if same_key {
        "hitl_idempotency_conflict"
    } else {
        "hitl_already_answered"
    };
    Err((
        StatusCode::CONFLICT,
        Json(json!({
            "detail": "HITL request was already answered",
            "reason_code": reason_code,
            "authority_revision": request.authority_revision,
            "authority_status": "answered",
        })),
    ))
}

fn hitl_response_commit_error(error: HitlResponseCommitError) -> (StatusCode, Json<Value>) {
    match error {
        HitlResponseCommitError::NotFound => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "detail": "HITL request not found",
                "reason_code": "hitl_request_not_found",
            })),
        ),
        HitlResponseCommitError::RunNotWaiting => (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "run is not awaiting human input",
                "reason_code": "hitl_run_not_waiting",
            })),
        ),
        HitlResponseCommitError::AuthorityConflict {
            expected_revision,
            authority_revision,
        } => (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "HITL authority revision conflict",
                "reason_code": "hitl_authority_revision_conflict",
                "expected_revision": expected_revision,
                "authority_revision": authority_revision,
            })),
        ),
        HitlResponseCommitError::IdempotencyConflict { authority_revision } => (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "HITL idempotency key is already bound to a different response",
                "reason_code": "hitl_idempotency_conflict",
                "authority_revision": authority_revision,
                "authority_status": "answered",
            })),
        ),
        HitlResponseCommitError::AlreadyAnswered { authority_revision } => (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "HITL request was already answered",
                "reason_code": "hitl_already_answered",
                "authority_revision": authority_revision,
                "authority_status": "answered",
            })),
        ),
        HitlResponseCommitError::Storage(error) => local_store_error(error),
    }
}

fn valid_permission_response(request: &DesktopHitlRequest, response_data: &Value) -> bool {
    let Some(object) = response_data.as_object() else {
        return false;
    };
    let Some(granted) = object.get("granted").and_then(Value::as_bool) else {
        return false;
    };
    if request
        .decision
        .as_ref()
        .is_some_and(|decision| decision.target.kind == "repl_step")
    {
        return !object.contains_key("tool")
            && !object.contains_key("tool_name")
            && !object.contains_key("canonical_tool_name")
            && matches!(
                (
                    object.get("action").and_then(Value::as_str),
                    granted,
                    object.get("scope").and_then(Value::as_str)
                ),
                (Some("allow"), true, Some("once")) | (Some("deny"), false, Some("once"))
            );
    }
    let Some(action) = object.get("action").and_then(Value::as_str) else {
        return true;
    };
    if object.contains_key("tool")
        || object.contains_key("tool_name")
        || object.contains_key("canonical_tool_name")
    {
        return false;
    }
    let scope = object.get("scope").and_then(Value::as_str);
    if computer_use_v2::hitl::is_permission(request) {
        return matches!(
            (action, granted, scope),
            ("allow", true, Some("once" | "session" | "always")) | ("deny", false, Some("once"))
        );
    }
    if is_browser_origin_permission(request) {
        // Browser-origin consent: allow with once/site/all scopes; deny maps
        // to a persisted decline decision.
        return matches!(
            (action, granted, scope),
            ("allow", true, Some("once" | "site" | "all")) | ("deny", false, Some("once"))
        );
    }
    if is_browser_full_cdp_permission(request) {
        // Full-CDP consent: allow with once/site scopes; deny maps to a
        // persisted capability decline. There is deliberately no `all`
        // scope for this capability.
        return matches!(
            (action, granted, scope),
            ("allow", true, Some("once" | "site")) | ("deny", false, Some("once"))
        );
    }
    if is_browser_credential_fill_permission(request) {
        // Credential-fill consent is run-scoped only: allow with `once`;
        // deny refuses this run and persists nothing.
        return matches!(
            (action, granted, scope),
            ("allow", true, Some("once")) | ("deny", false, Some("once"))
        );
    }
    matches!(
        (action, granted, scope),
        ("allow", true, Some("once"))
            | ("allow_always", true, Some("workspace_tool"))
            | ("deny", false, Some("once"))
    )
}

fn is_browser_origin_permission(request: &DesktopHitlRequest) -> bool {
    request.kind == HitlKind::Permission
        && request
            .decision
            .as_ref()
            .is_some_and(|decision| decision.target.kind == BROWSER_ORIGIN_TARGET_KIND)
}

fn is_browser_full_cdp_permission(request: &DesktopHitlRequest) -> bool {
    request.kind == HitlKind::Permission
        && request
            .decision
            .as_ref()
            .is_some_and(|decision| decision.target.kind == BROWSER_FULL_CDP_TARGET_KIND)
}

fn is_browser_credential_fill_permission(request: &DesktopHitlRequest) -> bool {
    request.kind == HitlKind::Permission
        && request
            .decision
            .as_ref()
            .is_some_and(|decision| decision.target.kind == BROWSER_CREDENTIAL_FILL_TARGET_KIND)
}

fn validate_a2ui_action_response(
    request: &DesktopHitlRequest,
    response_data: &Value,
) -> Result<(), (StatusCode, Json<Value>)> {
    let response = response_data.as_object().ok_or_else(|| {
        (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "A2UI action response must be an object",
                "reason_code": "a2ui_action_response_invalid",
            })),
        )
    })?;
    if response.keys().any(|key| {
        !matches!(
            key.as_str(),
            "surface_id" | "source_component_id" | "action_name" | "context"
        )
    }) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "detail": "A2UI action response contains unsupported fields",
                "reason_code": "a2ui_action_response_invalid",
            })),
        ));
    }
    let surface_id = response
        .get("surface_id")
        .and_then(Value::as_str)
        .filter(|value| bounded_identifier(value))
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "A2UI action response has no valid surface",
                    "reason_code": "a2ui_action_response_invalid",
                })),
            )
        })?;
    let source_component_id = response
        .get("source_component_id")
        .and_then(Value::as_str)
        .filter(|value| bounded_identifier(value))
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "A2UI action response has no valid source component",
                    "reason_code": "a2ui_action_response_invalid",
                })),
            )
        })?;
    let action_name = response
        .get("action_name")
        .and_then(Value::as_str)
        .filter(|value| bounded_identifier(value))
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "A2UI action response has no valid action",
                    "reason_code": "a2ui_action_response_invalid",
                })),
            )
        })?;
    let authority = request.a2ui_action.as_ref().ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "A2UI action authority is unavailable",
                "reason_code": "a2ui_action_authority_unavailable",
            })),
        )
    })?;
    if authority.surface_id != surface_id {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "A2UI surface does not match persisted authority",
                "reason_code": "a2ui_surface_authority_mismatch",
            })),
        ));
    }
    if !authority.allowed_actions.iter().any(|allowed| {
        allowed.source_component_id == source_component_id && allowed.action_name == action_name
    }) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "detail": "A2UI action is not allowed",
                "reason_code": "a2ui_action_not_allowed",
            })),
        ));
    }
    if let Some(context) = response.get("context") {
        let context = context.as_object().ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "A2UI action context must be a primitive object",
                    "reason_code": "a2ui_action_context_invalid",
                })),
            )
        })?;
        let serialized = serde_json::to_vec(context).map_err(|_| {
            (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "A2UI action context is invalid",
                    "reason_code": "a2ui_action_context_invalid",
                })),
            )
        })?;
        let valid = context.len() <= 32
            && serialized.len() <= 16 * 1_024
            && context.iter().all(|(key, value)| {
                !key.trim().is_empty()
                    && key.len() <= 128
                    && !matches!(key.as_str(), "__proto__" | "prototype" | "constructor")
                    && match value {
                        Value::Bool(_) | Value::Number(_) => true,
                        Value::String(text) => text.len() <= 4 * 1_024,
                        _ => false,
                    }
            });
        if !valid {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "detail": "A2UI action context must contain bounded primitive values",
                    "reason_code": "a2ui_action_context_invalid",
                })),
            ));
        }
    }
    Ok(())
}

fn workspace_tool_grant_from_hitl(
    authenticated: &AuthenticatedContext,
    request: &DesktopHitlRequest,
    conversation: &LocalConversation,
    response_data: &Value,
) -> Result<Option<WorkspaceToolGrant>, (StatusCode, Json<Value>)> {
    if request.kind != HitlKind::Permission
        || response_data.get("action").and_then(Value::as_str) != Some("allow_always")
    {
        return Ok(None);
    }
    if !matches!(
        authenticated.membership_role.as_str(),
        "manager" | "owner" | "admin"
    ) {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "detail": "workspace manager permission is required" })),
        ));
    }
    let workspace_id = conversation.workspace_id.clone().ok_or_else(|| {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "conversation has no workspace" })),
        )
    })?;
    let decision = request.decision.as_ref().filter(|decision| decision.is_complete()).ok_or_else(
        || {
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "detail": "workspace grant requires complete server-side permission context" })),
            )
        },
    )?;
    let canonical_tool_name = decision.action.name.trim();
    if canonical_tool_name.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "permission context has no canonical tool" })),
        ));
    }
    Ok(Some(WorkspaceToolGrant {
        id: format!("local-workspace-tool-grant-{}", Uuid::new_v4()),
        workspace_id,
        canonical_tool_name: canonical_tool_name.to_string(),
        source_hitl_request_id: request.id.clone(),
        revision: 1,
        created_by: authenticated.user.user_id.clone(),
        created_at: now_iso(),
        revoked_by: None,
        revoked_at: None,
    }))
}

fn run_once_tool_permission_from_hitl(
    request: &DesktopHitlRequest,
    response_data: &Value,
) -> Option<(String, String)> {
    if request.kind != HitlKind::Permission {
        return None;
    }
    let run_id = request.run_id.clone()?;
    if response_data.get("action").and_then(Value::as_str) != Some("allow")
        || response_data.get("granted").and_then(Value::as_bool) != Some(true)
        || response_data.get("scope").and_then(Value::as_str) != Some("once")
    {
        return None;
    }
    let canonical_tool_name = request.decision.as_ref()?.action.name.trim().to_string();
    if canonical_tool_name.is_empty() {
        return None;
    }
    Some((run_id, canonical_tool_name))
}

/// The browser-origin consent derived from a permission HITL response, if
/// the pending request targets `browser_origin`. Persisted scopes (`site`,
/// `all`, `decline`) become grant rows; `once` stays in the run-scoped
/// in-memory cache and is never persisted.
enum BrowserOriginConsent {
    Persist(BrowserOriginGrant),
    Once { run_id: String, host: String },
}

fn browser_origin_grant_from_hitl(
    request: &DesktopHitlRequest,
    response_data: &Value,
) -> Result<Option<BrowserOriginConsent>, (StatusCode, Json<Value>)> {
    if !is_browser_origin_permission(request) {
        return Ok(None);
    }
    let Some(decision) = request.decision.as_ref() else {
        return Ok(None);
    };
    let host = decision.target.id.trim().to_lowercase();
    if host.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "browser origin permission context has no origin host" })),
        ));
    }
    let action = response_data.get("action").and_then(Value::as_str);
    let scope = response_data.get("scope").and_then(Value::as_str);
    let grant = |host: String, decision: BrowserOriginDecision| {
        BrowserOriginConsent::Persist(BrowserOriginGrant {
            id: format!("local-browser-origin-grant-{}", Uuid::new_v4()),
            host,
            decision,
            source_hitl_request_id: request.id.clone(),
            created_at: now_iso(),
            revoked_at: None,
        })
    };
    match (action, scope) {
        (Some("allow"), Some("site")) => Ok(Some(grant(host, BrowserOriginDecision::Site))),
        // Scope `all` is the global '*' row.
        (Some("allow"), Some("all")) => {
            Ok(Some(grant("*".to_string(), BrowserOriginDecision::All)))
        }
        (Some("deny"), _) => Ok(Some(grant(host, BrowserOriginDecision::Decline))),
        (Some("allow"), Some("once")) => {
            let run_id = request.run_id.clone().ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "detail": "browser origin once consent requires an active run" })),
                )
            })?;
            Ok(Some(BrowserOriginConsent::Once { run_id, host }))
        }
        _ => Ok(None),
    }
}

/// The browser capability consent derived from a permission HITL response
/// targeting `browser_full_cdp` or `browser_credential_fill` (M3). For full
/// CDP, `site` persists a grant row and deny persists a decline row; `once`
/// stays in the run-scoped in-memory cache. Credential-fill consent is
/// `once`-only and never persisted — a deny simply refuses this run.
enum BrowserCapabilityConsent {
    Persist(BrowserCapabilityGrant),
    Once { run_id: String, key: String },
}

fn browser_capability_grant_from_hitl(
    request: &DesktopHitlRequest,
    response_data: &Value,
) -> Result<Option<BrowserCapabilityConsent>, (StatusCode, Json<Value>)> {
    let full_cdp = is_browser_full_cdp_permission(request);
    let credential_fill = is_browser_credential_fill_permission(request);
    if !full_cdp && !credential_fill {
        return Ok(None);
    }
    let Some(decision) = request.decision.as_ref() else {
        return Ok(None);
    };
    let host = decision.target.id.trim().to_lowercase();
    if host.is_empty() {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "detail": "browser capability permission context has no origin host" })),
        ));
    }
    let action = response_data.get("action").and_then(Value::as_str);
    let scope = response_data.get("scope").and_then(Value::as_str);
    let grant = |host: String, decision: BrowserCapabilityDecision| {
        BrowserCapabilityConsent::Persist(BrowserCapabilityGrant {
            id: format!("local-browser-capability-grant-{}", Uuid::new_v4()),
            host,
            capability: FULL_CDP_CAPABILITY.to_string(),
            decision,
            source_hitl_request_id: request.id.clone(),
            created_at: now_iso(),
            revoked_at: None,
        })
    };
    match (action, scope) {
        (Some("allow"), Some("site")) if full_cdp => {
            Ok(Some(grant(host, BrowserCapabilityDecision::Site)))
        }
        (Some("deny"), _) if full_cdp => Ok(Some(grant(host, BrowserCapabilityDecision::Decline))),
        (Some("allow"), Some("once")) => {
            let run_id = request.run_id.clone().ok_or_else(|| {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    Json(json!({ "detail": "browser capability once consent requires an active run" })),
                )
            })?;
            let key = if full_cdp {
                full_cdp_once_key(&host)
            } else {
                credential_fill_once_key(&host)
            };
            Ok(Some(BrowserCapabilityConsent::Once { run_id, key }))
        }
        // Credential-fill deny refuses this run only; nothing is persisted.
        _ => Ok(None),
    }
}

fn hitl_response_answer(kind: HitlKind, response_data: &Value) -> Option<String> {
    match kind {
        HitlKind::Clarification => response_data
            .get("answer")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|answer| !answer.is_empty())
            .map(ToString::to_string),
        HitlKind::Decision => response_data
            .get("decision")
            .or_else(|| response_data.get("answer"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|answer| !answer.is_empty())
            .map(ToString::to_string),
        HitlKind::Permission => response_data
            .get("granted")
            .and_then(Value::as_bool)
            .map(|granted| if granted { "approved" } else { "denied" }.to_string()),
        HitlKind::EnvVar => None,
        HitlKind::A2uiAction => serde_json::to_string(response_data).ok(),
    }
}

fn hitl_response_approves(kind: HitlKind, response_data: &Value) -> bool {
    match kind {
        HitlKind::Permission => response_data.get("granted").and_then(Value::as_bool) == Some(true),
        HitlKind::Decision => {
            response_data.get("decision").and_then(Value::as_str) == Some("approved")
        }
        HitlKind::Clarification | HitlKind::EnvVar | HitlKind::A2uiAction => false,
    }
}

fn execution_selection_from_agent_message(
    value: &Value,
) -> Result<execution_selection::ExecutionSelection, String> {
    fn optional_string(value: &Value, field: &str) -> Result<Option<String>, String> {
        match value.get(field) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(format!("{field} must be a string")),
        }
    }

    execution_selection::ExecutionSelection {
        agent_id: optional_string(value, "agent_id")?,
        forced_skill_id: optional_string(value, "forced_skill_name")?,
        subagent_id: optional_string(value, "subagent_id")?,
    }
    .normalized()
}

async fn agent_socket_loop(
    socket: WebSocket,
    state: Arc<LocalRuntimeState>,
    authenticated: AuthenticatedContext,
) {
    let (mut sender, mut receiver) = socket.split();
    let mut events = state.events.subscribe();
    let mut conversations = HashSet::new();
    loop {
        tokio::select! {
            incoming = receiver.next() => {
                let Some(Ok(Message::Text(text))) = incoming else {
                    break;
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if !state
                    .session_store
                    .session_context_is_current(&authenticated, Utc::now().timestamp_millis())
                    .unwrap_or(false)
                {
                    let error = json!({
                        "type": "error",
                        "code": "stale_workspace_context",
                        "message": "desktop session or workspace context is no longer active",
                    });
                    let _ = sender.send(Message::Text(error.to_string())).await;
                    break;
                }
                let kind = value["type"].as_str().unwrap_or_default();
                if kind == "send_message" {
                    let conversation_id = value["conversation_id"].as_str().unwrap_or_default().to_string();
                    let message = value["message"].as_str().unwrap_or_default().to_string();
                    if conversation_id.is_empty() || message.is_empty() {
                        let error = json!({ "type": "error", "message": "conversation_id and message are required" });
                        if sender.send(Message::Text(error.to_string())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    let display_content = match message_display::parse(value.get("display_content")) {
                        Ok(display) => display,
                        Err(message) => {
                            let error = json!({"type":"error", "code":"invalid_display_content", "message":message, "conversation_id":conversation_id});
                            if sender.send(Message::Text(error.to_string())).await.is_err() { break; }
                            continue;
                        }
                    };
                    let conversation = state
                        .session_store
                        .conversation(&conversation_id)
                        .ok()
                        .flatten();
                    let Some(conversation) = conversation.filter(|conversation| {
                        conversation.project_id == authenticated.workspace.project_id
                            && conversation.tenant_id == authenticated.workspace.tenant_id
                    }) else {
                        let error = json!({
                            "type": "error",
                            "code": "resource_outside_active_context",
                            "message": "conversation is outside the active workspace context",
                            "conversation_id": conversation_id,
                        });
                        if sender.send(Message::Text(error.to_string())).await.is_err() {
                            break;
                        }
                        continue;
                    };
                    if value["project_id"]
                        .as_str()
                        .is_some_and(|project_id| project_id != conversation.project_id)
                    {
                        let error = json!({
                            "type": "error",
                            "code": "project_context_mismatch",
                            "message": "client project does not match the authoritative conversation",
                            "conversation_id": conversation_id,
                        });
                        if sender.send(Message::Text(error.to_string())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    if let Err(code) = local_feature_authority_v2::require_feature(&state, &authenticated,
                        "builtin-desktop-feature-agent-workspace-tenant-agent-workspace") {
                        let error = json!({"type":"error","code":code,"message":"Agent workspace is unavailable","conversation_id":conversation_id});
                        if sender.send(Message::Text(error.to_string())).await.is_err() { break; }
                        continue;
                    }
                    let operation_generation = match state.acquire_agent_operation_generation_v2() {
                        Ok(generation) => generation,
                        Err(error) => {
                            let reason = error.reason();
                            let event = json!({"type":"error","code":reason.code(),"message":reason.message(),"conversation_id":conversation_id});
                            if sender.send(Message::Text(event.to_string())).await.is_err() { break; }
                            continue;
                        }
                    };
                    let selection = match execution_selection_from_agent_message(&value) {
                        Ok(selection) => selection,
                        Err(message) => {
                            let error = json!({
                                "type": "error",
                                "code": "invalid_execution_selection",
                                "message": message,
                                "conversation_id": conversation_id,
                            });
                            if sender.send(Message::Text(error.to_string())).await.is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    let message_id = match value.get("message_id") {
                        None => format!("local-message-{}", Uuid::new_v4()),
                        Some(Value::String(id)) if !id.trim().is_empty() && id.chars().count() <= 255 => id.clone(),
                        Some(_) => {
                            let error = json!({"type":"error", "code":"INVALID_MESSAGE_ID", "message":"message_id must be a non-empty string of at most 255 characters", "conversation_id":conversation_id});
                            if sender.send(Message::Text(error.to_string())).await.is_err() { break; }
                            continue;
                        }
                    };
                    let payload_hash = client_turn_payload_hash(
                        &conversation_id, &conversation.project_id, &message, None,
                        &selection, display_content.as_deref(),
                    );
                    let created = match state.session_store.claim_client_turn(
                        &conversation_id, &message_id, &payload_hash, &now_iso(),
                    ) {
                        Ok(created) => created,
                        Err(error) => {
                            let (code, message) = match error {
                                DesktopClientTurnClaimError::PayloadConflict => ("MESSAGE_ID_CONFLICT", "message_id is already bound to a different request"),
                                DesktopClientTurnClaimError::Storage(_) => ("CLIENT_TURN_UNAVAILABLE", "could not register the client message"),
                            };
                            let error = json!({"type":"error", "code":code, "message":message, "conversation_id":conversation_id, "message_id":message_id});
                            if sender.send(Message::Text(error.to_string())).await.is_err() { break; }
                            continue;
                        }
                    };
                    if !created {
                        conversations.insert(conversation_id.clone());
                        let ack = json!({"type":"ack", "action":"send_message", "conversation_id":conversation_id, "message_id":message_id, "created":false, "replayed":true});
                        if sender.send(Message::Text(ack.to_string())).await.is_err() { break; }
                        continue;
                    }
                    if let Err(message) = state.session_store.save_execution_selection(
                        &conversation_id,
                        &message_id,
                        &selection,
                        &now_iso(),
                    ) {
                        let error = json!({
                            "type": "error",
                            "code": "execution_selection_unavailable",
                            "message": message,
                            "conversation_id": conversation_id,
                        });
                        if sender.send(Message::Text(error.to_string())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    conversations.insert(conversation_id.clone());
                    let ack = json!({
                        "type": "ack",
                        "action": "send_message",
                        "conversation_id": conversation_id,
                        "message_id": message_id,
                    });
                    // A claimed turn must still be dispatched if the acknowledgement is lost.
                    // A reconnect replays the durable claim instead of launching a second turn.
                    let acknowledgement_sent = sender.send(Message::Text(ack.to_string())).await.is_ok();
                    let run_state = Arc::clone(&state);
                    let native_authorization = knowledge_authority_v2::agent_access::RunAuthorization::capture(
                        authenticated.clone(),
                        operation_generation.clone(),
                        &conversation,
                        &message_id,
                        None,
                    );
                    let project_id = conversation.project_id;
                    // Each new turn pins the active generation; closing the socket
                    // cannot release a generation still owned by that operation.
                    tokio::spawn(async move {
                        knowledge_authority_v2::agent_access::scope(native_authorization, async move {
                            run_state
                                .run_agent_message_for_role_with_generation(
                                    conversation_id,
                                    project_id,
                                    message,
                                    message_id,
                                    None,
                                    None,
                                    None,
                                    operation_generation,
                                    display_content,
                                )
                                .await;
                        }).await;
                    });
                    if !acknowledgement_sent { break; }
                } else if kind == "stop_session" {
                    let receipt = agent_stop::handle_command(&state, &authenticated, &value);
                    if sender.send(Message::Text(receipt.to_string())).await.is_err() { break; }
                } else if kind == "steer" || kind == "kill_run" {
                    let receipt = subagent_control::handle_command(&state, &authenticated, &value).await;
                    if sender.send(Message::Text(receipt.to_string())).await.is_err() {
                        break;
                    }
                } else if kind == "subscribe" {
                    let Some(conversation_id) = value["conversation_id"].as_str() else {
                        continue;
                    };
                    if conversation_id.is_empty() {
                        continue;
                    }
                    let scoped = state
                        .session_store
                        .conversation(conversation_id)
                        .ok()
                        .flatten()
                        .is_some_and(|conversation| {
                            conversation.project_id == authenticated.workspace.project_id
                                && conversation.tenant_id == authenticated.workspace.tenant_id
                        });
                    if !scoped {
                        let error = json!({
                            "type": "error",
                            "code": "resource_outside_active_context",
                            "message": "conversation is outside the active workspace context",
                            "conversation_id": conversation_id,
                        });
                        if sender.send(Message::Text(error.to_string())).await.is_err() {
                            break;
                        }
                        continue;
                    }
                    conversations.insert(conversation_id.to_string());
                    let ack = json!({
                        "type": "ack",
                        "action": "subscribe",
                        "conversation_id": conversation_id,
                    });
                    let _ = sender.send(Message::Text(ack.to_string())).await;
                }
            }
            event = events.recv() => {
                let Ok(event) = event else {
                    continue;
                };
                if !state
                    .session_store
                    .session_context_is_current(&authenticated, Utc::now().timestamp_millis())
                    .unwrap_or(false)
                {
                    let error = json!({
                        "type": "error",
                        "code": "stale_workspace_context",
                        "message": "desktop session or workspace context is no longer active",
                    });
                    let _ = sender.send(Message::Text(error.to_string())).await;
                    break;
                }
                if !is_subscribed_event(&event, &conversations) {
                    continue;
                }
                if sender.send(Message::Text(event.to_string())).await.is_err() {
                    break;
                }
            }
        }
    }
}

fn is_subscribed_event(event: &Value, conversations: &HashSet<String>) -> bool {
    event["conversation_id"]
        .as_str()
        .is_some_and(|conversation_id| conversations.contains(conversation_id))
}

#[derive(Deserialize)]
struct StartTerminalBody {
    run_id: String,
    expected_run_revision: u64,
}

#[derive(Deserialize)]
struct TerminalSocketQuery {
    session_id: String,
}

fn validate_terminal_session_lease(
    state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    project_id: &str,
    lease: &TerminalSessionLease,
) -> Result<PathBuf, (StatusCode, Json<Value>)> {
    let expires_at = chrono::DateTime::parse_from_rfc3339(&lease.expires_at).map_err(|_| {
        (
            StatusCode::CONFLICT,
            Json(json!({ "detail": "terminal session expiry is invalid" })),
        )
    })?;
    if expires_at <= Utc::now() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({ "detail": "terminal session attach window expired" })),
        ));
    }
    validate_terminal_session_authority(state, authenticated, project_id, lease)
}

fn validate_terminal_session_authority(
    state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    project_id: &str,
    lease: &TerminalSessionLease,
) -> Result<PathBuf, (StatusCode, Json<Value>)> {
    if lease.project_id != project_id
        || lease.auth_session_id != authenticated.session_id
        || lease.user_id != authenticated.user.user_id
        || lease.context_revision != authenticated.workspace.revision
    {
        return Err(active_workspace_scope_error());
    }
    let run = state
        .session_store
        .run(&lease.run_id)
        .map_err(local_store_error)?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({ "detail": "terminal source run not found" })),
            )
        })?;
    let environment = run.environment.as_ref();
    let lease_is_current = run.project_id == lease.project_id
        && run.conversation_id == lease.conversation_id
        && run.revision == lease.run_revision
        && run.status == DesktopRunStatus::Running
        && environment.is_some_and(|environment| {
            environment.id == lease.environment_id
                && FsPath::new(&environment.workspace_path) == lease.cwd.as_path()
        });
    if !lease_is_current {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "detail": "terminal session is stale for the authoritative run",
                "run_id": run.id,
                "expected_revision": lease.run_revision,
                "actual_revision": run.revision,
                "status": run.status,
            })),
        ));
    }
    Ok(lease.cwd.clone())
}

fn terminal_session_authority_is_current(
    state: &LocalRuntimeState,
    authenticated: &AuthenticatedContext,
    project_id: &str,
    lease: &TerminalSessionLease,
) -> bool {
    state
        .session_store
        .session_context_is_current(authenticated, Utc::now().timestamp_millis())
        .unwrap_or(false)
        && validate_terminal_session_authority(state, authenticated, project_id, lease).is_ok()
}

#[expect(
    clippy::too_many_arguments,
    reason = "socket owns each authenticated admission value through PTY drain"
)]
async fn terminal_socket_loop(
    socket: WebSocket,
    cwd: PathBuf,
    session_id: String,
    state: Arc<LocalRuntimeState>,
    authenticated: AuthenticatedContext,
    project_id: String,
    lease: TerminalSessionLease,
    plugin_generation: Option<Arc<ActivePlatformPluginGenerationLeaseV2>>,
) {
    let (mut sender, mut receiver) = socket.split();
    // The PTY owner retains admission through process and reader drain, including
    // cancellation of this upgraded WebSocket task.
    let mut terminal = match terminal_pty_v2::TerminalPtyV2::start(cwd, plugin_generation.clone()) {
        Ok(terminal) => terminal,
        Err(error) => {
            let _ = sender
                .send(Message::Text(
                    json!({ "type": "error", "message": error }).to_string(),
                ))
                .await;
            return;
        }
    };
    if let Err(error) = terminal.ready().await {
        terminal.shutdown();
        if let Err(cleanup_error) = terminal.drain().await {
            tracing::error!(%cleanup_error, "terminal initialization cleanup failed");
        }
        let _ = sender
            .send(Message::Text(
                json!({ "type": "error", "message": error }).to_string(),
            ))
            .await;
        return;
    }
    if !terminal_session_authority_is_current(&state, &authenticated, &project_id, &lease) {
        terminal.shutdown();
        if let Err(error) = terminal.drain().await {
            tracing::error!(%error, "revoked terminal initialization cleanup failed");
        }
        let _ = sender
            .send(Message::Text(
                json!({
                    "type": "authority_revoked",
                    "code": "terminal_authority_revoked",
                    "message": "terminal authority is no longer current",
                })
                .to_string(),
            ))
            .await;
        return;
    }
    if sender
        .send(Message::Text(
            json!({
                "type": "connected",
                "session_id": session_id,
                "conversation_id": lease.conversation_id,
                "run_id": lease.run_id,
                "run_revision": lease.run_revision,
                "environment_id": lease.environment_id,
                "cols": 120,
                "rows": 32,
            })
            .to_string(),
        ))
        .await
        .is_err()
    {
        terminal.shutdown();
        if let Err(error) = terminal.drain().await {
            tracing::error!(%error, "terminal connection cleanup failed");
        }
        return;
    }
    let mut authority_check = tokio::time::interval(std::time::Duration::from_secs(1));
    loop {
        tokio::select! {
            incoming = receiver.next() => {
                let Some(Ok(Message::Text(text))) = incoming else {
                    break;
                };
                if !terminal_session_authority_is_current(
                    &state,
                    &authenticated,
                    &project_id,
                    &lease,
                ) {
                    let _ = sender
                        .send(Message::Text(
                            json!({
                                "type": "authority_revoked",
                                "code": "terminal_authority_revoked",
                                "message": "terminal authority is no longer current",
                            })
                            .to_string(),
                        ))
                        .await;
                    break;
                }
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                match value["type"].as_str() {
                    Some("input") => {
                        let data = value["data"].as_str().unwrap_or_default();
                        if terminal.try_input(data.as_bytes().to_vec()).is_err() {
                            break;
                        }
                    }
                    Some("resize") => {
                        let cols = value["cols"].as_u64().unwrap_or(120).clamp(1, 400) as u16;
                        let rows = value["rows"].as_u64().unwrap_or(32).clamp(1, 200) as u16;
                        if terminal.try_resize(cols, rows).is_err() {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            _ = authority_check.tick() => {
                if !terminal_session_authority_is_current(
                    &state,
                    &authenticated,
                    &project_id,
                    &lease,
                ) {
                    let _ = sender
                        .send(Message::Text(
                            json!({
                                "type": "authority_revoked",
                                "code": "terminal_authority_revoked",
                                "message": "terminal authority is no longer current",
                            })
                            .to_string(),
                        ))
                        .await;
                    break;
                }
            }
            output = terminal.output() => {
                let Some(output) = output else {
                    break;
                };
                if sender
                    .send(Message::Text(json!({ "type": "output", "data": output }).to_string()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }
    }
    terminal.shutdown();
    if let Err(error) = terminal.drain().await {
        tracing::error!(%error, "terminal PTY cleanup failed");
    }
    drop(sender);
    drop(receiver);
    drop(plugin_generation);
}

#[derive(Deserialize)]
struct McpToolCallBody {
    run_id: String,
    expected_run_revision: u64,
    name: String,
    #[serde(default)]
    arguments: Value,
}

struct LocalTimelineObserver {
    state: Arc<LocalRuntimeState>,
    conversation_id: String,
    message_id: String,
    profile: execution_profile::ExecutionProfile,
    goal: String,
    mcp_metadata: std::collections::BTreeMap<String, tool_authority::ToolMetadata>,
    plugin_metadata: Mutex<local_plugin_tool_host_v2::PluginTimelineMetadataV2>,
    tool_calls: AtomicU64,
    profile_completed: std::sync::atomic::AtomicBool,
}

impl LocalTimelineObserver {
    fn new(
        state: Arc<LocalRuntimeState>,
        conversation_id: String,
        message_id: String,
        profile: execution_profile::ExecutionProfile,
        goal: String,
    ) -> Self {
        // Capture the scoped catalog and server allow-list used for execution.
        // A failed catalog lookup keeps dynamic aliases unavailable in the timeline.
        let mcp_metadata = state
            .session_store
            .conversation(&conversation_id)
            .ok()
            .flatten()
            .and_then(|conversation| {
                mcp_agent_tool_host::McpAgentToolHost::new(
                    Arc::clone(&state.mcp_supervisor),
                    mcp_supervisor::McpScope {
                        tenant_id: conversation.tenant_id,
                        project_id: conversation.project_id,
                    },
                    message_id.clone(),
                    Some(&profile.allowed_mcp_servers),
                )
                .ok()
            })
            .map(|host| host.authority_metadata_by_name())
            .unwrap_or_default();
        let observer = Self {
            state,
            conversation_id,
            message_id,
            profile,
            goal,
            mcp_metadata,
            plugin_metadata: Mutex::new(Default::default()),
            tool_calls: AtomicU64::new(0),
            profile_completed: std::sync::atomic::AtomicBool::new(false),
        };
        observer.publish_profile_start();
        observer
    }

    fn set_plugin_metadata(&self, metadata: local_plugin_tool_host_v2::PluginTimelineMetadataV2) {
        if let Ok(mut current) = self.plugin_metadata.lock() {
            *current = metadata;
        }
    }

    fn redact_tool_payload(&self, tool: &str, payload: &str) -> String {
        let Ok(metadata) = self.plugin_metadata.lock() else {
            return "[UNAVAILABLE]".into();
        };
        if let Some(redacted) = metadata.redact(tool, payload) {
            return redacted;
        }
        let Some(metadata) = self.mcp_metadata.get(tool) else {
            return authorized_tool_host::redact_tool_payload(tool, payload);
        };
        let Ok(value) = serde_json::from_str::<Value>(payload) else {
            return "[UNPARSEABLE]".into();
        };
        let redacted =
            tool_authority::redact_sensitive_fields(&value, &metadata.sensitive_input_fields);
        serde_json::to_string(&redacted).unwrap_or_else(|_| "[UNAVAILABLE]".into())
    }

    fn publish_profile_start(&self) {
        if let Some(skill) = self.profile.skill.as_ref() {
            for (kind, payload) in [
                (
                    "skill_matched",
                    json!({
                        "skill_id": skill.id,
                        "skill_name": skill.name,
                        "tools": self.profile.allowed_tools,
                        "execution_mode": "forced",
                    }),
                ),
                (
                    "skill_execution_start",
                    json!({
                        "skill_id": skill.id,
                        "skill_name": skill.name,
                        "query": self.goal,
                    }),
                ),
            ] {
                let item = self.state.timeline_item(
                    kind,
                    self.conversation_id.clone(),
                    None,
                    None,
                    None,
                    payload,
                );
                self.state.append_timeline(&self.conversation_id, item);
            }
        }
    }

    fn complete_profile(&self, summary: &str, success: bool) {
        if self
            .profile_completed
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        if let Some(skill) = self.profile.skill.as_ref() {
            let item = self.state.timeline_item(
                "skill_execution_complete",
                self.conversation_id.clone(),
                None,
                None,
                None,
                json!({
                    "skill_id": skill.id,
                    "skill_name": skill.name,
                    "success": success,
                    "summary": summary,
                    "tool_calls_count": self.tool_calls.load(Ordering::Acquire),
                }),
            );
            self.state.append_timeline(&self.conversation_id, item);
        }
        let item = self.state.timeline_item(
            "complete",
            self.conversation_id.clone(),
            Some(self.message_id.clone()),
            None,
            None,
            json!({
                "success": success,
                "summary": summary,
            }),
        );
        self.state.append_timeline(&self.conversation_id, item);
    }
}

#[async_trait]
impl ReActObserver for LocalTimelineObserver {
    async fn on_tool_control(
        &self,
        session: &str,
        round: u64,
        tool: &str,
        input: &str,
        result: &agistack_core::ports::ToolResult,
    ) -> CoreResult<agistack_core::agent::ToolControlResolution> {
        self.observe_control(session, round, tool, input, result)
            .await
    }

    fn on_text_end(&self, _session_id: &str, round: u64) {
        let message_id = format!("local-assistant-{}-{round}", self.message_id);
        let item = self.state.timeline_item(
            "text_end",
            self.conversation_id.clone(),
            Some(message_id.clone()),
            Some("assistant"),
            None,
            json!({ "message_id": message_id, "round": round }),
        );
        let _ = self.state.events.send(item);
    }

    fn on_text_delta(&self, _session_id: &str, round: u64, delta: &str) {
        if delta.is_empty() {
            return;
        }
        let message_id = format!("local-assistant-{}-{round}", self.message_id);
        let item = self.state.timeline_item(
            "text_delta",
            self.conversation_id.clone(),
            Some(message_id.clone()),
            Some("assistant"),
            Some(delta.to_string()),
            json!({ "delta": delta, "message_id": message_id, "round": round }),
        );
        // Provisional tokens are live-only; the completed answer is persisted once.
        let _ = self.state.events.send(item);
    }

    async fn on_tool_call(
        &self,
        _session_id: &str,
        round: u64,
        tool: &str,
        input_json: &str,
    ) -> CoreResult<()> {
        let tool_call_count = self.tool_calls.fetch_add(1, Ordering::AcqRel) + 1;
        let redacted_input = self.redact_tool_payload(tool, input_json);
        let mut item = self.state.timeline_item(
            "act",
            self.conversation_id.clone(),
            None,
            None,
            None,
            json!({
                "tool_name": tool,
                "tool_input": redacted_input,
                "round": round,
                // ReAct dispatches exactly one tool action per round. The message
                // identifies the execution; replay retains the same protocol ID.
                "tool_call_id": format!("{}:tool:{round}", self.message_id),
                "conversation_id": self.conversation_id,
                "message_id": self.message_id,
                "display": timeline_presentation::display(tool),
            }),
        );
        item["toolName"] = json!(tool);
        item["toolInput"] = json!(redacted_input);
        item["round"] = json!(round);
        item["display"] = timeline_presentation::display(tool);
        if let Some(extra) = timeline_presentation::computer_use_display(tool, &redacted_input, "")
        {
            if let Some(display_object) = item["display"].as_object_mut() {
                if let Some(extra_object) = extra.as_object() {
                    for (key, value) in extra_object {
                        display_object.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        if let Some(metadata) = timeline_presentation::input_file_metadata(tool, &redacted_input) {
            item["fileMetadata"] = metadata.clone();
            item["payload"]["file_metadata"] = metadata.clone();
            item["data"]["file_metadata"] = metadata;
        }
        self.state.append_timeline(&self.conversation_id, item);
        if let Some(skill) = self.profile.skill.as_ref() {
            let item = self.state.timeline_item(
                "skill_tool_start",
                self.conversation_id.clone(),
                None,
                None,
                None,
                json!({
                    "skill_id": skill.id,
                    "skill_name": skill.name,
                    "tool_name": tool,
                    "tool_input": redacted_input,
                    "step_index": tool_call_count,
                    "status": "running",
                }),
            );
            self.state.append_timeline(&self.conversation_id, item);
        }
        Ok(())
    }

    async fn on_tool_result(
        &self,
        _session_id: &str,
        round: u64,
        tool: &str,
        input_json: &str,
        output_json: &str,
    ) -> CoreResult<()> {
        let is_error = timeline_presentation::tool_result_is_error(output_json);
        let redacted_input = self.redact_tool_payload(tool, input_json);
        let redacted_output = self.redact_tool_payload(tool, output_json);
        let mut item = self.state.timeline_item(
            "observe",
            self.conversation_id.clone(),
            None,
            None,
            None,
            json!({
                "tool_name": tool,
                "tool_input": redacted_input,
                "tool_output": redacted_output,
                "observation": redacted_output,
                "is_error": is_error,
                "round": round,
                // ReAct dispatches exactly one tool action per round. The message
                // identifies the execution; replay retains the same protocol ID.
                "tool_call_id": format!("{}:tool:{round}", self.message_id),
                "conversation_id": self.conversation_id,
                "message_id": self.message_id,
                "display": timeline_presentation::display(tool),
            }),
        );
        item["toolName"] = json!(tool);
        item["toolInput"] = json!(redacted_input);
        item["toolOutput"] = json!(redacted_output);
        item["isError"] = json!(is_error);
        item["round"] = json!(round);
        item["display"] = timeline_presentation::display(tool);
        if let Some(extra) =
            timeline_presentation::computer_use_display(tool, &redacted_input, &redacted_output)
        {
            if let Some(display_object) = item["display"].as_object_mut() {
                if let Some(extra_object) = extra.as_object() {
                    for (key, value) in extra_object {
                        display_object.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        if let Some(metadata) = timeline_presentation::input_file_metadata(tool, &redacted_input) {
            item["fileMetadata"] = metadata.clone();
            item["payload"]["file_metadata"] = metadata.clone();
            item["data"]["file_metadata"] = metadata;
        }
        if let Some(computer_metadata) =
            timeline_presentation::computer_use_metadata(&redacted_output)
        {
            item["computerUse"] = computer_metadata.clone();
            item["payload"]["computer_use"] = computer_metadata.clone();
            item["data"]["computer_use"] = computer_metadata;
        }
        if let Some(file_metadata) = timeline_presentation::file_metadata(&redacted_output) {
            if let Some(metadata) = item["fileMetadata"].as_object_mut() {
                metadata.extend(
                    file_metadata
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(key, value)| (key.clone(), value.clone())),
                );
            } else {
                item["fileMetadata"] = file_metadata;
            }
            item["payload"]["file_metadata"] = item["fileMetadata"].clone();
            item["data"]["file_metadata"] = item["fileMetadata"].clone();
        }
        self.state.append_timeline(&self.conversation_id, item);
        if let Some(skill) = self.profile.skill.as_ref() {
            let item = self.state.timeline_item(
                "skill_tool_result",
                self.conversation_id.clone(),
                None,
                None,
                None,
                json!({
                    "skill_id": skill.id,
                    "skill_name": skill.name,
                    "tool_name": tool,
                    "result": redacted_output,
                    "step_index": self.tool_calls.load(Ordering::Acquire),
                    "status": if is_error { "failed" } else { "completed" },
                }),
            );
            self.state.append_timeline(&self.conversation_id, item);
        }
        if !is_error && tool == SUBMIT_PLAN_TOOL_NAME {
            let item = self.state.timeline_item(
                "assistant_message",
                self.conversation_id.clone(),
                Some(format!("local-assistant-{}", Uuid::new_v4())),
                Some("assistant"),
                Some("Plan ready for review.".to_string()),
                json!({ "completion_reason": "plan_submitted" }),
            );
            self.state.append_timeline(&self.conversation_id, item);
            self.complete_profile("Structured plan submitted", true);
        }
        if !is_error && matches!(tool, "export_artifact" | "batch_export_artifacts") {
            let run_id = self
                .state
                .session_store
                .list_runs(&self.conversation_id)
                .ok()
                .and_then(|runs| runs.into_iter().next())
                .map(|run| run.id);
            for output in artifact_tool_outputs(tool, output_json) {
                match self.state.session_store.record_artifact_version(
                    &self.conversation_id,
                    run_id.as_deref(),
                    &output,
                    &now_iso(),
                ) {
                    Ok(version) => {
                        let mut artifact_item = self.state.timeline_item(
                            "artifact_ready",
                            self.conversation_id.clone(),
                            None,
                            Some("agent"),
                            Some(format!(
                                "{} v{} is ready for review",
                                version.filename, version.version
                            )),
                            serde_json::to_value(&version).unwrap_or_else(|_| json!({})),
                        );
                        artifact_item["artifactId"] = json!(version.artifact_id);
                        artifact_item["artifactVersionId"] = json!(version.id);
                        artifact_item["filename"] = json!(version.filename);
                        self.state
                            .append_timeline(&self.conversation_id, artifact_item);
                    }
                    Err(error) => eprintln!("failed to persist artifact version: {error}"),
                }
            }
        }
        Ok(())
    }

    async fn on_tool_error(
        &self,
        _session_id: &str,
        round: u64,
        tool: &str,
        input_json: &str,
        error: &CoreError,
    ) -> CoreResult<()> {
        let redacted_input = self.redact_tool_payload(tool, input_json);
        let redacted_error =
            self.redact_tool_payload(tool, &json!({ "error": error.to_string() }).to_string());
        let mut item = self.state.timeline_item(
            "observe",
            self.conversation_id.clone(),
            None,
            None,
            None,
            json!({
                "tool_name": tool,
                "tool_input": redacted_input,
                "tool_output": redacted_error,
                "observation": redacted_error,
                "error": redacted_error,
                "is_error": true,
                "round": round,
                // ReAct dispatches exactly one tool action per round. The message
                // identifies the execution; replay retains the same protocol ID.
                "tool_call_id": format!("{}:tool:{round}", self.message_id),
                "conversation_id": self.conversation_id,
                "message_id": self.message_id,
                "display": timeline_presentation::display(tool),
            }),
        );
        item["toolName"] = json!(tool);
        item["toolInput"] = json!(redacted_input);
        item["toolOutput"] = json!(redacted_error);
        item["error"] = json!(redacted_error);
        item["isError"] = json!(true);
        item["round"] = json!(round);
        item["display"] = timeline_presentation::display(tool);
        if let Some(metadata) = timeline_presentation::input_file_metadata(tool, &redacted_input) {
            item["fileMetadata"] = metadata.clone();
            item["payload"]["file_metadata"] = metadata.clone();
            item["data"]["file_metadata"] = metadata;
        }
        self.state.append_timeline(&self.conversation_id, item);
        if let Some(skill) = self.profile.skill.as_ref() {
            let item = self.state.timeline_item(
                "skill_tool_result",
                self.conversation_id.clone(),
                None,
                None,
                None,
                json!({
                    "skill_id": skill.id,
                    "skill_name": skill.name,
                    "tool_name": tool,
                    "error": redacted_error,
                    "step_index": self.tool_calls.load(Ordering::Acquire),
                    "status": "failed",
                }),
            );
            self.state.append_timeline(&self.conversation_id, item);
        }
        Ok(())
    }

    async fn on_finish(&self, _session_id: &str, round: u64, answer: &str) -> CoreResult<()> {
        let item = self.state.timeline_item(
            "assistant_message",
            self.conversation_id.clone(),
            Some(format!("local-assistant-{}-{round}", self.message_id)),
            Some("assistant"),
            Some(answer.to_string()),
            json!({}),
        );
        self.state.append_timeline(&self.conversation_id, item);
        self.complete_profile(answer, true);
        Ok(())
    }
}

fn artifact_tool_outputs(tool: &str, output_json: &str) -> Vec<Value> {
    let Ok(wrapper) = serde_json::from_str::<Value>(output_json) else {
        return Vec::new();
    };
    if wrapper
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Vec::new();
    }
    let Some(text) = wrapper
        .get("content")
        .and_then(Value::as_array)
        .and_then(|content| content.first())
        .and_then(|content| content.get("text"))
        .and_then(Value::as_str)
    else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    if tool == "batch_export_artifacts" {
        return value
            .get("artifacts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
    }
    vec![value]
}

struct FailoverLlm {
    candidates: Vec<Arc<dyn LlmPort>>,
}

struct MeteredLlm {
    inner: Arc<dyn LlmPort>,
    session_store: DesktopSessionStore,
    provider_id: String,
    tenant_id: String,
    model_name: String,
}

impl MeteredLlm {
    fn record_success(&self, started_at: std::time::Instant) {
        let response_time_ms = i64::try_from(started_at.elapsed().as_millis()).unwrap_or(i64::MAX);
        let created_at = now_iso();
        let _ = self
            .session_store
            .record_llm_provider_usage(ProviderUsageRecord {
                provider_id: &self.provider_id,
                tenant_id: &self.tenant_id,
                operation_type: "llm",
                model_name: &self.model_name,
                prompt_tokens: 0,
                completion_tokens: 0,
                cost_usd: None,
                response_time_ms,
                created_at: &created_at,
            });
    }
}

impl FailoverLlm {
    fn from_candidates(candidates: Vec<Arc<dyn LlmPort>>) -> Arc<dyn LlmPort> {
        Arc::new(Self { candidates })
    }

    fn requires_audio(transcript: &[TranscriptEntry]) -> bool {
        transcript
            .iter()
            .flat_map(|entry| &entry.media)
            .any(|media| media.mime_type.starts_with("audio/"))
    }

    fn unavailable_error(audio_required: bool) -> CoreError {
        CoreError::Llm(if audio_required {
            "audio_input_unsupported: no routing target declares audio input support".to_string()
        } else {
            "model_unconfigured: no usable LLM routing targets".to_string()
        })
    }

    async fn attempt<T, F, Fut>(&self, operation: F) -> CoreResult<T>
    where
        F: FnMut(Arc<dyn LlmPort>) -> Fut,
        Fut: std::future::Future<Output = CoreResult<T>>,
    {
        self.attempt_with_media(false, operation).await
    }

    async fn attempt_with_media<T, F, Fut>(
        &self,
        audio_required: bool,
        mut operation: F,
    ) -> CoreResult<T>
    where
        F: FnMut(Arc<dyn LlmPort>) -> Fut,
        Fut: std::future::Future<Output = CoreResult<T>>,
    {
        let mut last_error = None;
        for candidate in &self.candidates {
            if audio_required && !candidate.supports_audio_input() {
                continue;
            }
            match operation(Arc::clone(candidate)).await {
                Ok(value) => return Ok(value),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| Self::unavailable_error(audio_required)))
    }
}

struct UnconfiguredLocalLlm;

#[async_trait]
impl LlmPort for UnconfiguredLocalLlm {
    async fn extract_memory(&self, _episode: &Episode) -> CoreResult<MemoryDraft> {
        Err(CoreError::Llm(
            "model_unconfigured: configure a local LLM provider before starting an agent"
                .to_string(),
        ))
    }

    async fn decide(
        &self,
        _goal: &str,
        _round: u64,
        _transcript: &[TranscriptEntry],
        _available_tools: &[String],
    ) -> CoreResult<AgentAction> {
        Err(CoreError::Llm(
            "model_unconfigured: configure a local LLM provider before starting an agent"
                .to_string(),
        ))
    }
}

#[cfg(test)]
struct MockLocalLlm;

#[cfg(test)]
#[async_trait]
impl LlmPort for MockLocalLlm {
    async fn extract_memory(&self, episode: &Episode) -> CoreResult<MemoryDraft> {
        Ok(MemoryDraft {
            title: "Local memory".to_string(),
            content: episode.content.clone(),
            tags: vec!["local".to_string()],
            entities: Vec::<Entity>::new(),
        })
    }

    async fn decide(
        &self,
        goal: &str,
        _round: u64,
        transcript: &[TranscriptEntry],
        available_tools: &[String],
    ) -> CoreResult<AgentAction> {
        if available_tools
            .iter()
            .any(|tool| tool == SUBMIT_PLAN_TOOL_NAME)
            && !transcript
                .iter()
                .any(|entry| entry.role == Role::Observation)
        {
            return Ok(AgentAction::CallTool {
                tool: SUBMIT_PLAN_TOOL_NAME.to_string(),
                input_json: json!({
                    "tasks": [
                        { "content": "Inspect the context required by the objective", "priority": "high" },
                        { "content": "Complete the approved objective within its stated constraints", "priority": "high" },
                        { "content": "Verify the outcome against the stated success criteria", "priority": "medium" }
                    ]
                })
                .to_string(),
            });
        }
        let observed = transcript
            .iter()
            .rev()
            .find(|entry| entry.role == Role::Observation)
            .map(|entry| format!("\n\nLast tool output:\n{}", entry.content))
            .unwrap_or_default();
        Ok(AgentAction::Finish {
            answer: format!("Local runtime received: {goal}{observed}"),
        })
    }
}

struct AnthropicAgentLlm {
    inner: AnthropicLlm,
}

fn parse_agent_action(raw: &str) -> CoreResult<AgentAction> {
    let cleaned = raw
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    serde_json::from_str(cleaned).map_err(|error| CoreError::Llm(error.to_string()))
}

fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

fn generate_capability_token() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

#[cfg(test)]
mod tests;
