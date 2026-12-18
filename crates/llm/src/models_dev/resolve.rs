//! Protocol classification, endpoint resolution, and API-key-only `LlmProviderConfig` builder.

use crate::config::{LlmProviderConfig, ProviderKind, DEFAULT_STREAM_IDLE_TIMEOUT_SECS};

use super::{ModelsDevModel, ModelsDevProvider};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProviderEndpoint {
    pub kind: ProviderKind,
    pub base_url: String,
    pub extra_headers: Vec<(String, String)>,
    pub protocol_label: &'static str,
    pub needs_api_key: bool,
    pub unresolved_placeholders: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedModelConfig {
    pub provider_id: String,
    pub provider_name: String,
    pub model_id: String,
    pub model_name: String,
    pub config: LlmProviderConfig,
    pub model_meta: Option<ModelsDevModel>,
}

impl ModelsDevProvider {
    pub fn display_name(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.id
        } else {
            &self.name
        }
    }

    /// Deterministically pick the best active chat/tool model for this provider
    /// when the user only configures an API key without manually typing a model ID.
    pub fn default_model_id(&self) -> Option<String> {
        if self.models.is_empty() {
            return None;
        }
        let mut candidates: Vec<(&String, &ModelsDevModel)> = self.models.iter().collect();
        candidates
            .sort_by(|(id_a, a), (id_b, b)| model_rank_key(id_b, b).cmp(&model_rank_key(id_a, a)));
        candidates.first().map(|(id, _)| (*id).clone())
    }

    /// Resolve the concrete wire protocol (`ProviderKind`) and HTTP endpoint URL
    /// for this provider (and optional model override).
    pub fn resolve_endpoint(
        &self,
        model: Option<&ModelsDevModel>,
        base_url_override: Option<&str>,
    ) -> Result<ResolvedProviderEndpoint, String> {
        let effective_npm = model
            .and_then(|m| m.provider.as_ref())
            .and_then(|p| p.npm.as_deref())
            .or(self.npm.as_deref())
            .unwrap_or("")
            .trim();

        let raw_override = base_url_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let catalog_api = model
            .and_then(|m| m.provider.as_ref())
            .and_then(|p| p.api.as_deref())
            .or(self.api.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let extra_headers = model
            .and_then(|m| m.provider.as_ref())
            .and_then(|p| p.headers.as_ref())
            .map(|h| h.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();

        let (mut kind, default_url, mut protocol_label, needs_api_key) =
            classify_provider_protocol(&self.id, effective_npm, catalog_api.as_deref());
        let shape = model
            .and_then(|m| m.provider.as_ref())
            .and_then(|p| p.shape.as_deref());
        if shape == Some("responses")
            && matches!(kind, ProviderKind::OpenAi | ProviderKind::OpenAiCompatible)
        {
            kind = ProviderKind::OpenAiResponses;
            protocol_label = "openai_responses";
        }

        let chosen_raw = raw_override
            .or(catalog_api)
            .or_else(|| default_url.map(str::to_string));

        let Some(raw_url) = chosen_raw else {
            return Err(format!(
                "provider '{}' ({}) requires a custom base_url or cloud SDK credentials",
                self.id,
                if effective_npm.is_empty() {
                    "unknown sdk"
                } else {
                    effective_npm
                }
            ));
        };

        let (expanded_url, unresolved_placeholders) = expand_url_placeholders(&raw_url);
        let normalized_url = normalize_provider_url(&self.id, kind, &expanded_url);

        Ok(ResolvedProviderEndpoint {
            kind,
            base_url: normalized_url,
            extra_headers,
            protocol_label,
            needs_api_key,
            unresolved_placeholders,
        })
    }

    pub fn is_runtime_supported(&self) -> bool {
        self.resolve_endpoint(None, None).is_ok()
    }

    pub fn needs_base_url(&self) -> bool {
        match self.resolve_endpoint(None, None) {
            Ok(ep) => !ep.unresolved_placeholders.is_empty(),
            Err(_) => true,
        }
    }

    /// Build a concrete `LlmProviderConfig` from this provider's models.dev metadata
    /// using only an API key (plus optional model/base_url overrides).
    pub fn build_provider_config(
        &self,
        api_key: impl Into<String>,
        model_override: Option<&str>,
        base_url_override: Option<&str>,
    ) -> Result<ResolvedModelConfig, String> {
        let model_id = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| self.default_model_id())
            .ok_or_else(|| format!("provider '{}' has no models in catalog", self.id))?;

        let model_meta = self.models.get(&model_id).cloned();
        let endpoint = self.resolve_endpoint(model_meta.as_ref(), base_url_override)?;
        if !endpoint.unresolved_placeholders.is_empty() {
            return Err(format!(
                "provider '{}' endpoint '{}' requires env vars [{}] or custom base_url",
                self.id,
                endpoint.base_url,
                endpoint.unresolved_placeholders.join(", ")
            ));
        }

        let api_key = api_key.into();
        if endpoint.needs_api_key && api_key.trim().is_empty() {
            let hint = self
                .env
                .first()
                .cloned()
                .unwrap_or_else(|| format!("{}_API_KEY", self.id.to_ascii_uppercase()));
            return Err(format!(
                "missing API key for provider '{}' (expected {hint})",
                self.id
            ));
        }

        let default_max_tokens = model_meta
            .as_ref()
            .map(ModelsDevModel::output_limit)
            .filter(|&n| n > 0)
            .map(|n| n.clamp(1024, 16_384) as u32)
            .or(Some(8192));

        let mut cfg = LlmProviderConfig {
            kind: endpoint.kind,
            base_url: endpoint.base_url,
            api_key,
            default_model: model_id.clone(),
            default_temperature: None,
            default_max_tokens,
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: endpoint.extra_headers,
            allow_loopback: false,
            network: None,
            policy: None,
        };
        if let Some(m) = &model_meta {
            if m.temperature == Some(false) {
                cfg.default_temperature = None;
            }
        }

        let model_name = model_meta
            .as_ref()
            .map(|m| m.display_name().to_string())
            .unwrap_or_else(|| model_id.clone());

        Ok(ResolvedModelConfig {
            provider_id: self.id.clone(),
            provider_name: self.display_name().to_string(),
            model_id,
            model_name,
            config: cfg,
            model_meta,
        })
    }
}

fn model_rank_key<'a>(
    id: &'a str,
    model: &'a ModelsDevModel,
) -> (u8, u8, u8, &'a str, u64, &'a str) {
    let eligible = u8::from(model.is_chat_eligible());
    let tool_capable = u8::from(model.tool_call);
    let stable = u8::from(model.status.is_none());
    let recency = model
        .last_updated
        .as_deref()
        .or(model.release_date.as_deref())
        .unwrap_or("");
    let context = model.context_limit();
    (eligible, tool_capable, stable, recency, context, id)
}

fn classify_provider_protocol(
    provider_id: &str,
    npm: &str,
    catalog_api: Option<&str>,
) -> (ProviderKind, Option<&'static str>, &'static str, bool) {
    match npm {
        "@ai-sdk/anthropic" => (
            ProviderKind::Anthropic,
            Some("https://api.anthropic.com"),
            "anthropic",
            true,
        ),
        "@ai-sdk/openai" => (
            ProviderKind::OpenAi,
            Some("https://api.openai.com/v1"),
            "openai",
            true,
        ),
        "@ai-sdk/openai-responses" => (
            ProviderKind::OpenAiResponses,
            Some("https://api.openai.com/v1"),
            "openai_responses",
            true,
        ),
        "@ai-sdk/google" => (
            ProviderKind::Gemini,
            Some("https://generativelanguage.googleapis.com/v1beta/openai"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/deepseek" => (
            ProviderKind::DeepSeek,
            Some("https://api.deepseek.com/v1"),
            "openai_compatible",
            true,
        ),
        "@openrouter/ai-sdk-provider" => (
            ProviderKind::OpenAiCompatible,
            Some("https://openrouter.ai/api/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/groq" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.groq.com/openai/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/xai" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.x.ai/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/mistral" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.mistral.ai/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/togetherai" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.together.ai/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/cerebras" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.cerebras.ai/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/deepinfra" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.deepinfra.com/v1/openai"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/perplexity" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.perplexity.ai"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/cohere" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.cohere.ai/compatibility/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/fireworks" => (
            ProviderKind::OpenAiCompatible,
            Some("https://api.fireworks.ai/inference/v1"),
            "openai_compatible",
            true,
        ),
        "@ai-sdk/openai-compatible" => {
            let needs_key = !matches!(provider_id, "lmstudio" | "ollama");
            let kind = if provider_id == "deepseek" {
                ProviderKind::DeepSeek
            } else {
                ProviderKind::OpenAiCompatible
            };
            (kind, None, "openai_compatible", needs_key)
        }
        _ => match provider_id {
            "anthropic" => (
                ProviderKind::Anthropic,
                Some("https://api.anthropic.com"),
                "anthropic",
                true,
            ),
            "openai" => (
                ProviderKind::OpenAi,
                Some("https://api.openai.com/v1"),
                "openai",
                true,
            ),
            "openai_responses" | "openai-responses" => (
                ProviderKind::OpenAiResponses,
                Some("https://api.openai.com/v1"),
                "openai_responses",
                true,
            ),
            "google" | "gemini" => (
                ProviderKind::Gemini,
                Some("https://generativelanguage.googleapis.com/v1beta/openai"),
                "openai_compatible",
                true,
            ),
            "deepseek" => (
                ProviderKind::DeepSeek,
                Some("https://api.deepseek.com/v1"),
                "openai_compatible",
                true,
            ),
            _ if catalog_api.is_some() => (
                ProviderKind::OpenAiCompatible,
                None,
                "openai_compatible",
                true,
            ),
            _ => (ProviderKind::OpenAiCompatible, None, "unsupported", true),
        },
    }
}

fn normalize_provider_url(provider_id: &str, kind: ProviderKind, raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if provider_id == "deepseek" && trimmed == "https://api.deepseek.com" {
        return "https://api.deepseek.com/v1".to_string();
    }
    if kind == ProviderKind::Anthropic {
        return trimmed.to_string();
    }
    trimmed.to_string()
}

fn expand_url_placeholders(raw: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(raw.len());
    let mut unresolved = Vec::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            let var_name = after[..end].trim();
            if let Ok(val) = std::env::var(var_name) {
                if !val.trim().is_empty() {
                    out.push_str(val.trim());
                } else {
                    unresolved.push(var_name.to_string());
                    out.push_str(&rest[start..start + 2 + end + 1]);
                }
            } else {
                unresolved.push(var_name.to_string());
                out.push_str(&rest[start..start + 2 + end + 1]);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    (out, unresolved)
}
