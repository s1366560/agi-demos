//! Shared `agistack-net-guard` policy builders, bounded error readers, and
//! `tokio_util::sync::CancellationToken` racing helpers for LLM HTTP adapters.

use std::future::Future;
use std::time::Duration;

use agistack_core::agent::loop_driver::{CancelRegistration, LoopCancellation};
use agistack_core::ports::{CoreError, CoreResult};
use agistack_net_guard::{read_response_bytes_truncated, reqwest, NetGuardPolicy};
use bytes::Bytes;
use futures::{Stream, StreamExt};
use tokio_util::sync::CancellationToken;

use crate::config::DEFAULT_CONNECT_TIMEOUT_SECS;
use crate::error::{aborted_error, stream_idle_timeout_error};

pub const LLM_ERROR_SNIPPET_BYTES: usize = 64 * 1024;
pub const LLM_MODELS_MAX_BYTES: usize = 4 * 1024 * 1024;
pub const LLM_EMBEDDINGS_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Policy for short-lived `/models` connectivity probes.
pub fn probe_policy(allow_loopback: bool) -> NetGuardPolicy {
    NetGuardPolicy::strict()
        .with_allow_loopback(allow_loopback)
        .with_connect_timeout(Duration::from_secs(8))
        .with_timeout(Duration::from_secs(8))
        .with_max_response_bytes(LLM_MODELS_MAX_BYTES)
}

/// Policy for long-lived streaming inference calls (connect timeout only; per-chunk
/// idle timeout is governed by the SSE reader loop).
pub fn stream_policy(allow_loopback: bool) -> NetGuardPolicy {
    NetGuardPolicy::strict()
        .with_allow_loopback(allow_loopback)
        .with_connect_timeout(Duration::from_secs(DEFAULT_CONNECT_TIMEOUT_SECS))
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

/// Read the next HTTP byte chunk racing against both `token` cancellation and `idle_timeout`.
pub async fn next_chunk_cancellable<S, E>(
    stream: &mut S,
    idle_timeout: Duration,
    token: &CancellationToken,
) -> CoreResult<Option<Bytes>>
where
    S: Stream<Item = Result<Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    if token.is_cancelled() {
        return Err(aborted_error());
    }
    tokio::select! {
        biased;
        _ = token.cancelled() => Err(aborted_error()),
        res = tokio::time::timeout(idle_timeout, stream.next()) => {
            let next = res.map_err(|_| stream_idle_timeout_error(idle_timeout.as_secs()))?;
            match next {
                Some(Ok(bytes)) => Ok(Some(bytes)),
                Some(Err(e)) => Err(CoreError::Llm(format!("stream read error: {e}"))),
                None => Ok(None),
            }
        }
    }
}
