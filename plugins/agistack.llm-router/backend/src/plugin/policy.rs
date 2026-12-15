use agistack_llm::ModelsDevCatalog;

pub const PRIORITY_PROVIDERS: &[&str] = &[
    "anthropic",
    "openai",
    "deepseek",
    "google",
    "openrouter",
    "moonshotai",
    "zhipuai",
    "alibaba",
    "minimax",
    "groq",
    "xai",
    "mistral",
    "togetherai",
    "fireworks-ai",
    "siliconflow",
    "cerebras",
    "deepinfra",
    "perplexity",
    "cohere",
    "volcengine",
];

/// Return whether outbound LLM provider / embedding HTTP adapters may connect to loopback
/// endpoints (`127.0.0.1`, `::1`, `localhost`) for local Ollama/vLLM/LM Studio inference.
///
/// Strictly `true` ONLY for `desktop` and `headless` profiles; fail-closed `false` for
/// `cloud`, `acp`, and any unrecognized profile.
pub fn llm_allow_loopback_for_profile(profile: &str) -> bool {
    matches!(
        profile.trim().to_ascii_lowercase().as_str(),
        "desktop" | "headless"
    )
}

pub fn ordered_catalog_provider_ids(catalog: &ModelsDevCatalog) -> Vec<String> {
    let mut out = Vec::with_capacity(catalog.providers.len());
    for &pid in PRIORITY_PROVIDERS {
        if catalog.providers.contains_key(pid) {
            out.push(pid.to_string());
        }
    }
    for pid in catalog.providers.keys() {
        if !PRIORITY_PROVIDERS.contains(&pid.as_str()) {
            out.push(pid.clone());
        }
    }
    out
}
