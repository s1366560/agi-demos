//! A read-only projection for the Bot picker. The router keeps endpoints,
//! credential sources and model client handles private.
use std::sync::Arc;

use agistack_bot_protocol::BotModelOption;
use agistack_llm::ModelsDevCatalog;
use agistack_plugin_sdk::native::{RuntimeResult, ScopedHostApi};
use serde_json::json;

use super::{authorize, enabled, error, LLM_GRANT, MODELS};
use crate::plugin::llm_catalog_dto::LlmRouteDeps;
use crate::plugin::llm_secrets::list_configured_providers_via_host;

pub(super) fn register(host: &ScopedHostApi, deps: LlmRouteDeps) -> RuntimeResult<()> {
    if !enabled(host, &[MODELS]) {
        return Ok(());
    }
    let h = host.clone();
    host.events_handle(
        MODELS,
        Arc::new(move |env| {
            let h = h.clone();
            let deps = deps.clone();
            Box::pin(async move {
                authorize(&h, &env, LLM_GRANT)?;
                if env.payload["metering"] == true {
                    // Capture both members from the same authorized selection.
                    // An explicit provider can have its own default model.
                    let (provider, model, _, _) =
                        super::inference::select_binding(&h, &deps, &env.payload).await?;
                    let catalog = deps.registry.snapshot();
                    let limits = catalog
                        .provider(&provider)
                        .and_then(|p| p.models.get(&model))
                        .and_then(|m| m.limit.as_ref());
                    return Ok(json!({"provider":provider,"model":model,"limits":limits}));
                }
                let (provider, model) = {
                    let slot = deps
                        .active_meta
                        .read()
                        .map_err(|_| error("Model unavailable"))?;
                    (slot.0.clone(), slot.1.clone())
                };
                let catalog = deps.registry.snapshot();
                let configured = list_configured_providers_via_host(&h, &catalog).await;
                Ok(json!(options(&catalog, &configured, &provider, &model)))
            })
        }),
    )
}

fn options(
    catalog: &ModelsDevCatalog,
    configured: &[String],
    provider: &str,
    model: &str,
) -> Vec<BotModelOption> {
    let mut list = Vec::new();
    // The active endpoint may be an operator-defined OpenAI-compatible
    // service or a newly published ID missing from the offline catalog.
    if !model.is_empty() && !provider.is_empty() && provider != "local" {
        let name = catalog
            .provider(provider)
            .and_then(|p| p.models.get(model))
            .map(|m| m.display_name())
            .unwrap_or(model);
        list.push(BotModelOption {
            provider: provider.into(),
            model: model.into(),
            name: name.into(),
            active: true,
        });
    }
    for id in configured {
        let Some(p) = catalog.provider(id) else {
            continue;
        };
        if p.needs_base_url() {
            continue;
        }
        for (key, m) in &p.models {
            if !m.tool_call || !m.is_chat_eligible() || (id == provider && key == model) {
                continue;
            }
            list.push(BotModelOption {
                provider: id.clone(),
                model: key.clone(),
                name: m.display_name().into(),
                active: false,
            });
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_only_configured_tool_models_without_credentials() {
        let catalog = ModelsDevCatalog::builtin();
        let rows = options(&catalog, &["deepseek".into()], "deepseek", "deepseek-flash");
        assert_eq!(rows[0].name, "DeepSeek V4.1 Flash");
        assert!(rows[0].active);
        assert!(rows.iter().all(|r| r.provider == "deepseek"));
        assert_eq!(
            rows.iter().filter(|r| r.model == "deepseek-flash").count(),
            1
        );
        assert!(rows
            .iter()
            .any(|r| r.model == "deepseek-v4-pro" && !r.active));
        assert_eq!(
            json!(rows[0]),
            json!({"provider":"deepseek","model":"deepseek-flash","name":"DeepSeek V4.1 Flash","active":true})
        );
        assert!(options(&catalog, &[], "local", "echo").is_empty());
        let custom = options(&catalog, &[], "openai_compatible", "custom-model");
        assert_eq!(custom.len(), 1);
        assert_eq!(custom[0].name, "custom-model");
        assert!(custom[0].active);
    }
}
