//! Common model-stream boundary. Only actual model output advances the idle
//! deadline. An SSE terminator alone never proves the semantic finish reason.
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};

use agistack_core::agent::session::{CompactStreamFrame, StopReason, ToolCallSpec};
use agistack_core::ports::CoreResult;
use futures::StreamExt;
use serde_json::Value;
use tokio::time::{timeout_at, Instant};
use tokio_util::sync::CancellationToken;

use crate::config::LlmProviderConfig;
use crate::error::{
    aborted_error, classify_http_error, classify_stream_error, stream_error,
    stream_idle_timeout_error, LlmErrorCode,
};
use crate::http_guard::{race_cancel, read_error_snippet, send_model_request};
use crate::sse::SseParser;

type FrameSink<'a> = dyn Fn(CompactStreamFrame) + Send + Sync + 'a;

pub(crate) async fn consume(
    config: &LlmProviderConfig,
    url: &str,
    body: &Value,
    token: &CancellationToken,
    on_frame: &FrameSink<'_>,
    mut dispatch: impl FnMut(Option<&str>, &Value, &FrameSink<'_>) -> CoreResult<bool>,
) -> CoreResult<()> {
    let timeout = config.idle_timeout();
    let mut deadline = Instant::now() + timeout;
    let response = timeout_at(
        deadline,
        send_model_request(config, url, Some((body, token))),
    )
    .await
    .map_err(|_| stream_error(LlmErrorCode::FirstTokenTimeout))??;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let snippet = race_cancel(token, timeout_at(deadline, read_error_snippet(response)))
            .await?
            .unwrap_or_default();
        return Err(classify_http_error(status, &snippet));
    }

    let progress = AtomicBool::new(false);
    let forward = |frame| {
        progress.store(true, Ordering::Relaxed);
        on_frame(frame);
    };
    let mut saw_output = false;
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    loop {
        let chunk = race_cancel(token, timeout_at(deadline, stream.next()))
            .await?
            .map_err(|_| {
                if saw_output {
                    stream_idle_timeout_error(timeout.as_secs())
                } else {
                    stream_error(LlmErrorCode::FirstTokenTimeout)
                }
            })?
            .transpose()
            .map_err(|_| stream_error(LlmErrorCode::Interrupted))?;
        let events = match &chunk {
            Some(bytes) => parser.push(bytes),
            None => parser.finish(),
        };
        for ev in events {
            if token.is_cancelled() {
                return Err(aborted_error());
            }
            let data = ev.data.trim();
            let kind = ev.event.as_deref().map(str::trim);
            if kind == Some("ping") && data.is_empty() {
                continue;
            }
            if data == "[DONE]" && kind != Some("error") {
                return Ok(());
            }
            let payload: Value = serde_json::from_str(data).map_err(|_| {
                if kind == Some("error") {
                    classify_stream_error(None, data)
                } else {
                    stream_error(LlmErrorCode::InvalidStream)
                }
            })?;
            if !payload.is_object() {
                return Err(stream_error(LlmErrorCode::InvalidStream));
            }
            if dispatch(kind, &payload, &forward)? {
                return Ok(());
            }
            if progress.swap(false, Ordering::Relaxed) {
                saw_output = true;
                deadline = Instant::now() + timeout;
            }
        }
        if parser.malformed {
            return Err(stream_error(LlmErrorCode::InvalidStream));
        }
        // EOF before the protocol terminator cannot authorize a tool, even
        // if the last JSON delta happened to be syntactically complete.
        if chunk.is_none() {
            return Err(stream_error(LlmErrorCode::Interrupted));
        }
        // A peer can send empty comments fast enough to keep next() ready.
        if Instant::now() >= deadline {
            return Err(if saw_output {
                stream_idle_timeout_error(timeout.as_secs())
            } else {
                stream_error(LlmErrorCode::FirstTokenTimeout)
            });
        }
    }
}

pub(crate) fn validate_calls(stop: StopReason, calls: &[ToolCallSpec]) -> CoreResult<()> {
    let mut seen = BTreeSet::new();
    if (stop == StopReason::ToolUse) == calls.is_empty()
        || calls.iter().any(|call| {
            call.call_id.trim().is_empty()
                || call.name.trim().is_empty()
                || !seen.insert(&call.call_id)
                || !matches!(
                    serde_json::from_str::<Value>(&call.raw_arguments),
                    Ok(Value::Object(_))
                )
        })
    {
        return Err(stream_error(if stop == StopReason::MaxTokens {
            LlmErrorCode::OutputLimit
        } else {
            LlmErrorCode::IncompleteToolCall
        }));
    }
    Ok(())
}
