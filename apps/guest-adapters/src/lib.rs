//! Distribution-specific, opt-in ports. Nothing here publishes a plugin,
//! runs a scheduler or grants an installed package access to a service.
use std::path::PathBuf;
use std::sync::Arc;

use agistack_core::ports::{EmbeddingPort, GraphStore, MemoryRepository, VectorIndexPort};
use agistack_core::SandboxMode;
use agistack_desktop_control::DesktopHardwareArbiter;
use agistack_harness::{HarnessRuntime, StatePersistencePort};
use agistack_llm::{ImageBlobResolver, ModelsDevRegistry};
use agistack_orchestration_contracts::SchedulePersistencePort;
use agistack_ptc_wasm::WasmtimePtcRuntime;
use agistack_runtime::{HostKernel, RuntimeResult};
use agistack_sandbox_docker::DockerHardeningPolicy;

pub use agistack_cloud_edge_contracts::{
    DeviceTunnelFrame, DeviceTunnelRelayPort, RelayedTunnelFrame,
};
use agistack_core::ports::session_document::SessionDocumentPort;
use agistack_memory_graph_contracts::storage::TenantMemoryResolver;

#[cfg(feature = "dev-workspace")]
mod dev_workspace;
#[cfg(any(
    feature = "dev-workspace",
    feature = "agent-runtime",
    feature = "tools-workspace",
    feature = "skills-rules",
    feature = "workflows"
))]
pub mod dev_workspace_registry;
#[cfg(any(
    feature = "dev-workspace",
    feature = "agent-runtime",
    feature = "tools-workspace",
    feature = "skills-rules",
    feature = "workflows"
))]
pub mod workspace_sync;

pub const DUPLEX_ENDPOINT_SOURCES: &[(&str, &str)] = &[
    #[cfg(feature = "bot-acp")]
    (agistack_bot_acp::PLUGIN_ID, "AGISTACK_BOT_ACP_ENDPOINTS"),
];

/// Project-bound ports. Only the corresponding service can access each purpose.
#[derive(Clone)]
pub struct SessionDocuments {
    pub project: String,
    pub workflows: Arc<dyn SessionDocumentPort>,
    pub goals: Arc<dyn SessionDocumentPort>,
}

pub struct Resources {
    pub runtime_profile: String,
    pub workspace_root: PathBuf,
    pub data_dir: PathBuf,
    pub desktop_arbiter: Option<Arc<DesktopHardwareArbiter>>,
    pub harness: Arc<HarnessRuntime>,
    pub models_registry: Arc<ModelsDevRegistry>,
    pub ptc_runtime: Arc<WasmtimePtcRuntime>,
    pub memories: Arc<dyn MemoryRepository>,
    pub memory_resolver: Option<Arc<dyn TenantMemoryResolver>>,
    pub graph: Arc<dyn GraphStore>,
    pub vectors: Option<Arc<dyn VectorIndexPort>>,
    pub embedder: Option<Arc<dyn EmbeddingPort>>,
    pub image_resolver: Option<Arc<dyn ImageBlobResolver>>,
    pub legacy_plans: Arc<dyn SessionDocumentPort>,
    pub legacy_todos: Arc<dyn SessionDocumentPort>,
    pub session_documents: Option<SessionDocuments>,
    pub state_persistence: Arc<dyn StatePersistencePort>,
    pub schedule_ledger: Arc<dyn agistack_runtime::journal::AggregateLedger>,
    pub schedule_persistence: Arc<dyn SchedulePersistencePort>,
    pub tunnel_relay: Option<Arc<dyn DeviceTunnelRelayPort>>,
    pub default_provider: String,
    pub default_model: String,
    pub default_base_url: String,
    pub default_permission_preset: String,
    pub default_sandbox_backend: String,
    pub default_sandbox_mode: SandboxMode,
    pub default_allow_network: bool,
    pub default_timeout_ms: u64,
    pub default_docker_image: String,
    pub enforce_docker_sandbox: bool,
    pub docker_hardening: DockerHardeningPolicy,
}

impl Resources {
    /// Bind declarations only. Each loader captures just the ports it needs.
    pub fn bind(self, kernel: &HostKernel) -> RuntimeResult<()> {
        // A distribution with no native continuations supports standalone guests.
        let _ = kernel;
        #[cfg(feature = "cloud-edge")]
        {
            let profile = self.runtime_profile.clone();
            let tunnel_relay = self.tunnel_relay;
            kernel.register_guest_adapter(agistack_cloud_edge::manifest(), move || {
                let factory = agistack_cloud_edge::CloudEdgeFactory::new(profile);
                Arc::new(match tunnel_relay {
                    Some(relay) => factory.with_tunnel_relay(relay),
                    None => factory,
                })
            })?;
        }
        #[cfg(feature = "cloud-sandbox")]
        {
            let image = self.default_docker_image.clone();
            let policy = self.docker_hardening.clone();
            kernel.register_guest_adapter(agistack_cloud_sandbox::manifest(), move || {
                Arc::new(agistack_cloud_sandbox::CloudSandboxFactory::new(
                    image, policy,
                ))
            })?;
        }
        #[cfg(feature = "cua")]
        {
            use agistack_cua_plugin::{CuaFactory, CuaImageStore};
            let path = self.data_dir.join("cua_permissions.json");
            let ptc = self.ptc_runtime.clone();
            let arbiter = self.desktop_arbiter.clone();
            let attachments = (self.runtime_profile == "desktop")
                .then(|| self.harness.attachments().cloned())
                .flatten();
            kernel.register_guest_adapter(agistack_cua_plugin::manifest(), move || {
                let mut cua = CuaFactory::new(path, ptc).with_hardware_arbiter(arbiter);
                if let Some(attachments) = attachments {
                    // Only expose the write operation. The host assigns the attachment ID.
                    let save: CuaImageStore = Arc::new(move |session, mime, bytes| {
                        let filename = match mime {
                            "image/jpeg" => "screenshot.jpg",
                            _ => "screenshot.png",
                        };
                        attachments
                            .save_bytes(session, filename, mime, bytes)
                            .map(|meta| meta.id)
                    });
                    cua = cua.with_image_store(Some(save));
                }

                Arc::new(cua)
            })?;
        }
        #[cfg(feature = "opensky")]
        {
            use agistack_opensky_plugin::{OpenskyFactory, OpenskyImageStore};
            let attachments = (self.runtime_profile == "desktop")
                .then(|| self.harness.attachments().cloned())
                .flatten();
            kernel.register_guest_adapter(agistack_opensky_plugin::manifest(), move || {
                let mut opensky = OpenskyFactory::new();
                if let Some(attachments) = attachments {
                    let save: OpenskyImageStore = Arc::new(move |session, mime, bytes| {
                        let filename = match mime {
                            "image/jpeg" => "opensky-screenshot.jpg",
                            _ => "opensky-screenshot.png",
                        };
                        attachments
                            .save_bytes(session, filename, mime, bytes)
                            .map(|meta| meta.id)
                    });
                    opensky = opensky.with_image_store(Some(save));
                }
                Arc::new(opensky)
            })?;
        }
        #[cfg(feature = "bot")]
        kernel.register_guest_adapter_with_contracts(
            agistack_bot::manifest(),
            bot_service_contracts(&self.runtime_profile),
            || Arc::new(agistack_bot::BotFactory::default()),
        )?;
        #[cfg(feature = "bot-acp")]
        kernel.register_guest_adapter(agistack_bot_acp::manifest(), || {
            Arc::new(agistack_bot_acp::shared_factory())
        })?;
        #[cfg(feature = "bot-agent-bridge")]
        kernel.register_guest_adapter(agistack_bot_agent_bridge::manifest(), || {
            Arc::new(agistack_bot_agent_bridge::shared_factory())
        })?;
        #[cfg(feature = "legacy-plans")]
        kernel.register_guest_adapter(
            agistack_plan_todo::PlanTodoPlugin::build_manifest(),
            move || {
                Arc::new(agistack_plan_todo::PlanTodoFactory::with_documents(
                    self.legacy_plans,
                    self.legacy_todos,
                ))
            },
        )?;
        #[cfg(feature = "orchestration")]
        {
            let goals = self
                .session_documents
                .as_ref()
                .map(|docs| docs.goals.clone());
            let storage = self.state_persistence.clone();
            kernel.register_guest_adapter(
                agistack_orchestration_plugin::manifest(),
                move || {
                    use agistack_orchestration_plugin::OrchestrationFactory;
                    let scheduler = Some(self.schedule_persistence);
                    let factory = match goals {
                        Some(port) => OrchestrationFactory::with_documents(port, scheduler),
                        None => OrchestrationFactory::new(
                            Some(agistack_harness::state_ports::goal_storage(storage)),
                            scheduler,
                        ),
                    };
                    Arc::new(factory.with_ledger(self.schedule_ledger))
                },
            )?;
        }
        #[cfg(feature = "workflows")]
        {
            let root = self.workspace_root.clone();
            let documents = self.session_documents.map(|d| (d.project, d.workflows));
            kernel.register_guest_adapter(agistack_workflows_plugin::manifest(), move || {
                let factory = agistack_workflows_plugin::WorkflowsFactory::new(
                    dev_workspace_registry::canonicalize_or_keep(&root),
                    Arc::new(workspace_sync::WorkspaceAdapter),
                    Some(agistack_harness::state_ports::workflow_storage(
                        self.state_persistence,
                    )),
                );
                Arc::new(match documents {
                    Some((project, port)) => factory.with_session_documents(project, port),
                    None => factory,
                })
            })?;
        }
        #[cfg(feature = "memory-graph")]
        kernel.register_guest_adapter(agistack_memory_graph_plugin::manifest(), move || {
            let factory = agistack_memory_graph_plugin::MemoryGraphFactory::new(
                self.memories,
                self.graph,
                self.vectors,
                self.embedder,
            );
            Arc::new(match self.memory_resolver {
                Some(resolver) => factory.with_memory_resolver(resolver),
                None => factory,
            })
        })?;
        #[cfg(feature = "ptc-wasm")]
        kernel.register_guest_adapter(agistack_ptc_wasm_plugin::manifest(), move || {
            Arc::new(agistack_ptc_wasm_plugin::PtcWasmFactory::new(
                self.ptc_runtime,
            ))
        })?;
        #[cfg(feature = "mcp")]
        kernel.register_guest_adapter(agistack_mcp_plugin::manifest(), move || {
            Arc::new(agistack_mcp_plugin::McpClientFactory::new(
                self.data_dir.join("mcp_servers.json"),
            ))
        })?;
        #[cfg(feature = "skills-rules")]
        {
            let root = self.workspace_root.clone();
            kernel.register_guest_adapter(agistack_skills_rules_plugin::manifest(), move || {
                Arc::new(agistack_skills_rules_plugin::SkillsRulesFactory::new(
                    dev_workspace_registry::canonicalize_or_keep(&root),
                    Arc::new(workspace_sync::WorkspaceAdapter),
                ))
            })?;
        }
        #[cfg(feature = "tools-workspace")]
        {
            let root = self.workspace_root.clone();
            kernel.register_guest_adapter(agistack_tools_workspace::manifest(), move || {
                Arc::new(
                    agistack_tools_workspace::WorkspaceToolsFactory::new(
                        Arc::new(workspace_sync::WorkspaceAdapter),
                        dev_workspace_registry::canonicalize_or_keep(&root),
                        self.default_sandbox_backend,
                        self.default_sandbox_mode,
                        self.default_allow_network,
                        self.default_timeout_ms,
                        self.default_docker_image,
                    )
                    .with_enforce_docker(self.enforce_docker_sandbox)
                    .with_docker_hardening(self.docker_hardening),
                )
            })?;
        }
        #[cfg(feature = "agent-runtime")]
        kernel.register_guest_adapter(agistack_agent_runtime::manifest(), move || {
            Arc::new(agistack_agent_runtime::AgentRuntimeFactory::new(
                self.harness,
                self.default_permission_preset,
                Arc::new(workspace_sync::WorkspaceAdapter),
            ))
        })?;
        #[cfg(feature = "llm-router")]
        kernel.register_guest_adapter(agistack_llm_router::manifest(), move || {
            Arc::new(agistack_llm_router::LlmRouterFactory::new(
                self.models_registry,
                self.image_resolver,
                self.default_provider,
                self.default_model,
                self.default_base_url,
            ))
        })?;
        #[cfg(feature = "dev-workspace")]
        if self.runtime_profile == "desktop" {
            kernel.register_guest_adapter(agistack_dev_workspace::build_manifest(), move || {
                Arc::new(agistack_dev_workspace::DevWorkspaceFactory::<
                    dev_workspace_registry::DesktopFolders,
                >::new(self.workspace_root))
            })?;
        }
        Ok(())
    }
}

/// Build the independent Bot service contract revisions supported by this Host
/// binary from declaration metadata alone (without touching the Bot `.wasm`
/// guest or forcing the lazy runtime adapter loader).
#[cfg(feature = "bot")]
fn bot_service_contracts(profile: &str) -> Vec<agistack_runtime::ServiceContractSpec> {
    use agistack_runtime::PluginFactory;
    let factory = agistack_bot::BotFactory::default();
    let mut specs = vec![agistack_runtime::ServiceContractSpec::from_manifest(
        "bot",
        "2.1.0",
        agistack_bot::manifest(),
    )];
    for (contract_ver, sample_ver, legacy_vers) in [
        (
            "2.0.0",
            "0.3.7",
            &[
                "0.3.0", "0.3.1", "0.3.2", "0.3.3", "0.3.4", "0.3.5", "0.3.6", "0.3.7",
            ][..],
        ),
        ("1.1.0", "0.2.4", &["0.2.4"][..]),
        ("1.0.0", "0.2.3", &["0.2.1", "0.2.2", "0.2.3"][..]),
    ] {
        if let Some(legacy) = factory.legacy_guest_contract(profile, sample_ver) {
            specs.push(
                agistack_runtime::ServiceContractSpec::from_manifest("bot", contract_ver, legacy)
                    .with_legacy_versions(legacy_vers.iter().copied()),
            );
        }
    }
    specs
}

#[cfg(all(test, feature = "bot"))]
mod bot_contract_tests {
    use super::*;
    use agistack_runtime::PluginFactory;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn host_kernel_advertises_all_bot_contract_revisions_lazily() {
        let kernel = HostKernel::new("desktop");
        let loads = Arc::new(AtomicUsize::new(0));
        let loads_cb = loads.clone();
        kernel
            .register_guest_adapter_with_contracts(
                agistack_bot::manifest(),
                bot_service_contracts("desktop"),
                move || {
                    loads_cb.fetch_add(1, Ordering::SeqCst);
                    Arc::new(agistack_bot::BotFactory::default())
                },
            )
            .unwrap();
        let summaries = kernel.service_contract_summaries();
        let versions: Vec<&str> = summaries["bot"]
            .iter()
            .map(|s| s.contract_version.as_str())
            .collect();
        assert_eq!(versions, vec!["2.1.0", "2.0.0", "1.1.0", "1.0.0"]);

        // Undeclared pre-contract 0.3.7 passes, undeclared unknown 0.3.8 fails,
        // and explicit service_contracts.bot = "^2.0.0" on 0.3.8 passes — all lazily.
        let v037 = agistack_bot::BotFactory::default()
            .legacy_guest_contract("desktop", "0.3.7")
            .unwrap();
        kernel.preflight_guest_service(&v037).unwrap();
        let mut v038 = v037.clone();
        v038.version = "0.3.8".into();
        assert!(kernel.preflight_guest_service(&v038).is_err());
        let mut explicit_20 = agistack_runtime::CompatibilityContracts::default();
        explicit_20
            .service_contracts
            .insert("bot".into(), "^2.0.0".into());
        kernel
            .preflight_guest_service_with_contracts(&v038, &explicit_20)
            .unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 0);

        // Recording verified explicit contracts preserves runtime service lookups
        // (`retains_policy`, `policy_journal`) for 0.3.8 without weakening
        // undeclared `preflight_guest_service(&v038)` or allowing tampering.
        kernel
            .record_verified_package_contracts(&v038, &explicit_20)
            .unwrap();
        assert_eq!(loads.load(Ordering::SeqCst), 0);
        assert!(kernel.preflight_guest_service(&v038).is_err());
        assert!(kernel.retains_policy(&v038).is_ok());
        assert!(kernel.policy_journal(&v038).is_ok());
        assert_eq!(loads.load(Ordering::SeqCst), 1);

        let mut tampered_038 = v038.clone();
        tampered_038
            .permissions
            .required
            .push("sandbox:exec".into());
        assert!(kernel.retains_policy(&tampered_038).is_err());
    }
}
