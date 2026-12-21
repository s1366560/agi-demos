//! Provider configuration, local/custom endpoint builders, and local
//! multimodal image blob resolver contract (zero S3/MinIO dependency).

use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const DEFAULT_STREAM_IDLE_TIMEOUT_SECS: u64 = 300;
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_OLLAMA_BASE_URL: &str = "http://127.0.0.1:11434/v1";

pub use crate::wire::ImageBlobResolver;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenAi,
    OpenAiResponses,
    Anthropic,
    DeepSeek,
    Gemini,
    Ollama,
    OpenAiCompatible,
}

impl std::str::FromStr for ProviderKind {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" => Ok(Self::OpenAi),
            "openai_responses" | "openai-responses" => Ok(Self::OpenAiResponses),
            "anthropic" => Ok(Self::Anthropic),
            "deepseek" => Ok(Self::DeepSeek),
            "gemini" | "google" => Ok(Self::Gemini),
            "ollama" => Ok(Self::Ollama),
            "openai_compatible" | "openai-compatible" => Ok(Self::OpenAiCompatible),
            other => Err(format!("unsupported provider kind '{other}'")),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmProviderConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: String,
    pub default_model: String,
    #[serde(default)]
    pub default_temperature: Option<f32>,
    #[serde(default)]
    pub default_max_tokens: Option<u32>,
    #[serde(default = "default_idle_timeout_secs")]
    pub stream_idle_timeout_secs: u64,
    #[serde(default)]
    pub extra_headers: Vec<(String, String)>,
    #[serde(default)]
    pub allow_loopback: bool,
    #[serde(skip)]
    pub(crate) network: Option<crate::network::NetworkBinding>,
    #[serde(skip)]
    pub(crate) policy: Option<std::sync::Arc<dyn crate::policy::ModelPolicy>>,
}

fn default_idle_timeout_secs() -> u64 {
    DEFAULT_STREAM_IDLE_TIMEOUT_SECS
}

impl LlmProviderConfig {
    /// Bind only the protocol and normalized inference endpoint. Multi-use
    /// credentials and custom headers never enter the operation log or digest.
    pub(crate) fn endpoint_binding(&self, endpoint: &str) -> Option<String> {
        let url = agistack_net_guard::url::Url::parse(endpoint).ok()?;
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let identity = serde_json::json!([
            "model-endpoint.v1",
            self.kind,
            url.as_str(),
            self.default_model
        ]);
        agistack_core::ports::permission_input_digest(&identity.to_string()).ok()
    }

    pub fn openai(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: ProviderKind::OpenAi,
            base_url: "https://api.openai.com/v1".into(),
            api_key: api_key.into(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    pub fn openai_responses(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: ProviderKind::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            api_key: api_key.into(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    pub fn anthropic(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: ProviderKind::Anthropic,
            base_url: "https://api.anthropic.com".into(),
            api_key: api_key.into(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    pub fn deepseek(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: ProviderKind::DeepSeek,
            base_url: "https://api.deepseek.com/v1".into(),
            api_key: api_key.into(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    pub fn gemini(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            kind: ProviderKind::Gemini,
            base_url: "https://generativelanguage.googleapis.com/v1beta/openai".into(),
            api_key: api_key.into(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    /// Local Ollama OpenAI-compatible endpoint (defaults to `http://127.0.0.1:11434/v1`).
    pub fn ollama(base_url: Option<&str>, model: impl Into<String>) -> Self {
        let resolved_url = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_OLLAMA_BASE_URL)
            .to_string();
        Self {
            kind: ProviderKind::Ollama,
            base_url: resolved_url,
            api_key: String::new(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    /// Any custom OpenAI-compatible gateway (LM Studio, vLLM, OpenRouter, LiteLLM proxy, etc.).
    pub fn openai_compatible(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            kind: ProviderKind::OpenAiCompatible,
            base_url: base_url.into(),
            api_key: api_key.into(),
            default_model: model.into(),
            default_temperature: None,
            default_max_tokens: Some(8192),
            stream_idle_timeout_secs: DEFAULT_STREAM_IDLE_TIMEOUT_SECS,
            extra_headers: Vec::new(),
            allow_loopback: false,
            network: None,
            policy: None,
        }
    }

    pub fn with_base_url(mut self, base_url: Option<&str>) -> Self {
        if let Some(url) = base_url.map(str::trim).filter(|s| !s.is_empty()) {
            self.base_url = url.to_string();
        }
        self
    }

    pub fn with_allow_loopback(mut self, allow: bool) -> Self {
        self.allow_loopback = allow;
        self
    }

    pub fn idle_timeout(&self) -> Duration {
        Duration::from_secs(self.stream_idle_timeout_secs.max(1))
    }
}
