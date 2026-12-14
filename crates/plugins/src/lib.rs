//! `agistack-plugins`: Zero-Privilege Host Plugin Lifecycle, Schema v2, Market Hub,
//! QuickJS-NG WASM runtime, UI assembly metadata, FIFO TaskQueue, and Diagnostics.

pub mod archive;
pub mod builtin_catalog;
pub mod compat;
mod config_commit;
pub mod diagnostics;
pub mod fiber_bridge;
pub mod host_plugin_events;
pub mod log_store;
pub mod manager;
mod manager_bootstrap;
mod manager_config;
mod manager_install;
mod manager_ops;
mod manager_ui;
pub mod manifest;
pub mod market;
pub mod market_download;
pub mod market_parsers;
pub mod task_queue;
pub mod tools;
pub mod wasm_host;

pub use archive::extract_archive_safe;
pub use builtin_catalog::{find_curated_plugin, official_curated_plugins, CuratedPluginEntry};
pub use diagnostics::{IndexHealthCheck, PluginDiagnosticsReport};
pub use fiber_bridge::{
    InstalledPluginView, PluginConfigUpdateResult, PluginFactory, PluginInspectResult,
    PluginInstallRequest, PluginPermissionsUpdateResult, PluginToggleResult, UiAssemblyCommand,
    UiAssemblySettingsSection, UiAssemblySlot, UiAssemblySnapshot, UiAssemblyView,
};
pub use host_plugin_events::{
    TOPIC_HOST_PLUGINS_MANAGE, TOPIC_HOST_PLUGINS_MARKET, TOPIC_HOST_PLUGINS_RUNTIME_INSPECT,
};
pub use log_store::{
    InstalledVersionRecord, InstalledVersionsLedger, PendingRestartItem, PluginLogEntry,
    PluginLogQuery, PluginLogStore,
};
pub use manager::PluginManager;
pub use manager_bootstrap::PluginBootstrapOptions;
pub use manager_ui::{PluginAssetResponse, PERM_UI_CLIENT_MODULE};
pub use manifest::{
    current_host_platform, load_package_manifest, parse_manifest_value, read_package_asset,
    semver_matches_range, verify_package_entries, CompatibilityExemption, CompatibilityReport,
    CompatibilityState, CompatibilityStore, ProfilePatchFile, SemVer, AGISTACK_PLUGIN_API_VERSION,
};
pub use market::{
    parse_dsh_hub_catalog, parse_dsh_v1_index, read_package_readme, MarketIndexConfig,
    MarketIndexKind, MarketPluginSummary, MarketSearchQuery, MarketSearchResponse,
    MarketVersionEntry, PluginMarketService,
};
pub use market_download::{download_remote_archive, ResolvedRemotePackage};
pub use task_queue::{
    PluginTaskKind, PluginTaskQueue, PluginTaskSnapshot, PluginTaskStatus, TaskCompletion,
    TaskContext,
};
#[cfg(test)]
pub use tools::PluginToolsHost;
pub use tools::{
    PluginToolsFactory, PluginToolsPlugin, PLUGIN_MANAGER_TOOL, PLUGIN_MARKET_TOOL,
    RUNTIME_INSPECT_TOOL,
};
pub use wasm_host::WasmPluginToolHost;
