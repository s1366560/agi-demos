//! Native model router. The host injects the catalog and image resolver.
mod binding;
pub mod bootstrap;
mod bot_ports;
mod llm_and_tools;
mod llm_catalog_config_routes;
mod llm_catalog_dto;
mod llm_catalog_routes;
pub mod llm_secrets;
mod policy;
pub mod realtime;
pub use llm_and_tools::{LlmRouterFactory, LlmRouterPlugin, LLM_PLUGIN_ID};
pub use policy::{
    llm_allow_loopback_for_profile, ordered_catalog_provider_ids, PRIORITY_PROVIDERS,
};
pub type ModelSelection = (
    String,
    String,
    std::sync::Arc<dyn agistack_core::agent::loop_driver::SurfaceModelPort>,
    bool,
);
