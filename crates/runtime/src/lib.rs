//! `agistack-runtime`: wasm32-clean zero-privilege microkernel for AGI Stack.
//!
//! Owns strictly the Host microkernel primitives (zero business logic, zero privileged plugins):
//! - [`Context`], [`Fiber`], [`Plugin`], [`PluginMetadata`], [`PluginRegistry`]
//! - [`PluginManifestV2`], [`PluginRuntimeKind`] (complete self-describing Schema v2)
//! - [`HostEventBus`], [`EventEnvelope`] (tenant-isolated Pub/Sub, Request/Reply, Waterfall intercept)
//! - [`HostRouteRegistry`], [`PluginHttpRequest`], [`PluginHttpResponse`] (`/api/v1/p/{plugin_id}/*`)
//! - [`PermissionGrantTable`], [`PrincipalContext`] (Fail-Closed capability & open RBAC enforcement)
//! - [`HostKernel`], [`ScopedHostApi`], [`ZeroPrivilegePlugin`]
//! - [`EffectStack`], [`ScopeTopology`], [`ScopedLayers`], [`Waterfall`], [`Volatile`], 12 [`SeamKey`]s

pub mod context;
pub mod effect;
pub mod event_bus;
pub mod host_api;
pub mod manifest;
pub mod plugin;
pub mod routes;
pub mod scope;
pub mod seams;
pub mod security;
pub mod volatile;
pub mod waterfall;

pub use context::{Context, Fiber, Plugin, RuntimeError, RuntimeResult, SeamKey};
pub use effect::{EffectHandle, EffectStack, EffectState};
pub use event_bus::{
    topic_matches, EventAuditEntry, EventEnvelope, EventInterceptor, EventRequestHandler,
    EventSubscriber, HostEventBus, TopicCatalogEntry, TopicKind,
};
pub use host_api::{
    route_handler, HostKernel, InMemoryScopedStorage, SandboxExecRequest, SandboxExecResult,
    ScopedHostApi, ScopedSandboxPort, ScopedSecretPort, ScopedStoragePort, ZeroPrivilegePlugin,
};
pub use manifest::{
    is_valid_plugin_id, DeclaredPermission, EventHandleSpec, EventInterceptSpec, EventPublishSpec,
    EventSubscribeSpec, PluginAssetsSpec, PluginCompatibilitySpec, PluginDependencySpec,
    PluginEventsSpec, PluginManifestV2, PluginPermissionsSpec, PluginRouteSpec, PluginRuntimeKind,
    PluginRuntimeLimits, PluginRuntimeSpec, PluginSettingsSpec, PluginToolSpec,
    PluginUiCommandSpec, PluginUiRenderer, PluginUiSlotSpec, PluginUiSpec, PluginUiViewSpec,
    RouteAuthMode, SettingsScope, PLUGIN_SCHEMA_VERSION_V2,
};
pub use plugin::{FiberInfo, FiberState, PluginMetadata, PluginRegistry};
pub use routes::{
    HostRouteRegistry, MatchedRoute, PluginHttpRequest, PluginHttpResponse, PluginRouteHandler,
    RegisteredRouteInfo,
};
pub use scope::{ScopeKey, ScopeTopology, ScopedLayers};
pub use seams::{
    ApprovalSeam, CompactionSeam, MemoryGraphPort, MemoryGraphSeam, ModelSeam, PtcSeam,
    SandboxSeam, SchedulePort, ScheduleSeam, ScheduledTriggerInfo, SeamDescriptor, SessionSeam,
    SpillSeam, SubagentTeamSeam, SupervisorSeam, SystemPromptPort, SystemPromptSeam, ToolsSeam,
    CANONICAL_SEAMS,
};
pub use security::{
    permission_matches, CatalogPermissionEntry, PermissionGrantTable, PrincipalContext,
    SecurityAuditRecord, HOST_PERM_EVENTS_INSPECT, HOST_PERM_EVENTS_PUBLISH,
    HOST_PERM_PERMISSIONS_MANAGE, HOST_PERM_PLUGINS_MANAGE, HOST_PERM_ROUTES_INSPECT,
    HOST_PERM_TENANTS_ADMIN, HOST_PERM_USERS_MANAGE,
};
pub use volatile::{validate_json_schema, SettingsNamespaceSpec, SettingsRegistry, Volatile};
pub use waterfall::{
    Next, SerialEvent, SerialListener, Waterfall, WaterfallMiddleware, WaterfallTerminal,
};
