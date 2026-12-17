//! Text embedding clients implementing `agistack_core::ports::EmbeddingPort`:
//! - `LocalHashEmbedder`: zero-dependency offline 128-dim L2-normalized token +
//!   character-trigram feature-hashing embedder for local-first vector recall.
//! - `HttpEmbeddingClient`: OpenAI-compatible `/embeddings` and Ollama
//!   `/api/embeddings` client (`nomic-embed-text`, `text-embedding-3-small`).

use std::sync::Arc;
use std::time::Duration;

use agistack_core::ports::{CoreError, CoreResult, EmbeddingPort};
use agistack_net_guard::{read_response_json_strict, NetGuardPolicy, ValidatedHttpClient};
use async_trait::async_trait;
use serde_json::{json, Value};

use crate::http_guard::{read_error_snippet, LLM_EMBEDDINGS_MAX_BYTES};

const DEFAULT_HASH_DIM: usize = 128;

/// Deterministic local-first embedder using signed FNV-1a hashing over
/// lowercase words and character trigrams, normalized to unit L2 length.
#[derive(Debug, Clone)]
pub struct LocalHashEmbedder {
    dim: usize,
}

impl Default for LocalHashEmbedder {
    fn default() -> Self {
        Self {
            dim: DEFAULT_HASH_DIM,
        }
    }
}

impl LocalHashEmbedder {
    pub fn new(dim: usize) -> Self {
        Self { dim: dim.max(16) }
    }

    pub fn embed_sync(&self, text: &str) -> Vec<f32> {
        let mut vec = vec![0.0f32; self.dim];
        let lower = text.to_lowercase();
        let mut has_feature = false;

        for token in lower.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if token.is_empty() {
                continue;
            }
            has_feature = true;
            accumulate_feature(&mut vec, token.as_bytes(), 2.0);

            let chars: Vec<char> = token.chars().collect();
            if chars.len() >= 3 {
                for window in chars.windows(3) {
                    let gram: String = window.iter().collect();
                    accumulate_feature(&mut vec, gram.as_bytes(), 1.0);
                }
            }
        }

        if !has_feature {
            return vec;
        }

        let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm > 0.0 {
            for v in &mut vec {
                *v /= norm;
            }
        }
        vec
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn accumulate_feature(vec: &mut [f32], bytes: &[u8], weight: f32) {
    let h = fnv1a_64(bytes);
    let idx = (h as usize) % vec.len();
    let sign = if (h >> 63) == 0 { 1.0 } else { -1.0 };
    vec[idx] += sign * weight;
}

#[async_trait]
impl EmbeddingPort for LocalHashEmbedder {
    async fn embed(&self, text: &str) -> CoreResult<Vec<f32>> {
        Ok(self.embed_sync(text))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingApiFlavor {
    /// OpenAI / vLLM / OpenRouter `/embeddings` (`{ "model", "input" }`).
    OpenAiCompatible,
    /// Native Ollama `/api/embeddings` (`{ "model", "prompt" }`).
    Ollama,
}

/// HTTP embedding client supporting local Ollama and OpenAI-compatible endpoints,
/// with optional offline fallback when an external endpoint is unreachable.
#[derive(Clone)]
pub struct HttpEmbeddingClient {
    endpoint_url: String,
    api_key: String,
    model: String,
    flavor: EmbeddingApiFlavor,
    allow_loopback: bool,
    fallback: Option<Arc<dyn EmbeddingPort>>,
}

impl HttpEmbeddingClient {
    pub fn openai_compatible(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> CoreResult<Self> {
        let base = base_url.into();
        let trimmed = base.trim_end_matches('/');
        let endpoint_url = if trimmed.ends_with("/embeddings") {
            trimmed.to_string()
        } else {
            format!("{trimmed}/embeddings")
        };
        Self::build(
            endpoint_url,
            api_key.into(),
            model.into(),
            EmbeddingApiFlavor::OpenAiCompatible,
        )
    }

    pub fn ollama(base_url: Option<&str>, model: impl Into<String>) -> CoreResult<Self> {
        let raw = base_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("http://127.0.0.1:11434");
        let root = raw.trim_end_matches('/').trim_end_matches("/v1");
        let endpoint_url = format!("{root}/api/embeddings");
        Self::build(
            endpoint_url,
            String::new(),
            model.into(),
            EmbeddingApiFlavor::Ollama,
        )
    }

    fn build(
        endpoint_url: String,
        api_key: String,
        model: String,
        flavor: EmbeddingApiFlavor,
    ) -> CoreResult<Self> {
        Ok(Self {
            endpoint_url,
            api_key,
            model,
            flavor,
            allow_loopback: false,
            fallback: None,
        })
    }

    pub fn with_allow_loopback(mut self, allow: bool) -> Self {
        self.allow_loopback = allow;
        self
    }

    pub fn with_fallback(mut self, fallback: Arc<dyn EmbeddingPort>) -> Self {
        self.fallback = Some(fallback);
        self
    }

    async fn embed_remote(&self, text: &str) -> CoreResult<Vec<f32>> {
        let body = match self.flavor {
            EmbeddingApiFlavor::OpenAiCompatible => json!({
                "model": self.model,
                "input": text,
            }),
            EmbeddingApiFlavor::Ollama => json!({
                "model": self.model,
                "prompt": text,
            }),
        };

        let mut policy = NetGuardPolicy::global();
        if self.allow_loopback {
            policy.allow_loopback = true;
        }
        let policy = policy
            .with_connect_timeout(Duration::from_secs(5))
            .with_timeout(Duration::from_secs(20))
            .with_max_response_bytes(LLM_EMBEDDINGS_MAX_BYTES);
        let (http, parsed) = ValidatedHttpClient::new(policy)
            .prepare_url(&self.endpoint_url)
            .await
            .map_err(|e| CoreError::Llm(e.to_string()))?;

        let mut req = http.post(parsed).json(&body);
        if !self.api_key.trim().is_empty() {
            req = req.bearer_auth(&self.api_key);
        }

        let resp = req
            .send()
            .await
            .map_err(|_| CoreError::Llm("TRANSPORT_FAILED: embedding request failed".into()))?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_body = read_error_snippet(resp).await;
            return Err(crate::error::classify_http_error(
                status.as_u16(),
                &err_body,
            ));
        }

        let payload: Value = read_response_json_strict(resp, LLM_EMBEDDINGS_MAX_BYTES)
            .await
            .map_err(|e| CoreError::Llm(format!("invalid embedding JSON: {e}")))?;

        let arr = match self.flavor {
            EmbeddingApiFlavor::OpenAiCompatible => payload
                .get("data")
                .and_then(Value::as_array)
                .and_then(|rows| rows.first())
                .and_then(|row| row.get("embedding"))
                .and_then(Value::as_array),
            EmbeddingApiFlavor::Ollama => payload.get("embedding").and_then(Value::as_array),
        }
        .ok_or_else(|| CoreError::Llm("embedding response missing vector array".into()))?;

        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            out.push(v.as_f64().unwrap_or(0.0) as f32);
        }
        if out.is_empty() {
            return Err(CoreError::Llm(
                "embedding response returned empty vector".into(),
            ));
        }
        Ok(out)
    }
}

#[async_trait]
impl EmbeddingPort for HttpEmbeddingClient {
    async fn embed(&self, text: &str) -> CoreResult<Vec<f32>> {
        match self.embed_remote(text).await {
            Ok(vec) => Ok(vec),
            Err(err) => {
                if let Some(fb) = &self.fallback {
                    tracing::warn!(error = %err, "remote embedding failed; using local fallback embedder");
                    fb.embed(text).await
                } else {
                    Err(err)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cosine(a: &[f32], b: &[f32]) -> f32 {
        a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
    }

    #[tokio::test]
    async fn local_hash_embedder_ranks_semantically_overlapping_text_higher() {
        let emb = LocalHashEmbedder::default();
        let q = emb.embed("rust sqlite vector cosine search").await.unwrap();
        let close = emb
            .embed("SQLite vector index cosine similarity search in Rust")
            .await
            .unwrap();
        let far = emb
            .embed("chocolate cake baking oven recipe sugar")
            .await
            .unwrap();

        assert_eq!(q.len(), 128);
        assert!(
            cosine(&q, &close) > cosine(&q, &far) + 0.25,
            "expected overlapping text to score far higher"
        );
    }

    #[tokio::test]
    async fn http_embedding_client_blocks_loopback_and_metadata_under_strict_policy() {
        agistack_net_guard::with_global_policy_async(
            agistack_net_guard::GlobalNetworkPolicyConfig::strict(),
            || async {
                for bad in ["http://127.0.0.1:11434/v1", "http://169.254.169.254/v1"] {
                    let client =
                        HttpEmbeddingClient::openai_compatible(bad, "", "text-embedding-3-small")
                            .unwrap();
                    let err = client.embed("hello").await.unwrap_err().to_string();
                    assert!(
                        err.contains("SSRF_DENIED"),
                        "expected SSRF_DENIED for {bad}, got {err}"
                    );
                }
            },
        )
        .await;
    }
}
