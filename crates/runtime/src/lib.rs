//! `agistack-runtime`: wasm32-clean event-driven zero-privilege microkernel for AGI Stack.
//!
//! Owns strictly the Host microkernel primitives (zero business logic, zero privileged plugins):
//! - [`Context`], [`Fiber`], [`Plugin`], [`PluginMetadata`], [`PluginRegistry`]
//! - [`PluginManifestV2`], [`PluginRuntimeKind`] (complete self-describing Schema v2)
//! - [`HostEventBus`], [`EventEnvelope`] (tenant-isolated Pub/Sub, Request/Reply, Waterfall intercept)
//! - [`HostRouteRegistry`], [`HostWsRouteRegistry`], [`PluginHttpRequest`], [`PluginHttpResponse`] (`/api/v1/p/{plugin_id}/*`)
//! - [`PermissionGrantTable`], [`PrincipalContext`] (Fail-Closed capability & open RBAC enforcement)
//! - [`HostKernel`], [`ScopedHostApi`], [`ZeroPrivilegePlugin`]
//! - [`EffectStack`], [`Waterfall`], [`Volatile`], [`SettingsRegistry`]

pub mod context;
pub mod effect;
pub mod event_bus;
pub mod host_api;
pub mod host_capabilities;
#[cfg(test)]
mod host_capabilities_tests;
pub mod host_ports;
pub mod journal;
pub use agistack_plugin_abi::management;
mod registry;
pub use agistack_plugin_abi::{manifest, DispatchMode};
pub mod scope;
pub use scope::{ScopePath, ScopedLayers};
pub mod plugin;
pub mod routes;
pub mod sandbox_duplex;
pub mod scoped_api;
pub mod security;
mod session_artifact;
pub mod upgrade;
pub use session_artifact::{
    current_session_artifact, current_session_invocation, resume_operation_id, session_module,
    SessionArtifactPort, SessionInvocation, SessionModule, SessionSender, SESSION_DOCUMENT,
};
pub mod volatile;
pub mod waterfall;
pub mod ws_routes;

pub use context::{Context, Fiber, Plugin, RuntimeError, RuntimeResult};
pub use effect::{EffectHandle, EffectStack, EffectState};
pub use event_bus::{
    redact_event_payload, topic_matches, EventAuditEntry, EventEnvelope, EventInterceptor,
    EventRequestHandler, EventSubscriber, ExecutionBinding, HostEventBus, RegisteredProjection,
    TopicCatalogEntry, TopicKind,
};
pub use host_api::{route_handler, HostKernel, PluginFactory, ZeroPrivilegePlugin};
pub use host_capabilities::{
    authorization_contract_fingerprint, contract_version_satisfies, CompatibilityContracts,
    HostCapabilitiesSnapshot, ServiceContractSpec, ServiceContractSummary,
};
pub use host_ports::{
    DesktopAudioFrame, DesktopAudioOpenRequest, DesktopAudioRequest, DesktopAudioResponse,
    DesktopAudioStream, DesktopBrowserRequest, DesktopBrowserResponse, DesktopConsentProposal,
    DesktopConsentVerdict, DesktopHotkeyBinding, DesktopInputRequest, DesktopInputResponse,
    DesktopInspectRequest, DesktopInspectResponse, DesktopLeaseScope, DesktopMouseButton,
    DesktopSurfaceRequest, DesktopSurfaceResponse, HostModelBinding, HostModelMetadata,
    HostRealtimeModelBinding, HostRealtimeModelMetadata, HostSandboxProviderBinding,
    HostSandboxProviderMetadata, InMemoryScopedStorage, JsExecOutcome, JsExecQuota, JsExecRequest,
    JsToolCallOutcome, JsToolInvoker, SandboxAvailability, SandboxExecRequest, SandboxExecResult,
    SandboxFsEntry, SandboxFsOp, SandboxFsRequest, SandboxFsResult, ScopedDesktopPort,
    ScopedSandboxPort, ScopedSecretPort, ScopedStoragePort, WasmJsExecutorPort,
};
pub use journal::{ScopedIdentityPort, ScopedJournalPort};
pub use manifest::{
    collect_secret_field_names, is_valid_plugin_id, DeclaredPermission, EventHandleSpec,
    EventInterceptSpec, EventPublishSpec, EventSubscribeSpec, PluginActivation, PluginAssetsSpec,
    PluginCompatibilitySpec, PluginDependencySpec, PluginEventsSpec, PluginExecution,
    PluginManifestV2, PluginPermissionsSpec, PluginProjectionSpec, PluginRouteSpec,
    PluginRuntimeKind, PluginRuntimeLimits, PluginRuntimeSpec, PluginSettingsSpec, PluginToolSpec,
    PluginUiCommandSpec, PluginUiRenderer, PluginUiSlotSpec, PluginUiSpec, PluginUiViewChrome,
    PluginUiViewSpec, RouteAuthMode, RouteResponseMode, SettingsScope, PLUGIN_SCHEMA_VERSION_V2,
    PLUGIN_SCHEMA_VERSION_V2_1, PLUGIN_SCHEMA_VERSION_V2_2,
};
pub use plugin::{
    dependency_version_satisfies, CapabilityRegistry, FiberInfo, FiberState, PluginMetadata,
    PluginRegistry,
};
pub use routes::{
    format_sse_frame, HostRouteRegistry, MatchedRoute, PluginBodyStream, PluginHttpBody,
    PluginHttpRequest, PluginHttpResponse, PluginRouteHandler, RegisteredRouteInfo,
};
pub use scoped_api::ScopedHostApi;
pub use security::{
    permission_matches, CatalogPermissionEntry, PermissionGrantTable, PrincipalContext,
    SecurityAuditRecord, HOST_PERM_EVENTS_INSPECT, HOST_PERM_EVENTS_PUBLISH,
    HOST_PERM_PERMISSIONS_MANAGE, HOST_PERM_PLUGINS_INSPECT, HOST_PERM_PLUGINS_MANAGE,
    HOST_PERM_ROUTES_INSPECT, HOST_PERM_TENANTS_ADMIN, HOST_PERM_USERS_MANAGE,
};
pub use volatile::{
    merge_json_overlay, redact_value, validate_json_schema, SettingsLookupContext,
    SettingsNamespaceSpec, SettingsRegistry, SettingsScopeKey, Volatile,
};
pub use waterfall::{Next, Waterfall, WaterfallMiddleware, WaterfallTerminal};
pub use ws_routes::{
    ws_channel_pair, ChannelWsSink, ChannelWsStream, HostWsRouteRegistry, MatchedWsRoute,
    PluginWsSession, ScopedWsHandler, ScopedWsPort, WsFrame, WsSink, WsStream,
    DEFAULT_WS_CHANNEL_CAPACITY,
};
