//! Local embedding adapter selected by the operator at boot.
use agistack_core::ports::EmbeddingPort;
use agistack_llm::{HttpEmbeddingClient, LocalHashEmbedder};
use std::sync::Arc;

/// Construct the local-first `EmbeddingPort`: uses Ollama/OpenAI HTTP embeddings
/// when `AGISTACK_EMBED_URL` or `OLLAMA_EMBED_MODEL` is configured (falling back
/// seamlessly to `LocalHashEmbedder`), or pure offline `LocalHashEmbedder` by default.
pub fn build_local_embedder(allow_loopback: bool) -> Arc<dyn EmbeddingPort> {
    let local: Arc<dyn EmbeddingPort> = Arc::new(LocalHashEmbedder::default());
    if let Ok(model) = std::env::var("OLLAMA_EMBED_MODEL") {
        if !model.trim().is_empty() {
            let base = std::env::var("OLLAMA_BASE_URL").ok();
            if let Ok(client) = HttpEmbeddingClient::ollama(base.as_deref(), model) {
                return Arc::new(
                    client
                        .with_allow_loopback(allow_loopback)
                        .with_fallback(local),
                );
            }
        }
    }
    if let Ok(url) = std::env::var("AGISTACK_EMBED_URL") {
        if !url.trim().is_empty() {
            let key = std::env::var("AGISTACK_EMBED_API_KEY")
                .or_else(|_| std::env::var("OPENAI_API_KEY"))
                .unwrap_or_default();
            let model = std::env::var("AGISTACK_EMBED_MODEL")
                .unwrap_or_else(|_| "text-embedding-3-small".into());
            if let Ok(client) = HttpEmbeddingClient::openai_compatible(url, key, model) {
                return Arc::new(
                    client
                        .with_allow_loopback(allow_loopback)
                        .with_fallback(local),
                );
            }
        }
    }
    local
}
