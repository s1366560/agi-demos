//! Desktop computer-use adapter: JSON-RPC client for the `cua-helper` process
//! plus the agent-facing [`ToolHost`]. Contract documented in
//! `docs/cua/agistack-computer-use-replication-plan.md`.

mod ax_tree;
mod catalog;
pub mod client;
mod connector_contract;
mod coordinates;
mod dispatch;
pub mod error;
mod extra_tools;
pub mod framing;
pub mod host;
mod input;
mod status;
pub use input::{CuaInputMode, CuaInputTelemetry, CuaVirtualCursor};
pub use status::{CuaNativeStatus, CuaNativeTarget};

pub mod cua_bridge;
pub mod dsh_engine;
pub mod dsh_protocol;
pub mod permission_store;
pub mod provider_registry;
pub mod session_state;

pub use agistack_desktop_control::DesktopHardwareArbiter;
pub use ax_tree::{CuaAxBounds, CuaAxCoordinateSpace, CuaAxNode, CuaAxSource, CuaAxTree};
pub use catalog::*;
pub use client::{CuaCallContext, CuaClient, CuaClientBuilder};
pub use connector_contract::*;
pub use dispatch::{scope_dispatch_signal, CuaDispatchSignal};
pub use dsh_engine::{CuaOperationObserver, DshCuaEngine};
pub use dsh_protocol::{
    api_reference_markdown, cua_raw_tool_schema, dsh_catalog_entries, is_forbidden_app_target,
    method_is_mutating, validate_dsh_request, DshCuaError, DshCuaRequest, DshValidationPolicy,
    DEFAULT_MAX_CLICK_HOLD_MS, DSH_CUA_METHODS,
};
pub use error::CuaError;
pub use host::{validate_tool_input, CuaToolEffect, CuaToolHost};
pub use permission_store::{
    CuaAccessOutcome, CuaAppDescriptor, CuaConsentChoice, CuaPermissionStore,
};
pub use provider_registry::{
    current_platform_tag, CuaProvider, CuaProviderRegistry, HelperCuaProvider, MockCuaProvider,
};
pub use session_state::{CuaHeldInput, CuaSessionHandle, CuaSessionState};

/// Wire protocol version negotiated during the `ping` handshake. Must match the
/// helper's `ipcProtocolVersion`; bump both on any contract change.
pub const IPC_PROTOCOL_VERSION: &str = "AgiStackComputerUseIPC-3";
