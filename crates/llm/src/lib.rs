//! `agistack-llm`: native multi-turn streaming LLM adapters implementing
//! `agistack_core::agent::loop_driver::SurfaceModelPort`.
//!
//! Supports OpenAI (Chat Completions + Responses), Anthropic Messages (with
//! ephemeral `cache_control` breakpoints), DeepSeek, Gemini, Ollama, and custom
//! OpenAI-compatible gateways with local multimodal image blob hydration.

pub mod wire;

#[cfg(not(target_arch = "wasm32"))]
pub mod anthropic;
#[cfg(not(target_arch = "wasm32"))]
pub mod broker;
#[cfg(not(target_arch = "wasm32"))]
pub mod config;
#[cfg(not(target_arch = "wasm32"))]
pub mod echo;
#[cfg(not(target_arch = "wasm32"))]
pub mod embeddings;
#[cfg(not(target_arch = "wasm32"))]
pub mod error;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod http_guard;
#[cfg(not(target_arch = "wasm32"))]
pub mod models_dev;
#[cfg(not(target_arch = "wasm32"))]
mod network;
#[cfg(not(target_arch = "wasm32"))]
pub mod openai;
#[cfg(not(target_arch = "wasm32"))]
pub mod openai_responses;
#[cfg(not(target_arch = "wasm32"))]
pub mod sse;
#[cfg(not(target_arch = "wasm32"))]
mod stream;

#[cfg(not(target_arch = "wasm32"))]
mod native;
#[cfg(not(target_arch = "wasm32"))]
pub use native::*;

#[cfg(not(target_arch = "wasm32"))]
pub mod policy;
#[cfg(not(target_arch = "wasm32"))]
pub mod realtime;
