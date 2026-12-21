//! Shared `agistack-net-guard` policy builders, bounded error readers, and
//! `tokio_util::sync::CancellationToken` racing helpers for LLM HTTP adapters.

use std::future::Future;
use std::time::Duration;

use agistack_core::agent::loop_driver::{CancelRegistration, LoopCancellation};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::{
    read_response_bytes_truncated, reqwest, validate_url_static, NetGuardPolicy,
    ValidatedHttpClient,
};
use tokio_util::sync::CancellationToken;

use crate::config::{LlmProviderConfig, ProviderKind, DEFAULT_CONNECT_TIMEOUT_SECS};
use crate::error::aborted_error;
use crate::network::RequestPermit;

pub const LLM_ERROR_SNIPPET_BYTES: usize = 64 * 1024;
pub const LLM_MODELS_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const LLM_EMBEDDINGS_MAX_BYTES: usize = 4 * 1024 * 1024;

// Model API requests follow the Host-managed global network security policy.
fn model_policy(allow_loopback: bool) -> NetGuardPolicy {
    let mut base = NetGuardPolicy::global();
    if allow_loopback {
        base.allow_loopback = true;
    }
    match std::env::var("AGISTACK_LLM_FAKE_DNS_HOST") {
        Ok(host) if !host.trim().is_empty() && !base.allow_synthetic_dns => {
            base.with_synthetic_dns_host(host.trim())
        }
        _ => base,
    }
}

/// Policy for short-lived `/models` connectivity probes.
pub fn probe_policy(allow_loopback: bool) -> NetGuardPolicy {
    model_policy(allow_loopback)
        .with_connect_timeout(Duration::from_secs(8))
        .with_timeout(Duration::from_secs(8))
        .with_max_response_bytes(LLM_MODELS_MAX_BYTES)
}

/// Policy for long-lived streaming inference calls (connect timeout only; per-chunk
/// idle timeout is governed by the SSE reader loop).
pub fn stream_policy(allow_loopback: bool) -> NetGuardPolicy {
    model_policy(allow_loopback)
        .with_connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
}

pub(crate) fn validate_endpoint(config: &LlmProviderConfig) -> CoreResult<()> {
    validate_url_static(&config.base_url, &stream_policy(config.allow_loopback))
        .map(|_| ())
        .map_err(|e| config.guard_error(e))
}

/// Resolve and pin on every call. Recheck the very same grant after DNS and
/// request encoding so revocation cannot silently authorize an old request.
pub(crate) async fn send_model_request(
    config: &LlmProviderConfig,
    url: &str,
    stream: Option<(&serde_json::Value, &CancellationToken)>,
) -> CoreResult<reqwest::Response> {
    send_with_permit(config, url, stream)
        .await
        .map(|(response, _)| response)
}

/// Keep the exact grant alive for validation when a model response finishes.
pub(crate) async fn send_with_permit<'a>(
    config: &'a LlmProviderConfig,
    url: &str,
    stream: Option<(&serde_json::Value, &CancellationToken)>,
) -> CoreResult<(reqwest::Response, RequestPermit<'a>)> {
    let mut policy = if stream.is_some() {
        stream_policy(config.allow_loopback)
    } else {
        probe_policy(config.allow_loopback)
    };
    let permit = RequestPermit::acquire(config, url, &mut policy)?;
    let client = ValidatedHttpClient::new(policy);
    let (http, parsed) = if let Some((_, token)) = stream {
        race_cancel(token, client.prepare_streaming_url(url)).await?
    } else {
        client.prepare_url(url).await
    }
    .map_err(|e| config.guard_error(e))?;
    let mut request = match stream {
        Some((body, _)) => http.post(parsed).json(body),
        None => http.get(parsed),
    };
    if config.kind == ProviderKind::Anthropic {
        request = request
            .header("x-api-key", &config.api_key)
            .header("anthropic-version", "2023-06-01");
    } else if !config.api_key.trim().is_empty() {
        request = request.bearer_auth(&config.api_key);
    }
    for (k, v) in &config.extra_headers {
        request = request.header(k, v);
    }
    permit.check()?;
    let response = match stream {
        Some((_, token)) => race_cancel(token, request.send()).await?,
        None => request.send().await,
    };
    let response = response.map_err(transport_error)?;
    permit.check()?;
    Ok((response, permit))
}

fn transport_error(err: reqwest::Error) -> CoreError {
    // reqwest wraps rustls in an I/O error. Inspect the typed cause rather
    // than trusting strings from the destination or reporting private URLs.
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(&err);
    while let Some(error) = cause {
        if error.is::<rustls::Error>() {
            return CoreError::Llm("TLS_FAILED: model TLS negotiation failed".into());
        }
        cause = match error.downcast_ref::<std::io::Error>() {
            Some(io) => io
                .get_ref()
                .map(|e| e as &(dyn std::error::Error + 'static)),
            None => error.source(),
        };
    }
    if err.is_builder() || err.is_redirect() || err.is_decode() {
        return CoreError::Llm("PROVIDER_FAILURE: invalid model request or response".into());
    }
    if err.is_connect() {
        return CoreError::Llm("CONNECT_FAILED: model connection failed".into());
    }
    CoreError::Llm("TRANSPORT_FAILED: model request failed".into())
}

/// Read an error response snippet bounded to 64 KiB so misbehaving endpoints cannot OOM the host.
pub async fn read_error_snippet(resp: reqwest::Response) -> String {
    match read_response_bytes_truncated(resp, LLM_ERROR_SNIPPET_BYTES).await {
        Ok(bounded) => String::from_utf8_lossy(&bounded.bytes).into_owned(),
        Err(err) => format!("<failed to read error body: {err}>"),
    }
}

/// RAII bridge coupling wasm32-clean `LoopCancellation` to a Tokio `CancellationToken`.
pub struct BridgedCancellation {
    pub token: CancellationToken,
    _guard: Option<CancelRegistration>,
}

pub fn bridge_cancellation(cancel: Option<&LoopCancellation>) -> BridgedCancellation {
    let token = CancellationToken::new();
    let guard = cancel.map(|c| {
        let t = token.clone();
        c.on_cancel_guard(move || t.cancel())
    });
    BridgedCancellation {
        token,
        _guard: guard,
    }
}

/// Race an arbitrary async operation against `token`, aborting immediately on cancellation.
pub async fn race_cancel<T>(
    token: &CancellationToken,
    fut: impl Future<Output = T>,
) -> CoreResult<T> {
    if token.is_cancelled() {
        return Err(aborted_error());
    }
    tokio::select! {
        biased;
        _ = token.cancelled() => Err(aborted_error()),
        val = fut => Ok(val),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn invalid_request_headers_do_not_consume_retry_budget() {
        let error = reqwest::Client::new()
            .post("http://127.0.0.1")
            .header("x-test", "invalid\nheader")
            .build()
            .unwrap_err();
        assert!(
            matches!(transport_error(error),CoreError::Llm(code) if code.starts_with("PROVIDER_FAILURE:"))
        );
    }
}
