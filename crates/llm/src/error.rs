//! Canonical LLM error normalization so compaction recovery and retries react
//! to stable protocol codes instead of provider-specific prose.

use agistack_core::ports::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmErrorCode {
    ContextWindowExceeded,
    ImageOffloadRequired,
    RateLimited,
    Authentication,
    EmptyResponse,
    StreamIdleTimeout,
    Aborted,
    ProviderFailure,
}

impl LlmErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContextWindowExceeded => "CONTEXT_WINDOW_EXCEEDED",
            Self::ImageOffloadRequired => "IMAGE_OFFLOAD_REQUIRED",
            Self::RateLimited => "RATE_LIMITED",
            Self::Authentication => "AUTH_ERROR",
            Self::EmptyResponse => "EMPTY_RESPONSE",
            Self::StreamIdleTimeout => "STREAM_IDLE_TIMEOUT",
            Self::Aborted => "ABORTED",
            Self::ProviderFailure => "PROVIDER_FAILURE",
        }
    }
}

fn classify_error_code(status: Option<u16>, text: &str) -> LlmErrorCode {
    let lower = text.to_ascii_lowercase();
    if matches!(status, Some(401 | 403))
        || lower.contains("invalid_api_key")
        || lower.contains("authentication_error")
        || lower.contains("unauthorized")
    {
        LlmErrorCode::Authentication
    } else if status == Some(429)
        || lower.contains("rate_limit")
        || lower.contains("insufficient_quota")
    {
        LlmErrorCode::RateLimited
    } else if lower.contains("context_length_exceeded")
        || lower.contains("context_window_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("prompt is too long")
        || lower.contains("prompt_too_long")
        || lower.contains("too many tokens")
        || lower.contains("token limit exceeded")
    {
        LlmErrorCode::ContextWindowExceeded
    } else if lower.contains("image")
        && (lower.contains("unsupported")
            || lower.contains("too large")
            || lower.contains("too many images"))
    {
        LlmErrorCode::ImageOffloadRequired
    } else {
        LlmErrorCode::ProviderFailure
    }
}

/// Classify a provider HTTP status and response body into a canonical `CoreError::Llm`.
pub fn classify_http_error(status: u16, body: &str) -> CoreError {
    let code = classify_error_code(Some(status), body);
    let snippet: String = body.chars().take(400).collect();
    CoreError::Llm(format!("{}: HTTP {status} {snippet}", code.as_str()))
}

/// Classify a mid-stream SSE error payload (`response.failed` or `error`) into a canonical `CoreError::Llm`.
pub fn classify_stream_error(code: Option<&str>, message: &str) -> CoreError {
    let combined = match code.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) if !message.trim().is_empty() => format!("{c}: {}", message.trim()),
        Some(c) => c.to_string(),
        None => message.trim().to_string(),
    };
    let err_code = classify_error_code(None, &combined);
    let detail: String = if combined.is_empty() {
        "stream failed without details".to_string()
    } else {
        combined.chars().take(400).collect()
    };
    CoreError::Llm(format!("{}: {detail}", err_code.as_str()))
}

pub fn empty_response_error(provider: &str, model: &str) -> CoreError {
    CoreError::Llm(format!(
        "{}: {provider}/{model} returned empty content and no tool calls",
        LlmErrorCode::EmptyResponse.as_str()
    ))
}

pub fn stream_idle_timeout_error(idle_secs: u64) -> CoreError {
    CoreError::Llm(format!(
        "{}: stream produced no frames for {idle_secs}s",
        LlmErrorCode::StreamIdleTimeout.as_str()
    ))
}

pub fn aborted_error() -> CoreError {
    CoreError::Cancelled(format!(
        "{}: model step cancelled by caller",
        LlmErrorCode::Aborted.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agistack_core::agent::compaction_seam::is_context_overflow_error;

    #[test]
    fn context_overflow_classification_triggers_core_compaction_recovery() {
        let err = classify_http_error(400, r#"{"error":{"code":"context_length_exceeded"}}"#);
        assert!(err.to_string().contains("CONTEXT_WINDOW_EXCEEDED"));
        assert!(is_context_overflow_error(&err));
    }

    #[test]
    fn stream_error_classification_preserves_canonical_codes() {
        let overflow = classify_stream_error(Some("context_length_exceeded"), "context limit hit");
        assert!(overflow.to_string().contains("CONTEXT_WINDOW_EXCEEDED"));
        assert!(is_context_overflow_error(&overflow));

        let rate = classify_stream_error(Some("rate_limit_exceeded"), "slow down");
        assert!(rate.to_string().contains("RATE_LIMITED"));

        let auth = classify_stream_error(Some("invalid_api_key"), "bad key");
        assert!(auth.to_string().contains("AUTH_ERROR"));

        let generic = classify_stream_error(Some("server_error"), "upstream boom");
        assert!(generic.to_string().contains("PROVIDER_FAILURE"));
    }
}
