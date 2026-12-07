//! `agistack-plugin-host`: the **hot-pluggable, multi-layer capability registry**
//! for agi-stack's extensibility axis, plus the control-plane / data-plane config
//! distribution that drives it.
//!
//! It is the production realization of `02-extensibility.md`,
//! `07-plugin-runtime-architecture.md`, and `08-control-data-plane-separation.md`,
//! distilled from the spike in `spikes/rust-portable-core/crates/plugin-host`:
//!
//!   - **Capability registration** (OpenClaw `api.registerTool/…`)
//!     -> [`registry::HotPlugRegistry`] typed registration methods.
//!   - **Plugin shapes** (OpenClaw plain/hybrid/hook-only/non-capability)
//!     -> [`tool::PluginShape`], classified from a manifest's *actual* contributions.
//!   - **Manifest / package contract** -> [`manifest::PluginManifest`].
//!   - **Enable / disable lifecycle** -> [`host::PluginHost`].
//!   - **L2 Skill = data + Rhai** -> [`skill::SkillEngine`]: declarative tool
//!     compositions ([`skill::Skill`]) gated by a sandboxed Rhai trigger,
//!     composing tools already in the registry (`02-extensibility.md` §5b.6).
//!
//! On top of that hot-plug core sits the **control-flow / data-flow split**
//! (Istio + Kubernetes):
//!   - [`control_plane::ControlPlane`] is the authoritative desired-state holder
//!     (K8s API-server-as-SSOT) emitting versioned, typed
//!     [`control_plane::ConfigSnapshot`]s (Istio/Envoy xDS `DiscoveryResponse`).
//!   - [`reconcile::DataPlaneReconciler`] is the level-triggered, declarative
//!     reconciler that converges this registry toward a pushed snapshot and
//!     ACK/NACKs it, keeping the last-good config on rejection.
//!
//! And the seam to the agent core: [`registry::HotPlugRegistry`] implements
//! [`agistack_core::ToolHost`] (see `toolhost`), so the ReAct loop dispatches tool
//! calls through the *current* atomic registry snapshot.
//!
//! Hot-plug mechanism (ADR-0006): the registry is an `Arc<ArcSwap<ToolRegistry>>`.
//! Mutations are *clone -> modify -> atomic swap*; reads are lock-free. A call
//! that captured an older [`registry::ToolRegistry`] snapshot keeps using the old
//! tool version — changes only take effect for calls started after the swap, i.e.
//! at the next **round boundary** (ADR-0005). This is what makes hot-swap safe.
//!
//! Portability invariant (sustains ADR-0001/0003): no tokio, no `std::time`, no
//! task spawning. `arc-swap` and `rhai` (instruction-count sandbox, not
//! wall-clock) compile to every target the core does, including `wasm32`, so the
//! same registry + skill engine run on server, desktop, mobile, and in-browser.
//! (On `wasm32-unknown-unknown`, rhai's transitive `getrandom` uses the `wasm_js`
//! backend — see `.cargo/config.toml`; native targets use the OS RNG.)

pub mod contributions;
pub mod control_plane;
pub mod host;
pub mod manifest;
pub mod native;
pub mod permission_binding;
pub mod protocol_v2;
pub mod reconcile;
pub mod registry;
pub mod skill;
pub mod tool;
pub mod toolhost;

pub use control_plane::{ConfigAck, ConfigSnapshot, ControlPlane, TOOL_REGISTRY_TYPE_URL};
pub use host::{PluginHost, ToolFactory};
pub use manifest::{CapabilityKind, PluginManifest, ToolDecl};
pub use native::{EchoTool, LenTool, NativeToolFactory, UpperTool};
pub use protocol_v2::{
    desktop_sidecar_host_definition_v2, desktop_sidecar_http_routes_definition_v2,
    parse_control_plane_distribution_v2, parse_profile_snapshot_v2, project_snapshot_entries_v2,
    rust_server_host_definition_v2, rust_server_http_routes_definition_v2, ApplyStatusV2,
    ContextV2, ControlPlaneDistributionV2, DataPlaneTargetV2,
    DesktopSidecarHttpRouteContributionV2, FiberPhaseV2, FiberV2, GenerationLeaseV2,
    GenerationManagerV2, GenerationRetirementV2, LoaderV2, PluginDefinitionV2,
    PluginGenerationDescriptorV2, PluginModuleRuntimeV2, PluginProtocolV2Error,
    PluginSnapshotReconcilerV2, PreparedSnapshotApplyV2, ProtocolV2ToolSeam, RuntimeGenerationV2,
    RuntimeV2Error, RustServerHttpRouteContributionV2, ScopeKindV2, ScopeV2, SerialChain,
    SerialObserver, SnapshotApplyReceiptV2, SnapshotPreparationV2, TargetHostDescriptorV2,
    WaterfallChain, WaterfallControl, WaterfallStep, CANONICAL_SEAM_SERVICES,
    DESKTOP_SIDECAR_DEFAULT_HTTP_ROUTE_CONTRIBUTION_ID_V2, DESKTOP_SIDECAR_HOST_MODULE_REF_V2,
    DESKTOP_SIDECAR_HOST_SERVICE_V2, DESKTOP_SIDECAR_HTTP_ROUTES_MODULE_REF_V2,
    DESKTOP_SIDECAR_HTTP_ROUTES_SERVICE_V2, DESKTOP_SIDECAR_HTTP_ROUTES_SERVICE_VERSION_V2,
    DESKTOP_SIDECAR_HTTP_ROUTE_STRATEGY_V2, PLATFORM_PLUGIN_SNAPSHOT_TYPE_URL_V2,
    RUST_SERVER_DEFAULT_HTTP_ROUTE_CONTRIBUTION_ID_V2, RUST_SERVER_HOST_MODULE_REF_V2,
    RUST_SERVER_HOST_SERVICE_V2, RUST_SERVER_HTTP_ROUTES_MODULE_REF_V2,
    RUST_SERVER_HTTP_ROUTES_SERVICE_V2, RUST_SERVER_HTTP_ROUTE_STRATEGY_V2, SEAM_AGENT_LOOP,
    SEAM_COMPACTION, SEAM_INBOX, SEAM_PTC, SEAM_SESSION, SEAM_SPILL, SEAM_SUBAGENT,
    SEAM_SYSTEM_PROMPT, SEAM_TEAM_TASK, SEAM_TOOLS,
};
pub use reconcile::{DataPlaneReconciler, ReconcileOutcome};
pub use registry::{HotPlugRegistry, ToolRegistry};
pub use skill::{Skill, SkillContext, SkillEngine};
pub use tool::{PluginShape, Tool, ToolAccessClass, Trust};
