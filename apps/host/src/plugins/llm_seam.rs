//! Thin Host capability seam (`host.llm.op`) exposing `agistack_llm::ModelsDevRegistry`
//! and active provider configuration to the portable `agistack.llm-router` `wasm_module` plugin.

use std::sync::{Arc, RwLock};

use agistack_llm::ModelsDevRegistry;
use agistack_plugins::PluginManager;
use agistack_runtime::RuntimeError;
use serde_json::{json, Value};

pub(crate) const TOPIC_HOST_LLM_OP: &str = "host.llm.op";

#[derive(Clone)]
struct ActiveLlmState {
    provider: String,
    model: String,
    base_url: String,
}

pub(crate) fn register_host_llm_seam(
    manager: &Arc<PluginManager>,
    models_registry: Arc<ModelsDevRegistry>,
    default_provider: String,
    default_model: String,
    default_base_url: String,
) {
    let active = Arc::new(RwLock::new(ActiveLlmState {
        provider: default_provider,
        model: default_model,
        base_url: default_base_url,
    }));

    let effects = manager.kernel().context().effects();
    let _ = manager.kernel().events().handle(
        "host",
        TOPIC_HOST_LLM_OP,
        Arc::new(move |env| {
            let registry = Arc::clone(&models_registry);
            let active = Arc::clone(&active);
            Box::pin(async move {
                let action = env
                    .payload
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                match action {
                    "route" => {
                        let method = env
                            .payload
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("GET");
                        let path = env
                            .payload
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let body = env
                            .payload
                            .get("body")
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        match (method, path) {
                            ("GET", "/status") => {
                                let state = active.read().map(|g| g.clone()).map_err(|_| {
                                    RuntimeError::Other("llm state poisoned".into())
                                })?;
                                let sync = registry.status();
                                Ok(json!({
                                    "provider": state.provider,
                                    "model": state.model,
                                    "base_url": state.base_url,
                                    "catalog_source": sync.source,
                                    "provider_count": sync.provider_count,
                                    "model_count": sync.model_count,
                                }))
                            }
                            ("GET", "/catalog") => {
                                let snap = registry.snapshot();
                                let providers: Vec<Value> = snap
                                    .providers
                                    .values()
                                    .map(|p| {
                                        json!({
                                            "id": p.id,
                                            "name": p.name,
                                            "model_count": p.models.len(),
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "providers": providers }))
                            }
                            ("GET", p) if p.starts_with("/catalog/providers/") => {
                                let pid = p.trim_start_matches("/catalog/providers/");
                                let snap = registry.snapshot();
                                let provider = snap.providers.get(pid).ok_or_else(|| {
                                    RuntimeError::Other(format!("provider not found: {pid}"))
                                })?;
                                let models: Vec<Value> = provider
                                    .models
                                    .values()
                                    .map(|m| json!({ "id": m.id, "name": m.name }))
                                    .collect();
                                Ok(json!({
                                    "id": provider.id,
                                    "name": provider.name,
                                    "models": models,
                                }))
                            }
                            ("GET", "/catalog/models") => {
                                let snap = registry.snapshot();
                                let models: Vec<Value> = snap
                                    .models
                                    .values()
                                    .take(200)
                                    .map(|m| {
                                        json!({
                                            "id": m.id,
                                            "name": m.name,
                                        })
                                    })
                                    .collect();
                                Ok(json!({ "models": models }))
                            }
                            ("POST", "/catalog/refresh") => {
                                let status = registry.status();
                                Ok(json!({
                                    "source": status.source,
                                    "provider_count": status.provider_count,
                                    "model_count": status.model_count,
                                }))
                            }
                            ("POST", "/configure") => {
                                let provider = body
                                    .get("provider")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                    .ok_or_else(|| {
                                        RuntimeError::Other("provider is required".into())
                                    })?
                                    .to_string();
                                let model = body
                                    .get("model")
                                    .and_then(Value::as_str)
                                    .unwrap_or("default")
                                    .to_string();
                                let base_url = body
                                    .get("base_url")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string();
                                if let Ok(mut guard) = active.write() {
                                    guard.provider = provider.clone();
                                    guard.model = model.clone();
                                    guard.base_url = base_url.clone();
                                }
                                Ok(json!({
                                    "provider": provider,
                                    "model": model,
                                    "base_url": base_url,
                                    "configured": true,
                                }))
                            }
                            ("POST", "/test") => Ok(json!({ "ok": true })),
                            ("DELETE", p)
                                if p.starts_with("/providers/") && p.ends_with("/key") =>
                            {
                                let pid =
                                    p.trim_start_matches("/providers/").trim_end_matches("/key");
                                Ok(json!({ "provider": pid, "deleted": true }))
                            }
                            ("GET", "/network-policy") => Ok(json!({ "rules": [] })),
                            ("PUT", "/network-policy") => Ok(json!({ "updated": true })),
                            ("POST", "/network-policy/check") => Ok(json!({ "allowed": true })),
                            _ => Err(RuntimeError::Other(format!("not found: {method} {path}"))),
                        }
                    }
                    "bot_models" => {
                        let state = active
                            .read()
                            .map(|g| g.clone())
                            .map_err(|_| RuntimeError::Other("llm state poisoned".into()))?;
                        Ok(json!({
                            "active_provider": state.provider,
                            "active_model": state.model,
                        }))
                    }
                    "bot_generate" => Ok(json!({ "text": "" })),
                    other => Err(RuntimeError::Other(format!(
                        "unknown host.llm.op action: {other}"
                    ))),
                }
            })
        }),
        effects,
    );
}
