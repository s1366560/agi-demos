//! Strictly typed wire contracts for the zero-privilege `agistack.llm-router`
//! plugin (`models.dev` catalog metadata, provider/model discovery, and
//! API-key-only model configuration), exported via `ts-rs`.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[cfg(feature = "in-host")]
mod model_handle;
#[cfg(feature = "in-host")]
pub use model_handle::BoundModelHandle;
#[cfg(all(feature = "in-host", not(target_arch = "wasm32")))]
pub use model_handle::BoundRealtimeBrokerHandle;

/// Event bus topic published whenever the optional Realtime multimodal model
/// slot is configured, rebound, or cleared.
pub const TOPIC_LLM_REALTIME_REBOUND: &str = "llm.realtime.rebound";

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevCatalogStatusDto {
    /// `"live" | "cache" | "builtin"`
    pub source: String,
    pub base_url: String,
    #[ts(type = "number | null")]
    pub synced_at_ms: Option<i64>,
    pub provider_count: usize,
    pub model_count: usize,
    pub canonical_model_count: usize,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevProviderSummaryDto {
    pub id: String,
    pub name: String,
    pub logo_url: String,
    pub doc: Option<String>,
    pub api: Option<String>,
    pub npm: Option<String>,
    pub env: Vec<String>,
    /// `"anthropic" | "openai" | "openai_compatible" | "unsupported"`
    pub protocol: String,
    pub supported: bool,
    pub needs_api_key: bool,
    pub needs_base_url: bool,
    pub model_count: usize,
    pub default_model_id: Option<String>,
    pub configured: bool,
    /// `"vault" | "env" | "none"`
    pub key_source: String,
    pub env_var_matched: Option<String>,
    pub active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevModelDto {
    pub id: String,
    pub provider_id: String,
    pub name: String,
    pub description: Option<String>,
    pub family: Option<String>,
    pub canonical_model_id: Option<String>,
    pub lab: Option<String>,
    pub lab_logo_url: Option<String>,
    pub model_type: Option<String>,
    pub status: Option<String>,
    pub attachment: bool,
    pub reasoning: bool,
    pub tool_call: bool,
    pub structured_output: Option<bool>,
    pub temperature: Option<bool>,
    pub open_weights: bool,
    pub knowledge: Option<String>,
    pub release_date: Option<String>,
    pub last_updated: Option<String>,
    #[ts(type = "number")]
    pub context_limit: u64,
    #[ts(type = "number | null")]
    pub input_limit: Option<u64>,
    #[ts(type = "number")]
    pub output_limit: u64,
    pub input_modalities: Vec<String>,
    pub output_modalities: Vec<String>,
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    pub cost_cache_read: Option<f64>,
    pub cost_cache_write: Option<f64>,
    pub cost_reasoning: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevCatalogResponseDto {
    pub status: ModelsDevCatalogStatusDto,
    pub active_provider: String,
    pub active_model: String,
    pub active_base_url: String,
    pub llm_intelligence: bool,
    pub providers: Vec<ModelsDevProviderSummaryDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevProviderDetailDto {
    pub provider: ModelsDevProviderSummaryDto,
    pub models: Vec<ModelsDevModelDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevModelProviderOfferingDto {
    pub provider_id: String,
    pub provider_name: String,
    pub provider_logo_url: String,
    pub model_id: String,
    pub configured: bool,
    pub supported: bool,
    pub cost_input: Option<f64>,
    pub cost_output: Option<f64>,
    #[ts(type = "number")]
    pub context_limit: u64,
    #[ts(type = "number")]
    pub output_limit: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ModelsDevCanonicalModelDto {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub lab: Option<String>,
    pub lab_logo_url: Option<String>,
    pub family: Option<String>,
    pub reasoning: bool,
    pub tool_call: bool,
    pub attachment: bool,
    pub open_weights: bool,
    #[ts(type = "number")]
    pub context_limit: u64,
    #[ts(type = "number")]
    pub output_limit: u64,
    pub providers: Vec<ModelsDevModelProviderOfferingDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ConfigureLlmProviderRequest {
    pub provider_id: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default = "default_true")]
    pub activate: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ConfigureLlmProviderResponse {
    pub ok: bool,
    pub provider_id: String,
    pub provider_name: String,
    pub model_id: String,
    pub model_name: String,
    pub base_url: String,
    pub llm_intelligence: bool,
    pub key_saved: bool,
    /// `"vault" | "env" | "none"`
    pub key_source: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct LlmRouterStatusDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub can_configure: Option<bool>,
    pub provider: String,
    pub provider_name: String,
    pub logo_url: Option<String>,
    pub model: String,
    pub model_name: String,
    pub base_url: String,
    pub llm_intelligence: bool,
    #[ts(type = "number")]
    pub context_limit: u64,
    #[ts(type = "number")]
    pub output_limit: u64,
    pub supports_vision: bool,
    pub supports_tools: bool,
    pub supports_reasoning: bool,
    pub configured_providers: Vec<String>,
    // Providers with removable credentials, including inactive custom endpoints.
    // Only visible with configuration access. Does not imply model availability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub vault_providers: Option<Vec<String>>,
    pub catalog_source: String,
    #[ts(type = "number | null")]
    pub catalog_synced_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct TestLlmRequest {
    pub provider: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct TestLlmResponse {
    pub ok: bool,
    // Only a live, nonempty model list verifies the remote list endpoint.
    #[serde(default)]
    #[ts(optional)]
    pub connection_verified: Option<bool>,
    pub provider: String,
    pub model: String,
    #[ts(type = "number")]
    pub latency_ms: u64,
    pub message: String,
    pub available_models: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct RealtimeProviderStatusDto {
    /// Canonical provider ID (`"google"` or `"openai"`).
    pub id: String,
    /// Human-readable realtime provider display name.
    pub name: String,
    /// Recommended default realtime model ID for this provider.
    pub default_model: String,
    /// Canonical default WebSocket endpoint (`wss://...`).
    pub default_base_url: String,
    /// Whether a provider API key is currently stored in the encrypted vault.
    pub key_available: bool,
    /// `"vault" | "none"` (never contains the secret itself).
    pub key_source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct RealtimeModelStatusDto {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub can_configure: Option<bool>,
    /// Whether an optional Realtime model configuration is persisted in KV.
    pub configured: bool,
    /// Whether a live `BoundRealtimeBrokerHandle` is currently bound in `HostKernel`.
    pub bound: bool,
    /// Canonical provider ID (`"google"` or `"openai"`) when configured.
    pub provider: Option<String>,
    /// Active or persisted realtime model ID when configured.
    pub model: Option<String>,
    /// Optional custom `wss://` base URL override (never contains credentials).
    pub base_url: Option<String>,
    /// Effective WebSocket endpoint (custom override or provider default) when configured.
    pub effective_base_url: Option<String>,
    /// Whether a saved vault API key is available for the configured provider.
    pub key_available: bool,
    /// `"vault" | "none"` (never contains the secret itself).
    pub key_source: String,
    /// Optional sanitized status message (for example when a saved vault key is missing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub status_message: Option<String>,
    /// Supported realtime multimodal providers and their current vault key availability.
    pub providers: Vec<RealtimeProviderStatusDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export, export_to = "../src/generated/")]
pub struct ConfigureRealtimeModelRequest {
    /// Realtime provider ID (`"gemini"`, `"google"`, or `"openai"`).
    /// Omit or set `clear: true` to unbind and clear the optional Realtime slot.
    #[serde(default)]
    pub provider: Option<String>,
    /// Optional model override (defaults to the provider's recommended realtime model).
    #[serde(default)]
    pub model: Option<String>,
    /// Optional custom `wss://` endpoint override (validated against `NetGuardPolicy`).
    #[serde(default)]
    pub base_url: Option<String>,
    /// Explicitly clear and unbind the optional Realtime model slot.
    #[serde(default)]
    pub clear: bool,
}
