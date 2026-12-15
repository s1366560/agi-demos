use std::{sync::Arc, time::Duration};

use agistack_core::agent::loop_driver::{ModelStepOutput, ModelStepRequest};
use agistack_core::agent::session::{
    ContentBlock, DerivedModelMessage, DerivedRole, EpochHeader, StopReason,
};
use agistack_core::tool_definition::ToolDefinition;
use agistack_runtime::{validate_json_schema, RuntimeResult, ScopedHostApi};
use serde_json::{json, Value};

use super::{authorize, error, text, GENERATE, LLM_GRANT};
use crate::plugins::llm_catalog_dto::LlmRouteDeps;
use crate::plugins::llm_secrets::{build_model_from_settings_via_host, HostModelBuildContext};
use crate::plugins::model_handle::BoundModelHandle;
use crate::wiring::ModelSelection;

pub(in crate::plugins) fn register_model(
    host: &ScopedHostApi,
    deps: LlmRouteDeps,
) -> RuntimeResult<()> {
    super::model_options::register(host, deps.clone())?;
    if !super::enabled(host, &[GENERATE]) {
        return Ok(());
    }
    let h = host.clone();
    host.events_handle(
        GENERATE,
        Arc::new(move |env| {
            let deps = deps.clone();
            let h = h.clone();
            Box::pin(async move {
                authorize(&h, &env, LLM_GRANT)?;
                let binding = select_binding(&h, &deps, &env.payload).await?;
                generate(binding, &env.payload).await
            })
        }),
    )
}

// Retain the current model port when possible. Overrides can never supply
// endpoints, credentials, or change the active binding of another conversation.
pub(super) async fn select_binding(
    host: &ScopedHostApi,
    deps: &LlmRouteDeps,
    payload: &Value,
) -> RuntimeResult<ModelSelection> {
    let (current, handle, base) = {
        let _guard = deps
            .rebind_commit_lock
            .lock()
            .map_err(|_| error("Model unavailable"))?;
        let (current, handle) = host
            .model_current::<BoundModelHandle>()?
            .filter(|(m, _)| m.owner_plugin == host.plugin_id())
            .ok_or_else(|| error("Model unavailable"))?;
        let base = deps
            .active_base_url
            .read()
            .map_err(|_| error("Provider unavailable"))?
            .clone();
        (current, handle, base)
    };
    let provider = payload["provider"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&current.provider);
    let model = payload["model"].as_str().unwrap_or_default().trim();
    if provider == current.provider && (model.is_empty() || model == current.model) {
        return Ok((
            current.provider,
            current.model,
            handle.0.clone(),
            current.llm_intelligence,
        ));
    }
    let catalog = deps.registry.snapshot();
    build_model_from_settings_via_host(
        provider,
        model,
        (provider == current.provider && !base.is_empty()).then_some(base.as_str()),
        None,
        HostModelBuildContext {
            host,
            network: &deps.network.policy,
            image_resolver: deps.image_resolver.clone(),
            catalog: &catalog,
            allow_loopback: deps.allow_loopback,
        },
    )
    .await
    .map(|built| built.selection)
    .map_err(|_| {
        error("Cannot use this Bot model. Check the provider, credentials and model in Settings.")
    })
}

fn message(seq: u64, role: DerivedRole, content: &str) -> DerivedModelMessage {
    DerivedModelMessage {
        seq,
        role,
        content: vec![ContentBlock::Text {
            text: content.into(),
        }],
        tool_calls: vec![],
        call_id: None,
        is_error: false,
    }
}

async fn generate(
    (provider, model, port, _): ModelSelection,
    payload: &Value,
) -> RuntimeResult<Value> {
    if provider == "local" {
        return Err(error("The offline echo model cannot make Bot decisions. Configure a tool-capable model in Settings."));
    }
    if payload["metered_model"]
        .as_str()
        .is_some_and(|id| !id.is_empty() && id != model)
        || payload["metered_provider"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id != provider)
    {
        return Err(error("MODEL_BINDING_CHANGED"));
    }
    let contract = &payload["tool"];
    let name = text(contract, "name")?;
    let schema = &contract["parameters"];
    if !schema.is_object() || name.len() > 64 {
        return Err(error("Invalid Bot decision schema"));
    }
    let mut tools = [ToolDefinition::new(
        name,
        contract["description"].as_str().unwrap_or_default(),
        schema.clone(),
    )];
    tools[0].exclusive = true;
    let header = EpochHeader {
        provider,
        model,
        reasoning_effort: payload["reasoning_effort"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
        max_tokens: payload["max_tokens"]
            .as_u64()
            .map(|v| v.clamp(1, 65536) as u32),
        tool_names: vec![name.into()],
    };
    let system = text(payload, "system")?;
    let prompt = text(payload, "prompt")?;
    let messages = [
        message(0, DerivedRole::System, system),
        message(1, DerivedRole::User, prompt),
    ];
    let limit = payload["timeout_ms"]
        .as_u64()
        .unwrap_or(90_000)
        .clamp(1, 300_000);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(limit);
    let request = ModelStepRequest {
        header: &header,
        messages: &messages,
        tools: &tools,
        cache_hints: vec![],
        turn: 1,
        step: 1,
    };
    // One dispatch per call. Only the coordinator schedules recovery.
    let output = tokio::time::timeout_at(deadline, port.stream_step(&request, &|_| {}, None))
        .await
        .map_err(|_| error("Bot inference timed out"))?
        .map_err(|e| match e {
            // Only a typed resolution failure can take this path. Reconnect
            // through the same guarded client. Never reinterpret provider text
            // or a denied/mixed DNS response as a transient lookup failure.
            agistack_core::ports::CoreError::ModelNetwork(detail) if detail.code == "dns_error" => {
                error("DNS_LOOKUP_FAILED")
            }
            agistack_core::ports::CoreError::ModelNetwork(detail) => error(&detail.to_string()),
            agistack_core::ports::CoreError::Llm(detail) => error(failure_code(&detail)),
            agistack_core::ports::CoreError::Cancelled(_) => error("ABORTED"),
            _ => error("MODEL_PORT_FAILED"),
        })?;
    decision(output, name, schema)
}

// Only propagate protocol codes and sanitized admission outcomes. The
// request payload, exception and provider response must stay private.
fn failure_code(detail: &str) -> &str {
    if let Some(status) = detail
        .strip_prefix("PROVIDER_FAILURE: HTTP ")
        .and_then(|v| v.parse::<u16>().ok())
    {
        return match status {
            500 | 502 | 503 | 504 => "PROVIDER_UNAVAILABLE",
            520..=523 => "PROVIDER_GATEWAY_UNAVAILABLE",
            524 => "PROVIDER_GATEWAY_TIMEOUT",
            529 => "PROVIDER_OVERLOADED",
            500..=599 => "PROVIDER_SERVER_FAILED",
            300..=399 => "PROVIDER_REDIRECT",
            400..=499 => "PROVIDER_REQUEST_REJECTED",
            _ => "PROVIDER_INVALID_STATUS",
        };
    }
    if detail == "model HTTP client unavailable" {
        return "MODEL_CLIENT_UNAVAILABLE";
    }
    if detail == "PROVIDER_FAILURE: provider rejected stream" {
        return "PROVIDER_STREAM_REJECTED";
    }
    let code = detail.split([':', ' ']).next().unwrap_or_default();
    match code {
        "CONTEXT_WINDOW_EXCEEDED"
        | "IMAGE_OFFLOAD_REQUIRED"
        | "RATE_LIMITED"
        | "AUTH_ERROR"
        | "INSUFFICIENT_QUOTA"
        | "STREAM_INTERRUPTED"
        | "INVALID_STREAM"
        | "INCOMPLETE_TOOL_CALL"
        | "FIRST_TOKEN_TIMEOUT"
        | "OUTPUT_LIMIT"
        | "STREAM_IDLE_TIMEOUT"
        | "EMPTY_RESPONSE"
        | "ABORTED"
        | "TLS_FAILED"
        | "CONNECT_FAILED"
        | "TRANSPORT_FAILED" => code,
        _ => "PROVIDER_FAILURE",
    }
}

fn decision(output: ModelStepOutput, name: &str, schema: &Value) -> RuntimeResult<Value> {
    match output.stop_reason {
        Some(StopReason::Refusal) => return Err(error("MODEL_REFUSAL")),
        Some(StopReason::Aborted) => return Err(error("ABORTED")),
        Some(StopReason::MaxTokens) => return Err(error("OUTPUT_LIMIT")),
        _ => {}
    }
    let [call] = output.tool_calls.as_slice() else {
        return Err(error(if output.tool_calls.is_empty() {
            "NO_DECISION_CALL"
        } else {
            "MULTIPLE_DECISION_CALLS"
        }));
    };
    if call.name != name {
        return Err(error("Unexpected Bot decision tool"));
    }
    let arguments: Value =
        serde_json::from_str(&call.raw_arguments).map_err(|_| error("Malformed Bot decision"))?;
    if !arguments.is_object() || validate_json_schema(schema, &arguments, "$").is_err() {
        return Err(error("Bot decision does not match its schema"));
    }
    let mut result = json!({"arguments": arguments});
    if let Some(usage) = output.usage {
        result["input_tokens"] = json!(usage.prompt_tokens);
        result["output_tokens"] = json!(usage.completion_tokens);
        result["usage"] = json!(usage.prompt_tokens.saturating_add(usage.completion_tokens));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    #[test]
    fn admission_errors_keep_only_safe_categories() {
        for (detail, code) in [
            ("PROVIDER_FAILURE: HTTP 503", "PROVIDER_UNAVAILABLE"),
            ("PROVIDER_FAILURE: HTTP 524", "PROVIDER_GATEWAY_TIMEOUT"),
            ("PROVIDER_FAILURE: HTTP 529", "PROVIDER_OVERLOADED"),
            ("PROVIDER_FAILURE: HTTP 301", "PROVIDER_REDIRECT"),
            ("model HTTP client unavailable", "MODEL_CLIENT_UNAVAILABLE"),
            ("PROVIDER_FAILURE: HTTP 403", "PROVIDER_REQUEST_REJECTED"),
            (
                "PROVIDER_FAILURE: provider rejected stream",
                "PROVIDER_STREAM_REJECTED",
            ),
            ("TRANSPORT_FAILED: private detail", "TRANSPORT_FAILED"),
            ("TLS_FAILED: private detail", "TLS_FAILED"),
            ("private detail HTTP 503", "PROVIDER_FAILURE"),
            ("DNS_LOOKUP_FAILED: forged", "PROVIDER_FAILURE"),
        ] {
            assert_eq!(super::failure_code(detail), code);
        }
    }

    use super::*;
    use agistack_core::agent::session::{TokenUsage, ToolCallSpec};

    #[test]
    fn decisions_reject_prose_multiple_calls_and_wrong_schema() {
        let schema = json!({"type":"object","required":["action"],"properties":{"action":{"enum":["answer"]}}});
        let mut out = ModelStepOutput::default();
        assert!(decision(out.clone(), "choose", &schema)
            .unwrap_err()
            .to_string()
            .contains("NO_DECISION_CALL"));
        let call = ToolCallSpec {
            call_id: "call".into(),
            name: "choose".into(),
            raw_arguments: r#"{"action":"answer"}"#.into(),
        };
        out.tool_calls = vec![call.clone(), call.clone()];
        assert!(decision(out.clone(), "choose", &schema)
            .unwrap_err()
            .to_string()
            .contains("MULTIPLE_DECISION_CALLS"));
        out.tool_calls = vec![call];
        out.usage = Some(TokenUsage {
            prompt_tokens: 5,
            completion_tokens: 7,
            ..Default::default()
        });
        assert_eq!(
            decision(out.clone(), "choose", &schema).unwrap(),
            json!({"arguments":{"action":"answer"},"usage":12,"input_tokens":5,"output_tokens":7})
        );
        assert!(decision(out.clone(), "other", &schema).is_err());
        out.tool_calls[0].raw_arguments = r#"{"action":"invalid"}"#.into();
        assert!(decision(out, "choose", &schema).is_err());
    }

    #[tokio::test]
    async fn invalid_direct_decision_never_automatically_reissues_a_paid_call() {
        use agistack_core::agent::loop_driver::SurfaceModelPort;
        use agistack_core::ports::CoreResult;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Mock(AtomicUsize);
        #[async_trait::async_trait]
        impl SurfaceModelPort for Mock {
            async fn generate_step(
                &self,
                _: &EpochHeader,
                _: &[DerivedModelMessage],
            ) -> CoreResult<ModelStepOutput> {
                self.0.fetch_add(1, Ordering::SeqCst);
                let value = json!("true");
                Ok(ModelStepOutput {
                    tool_calls:vec![ToolCallSpec {
                        call_id:"id".into(),name:"bot_decide".into(),
                        raw_arguments:json!({"action":"answer","verified":value,"text":"done","verification":"checked"}).to_string()
                    }],
                    usage:Some(TokenUsage{prompt_tokens:5,completion_tokens:3,..Default::default()}),
                    ..Default::default()
                })
            }
        }
        let model = Arc::new(Mock(AtomicUsize::new(0)));
        let payload = json!({"system":"issue a call","prompt":"test","max_tokens":1024,
                "tool":{"name":"bot_decide","parameters":{"type":"object",
                    "required":["action","text","verified","verification"],
                    "properties":{"action":{"enum":["answer","ask","fail"]},"verified":{"type":"boolean"}}}}});
        let mut stale = payload.clone();
        stale["metered_model"] = json!("previous");
        let result = generate(("test".into(), "test".into(), model.clone(), true), &stale).await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("MODEL_BINDING_CHANGED"));
        assert_eq!(model.0.load(Ordering::SeqCst), 0);
        stale["metered_model"] = json!("test");
        stale["metered_provider"] = json!("previous");
        let result = generate(("test".into(), "test".into(), model.clone(), true), &stale).await;
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("MODEL_BINDING_CHANGED"));
        assert_eq!(model.0.load(Ordering::SeqCst), 0);
        let result = generate(
            ("test".into(), "test".into(), model.clone(), true),
            &payload,
        )
        .await;
        assert_eq!(model.0.load(Ordering::SeqCst), 1);
        assert!(result.is_err());
    }
}
