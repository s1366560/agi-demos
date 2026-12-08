//! Canonical LLM error normalization so compaction recovery and retries react
//! to stable protocol codes instead of provider-specific prose.

use memstack_core::ports::CoreError;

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

/// Classify a provider HTTP status and response body into a canonical `CoreError::Llm`.
pub fn classify_http_error(status: u16, body: &str) -> CoreError {
    let lower = body.to_ascii_lowercase();
    let code = if status == 401 || status == 403 {
        LlmErrorCode::Authentication
    } else if status == 429 {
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
    };

    let snippet: String = body.chars().take(400).collect();
    CoreError::Llm(format!("{}: HTTP {status} {snippet}", code.as_str()))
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
    CoreError::Llm(format!(
        "{}: model step cancelled by caller",
        LlmErrorCode::Aborted.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use memstack_core::agent::compaction_seam::is_context_overflow_error;

    #[test]
    fn context_overflow_classification_triggers_core_compaction_recovery() {
        let err = classify_http_error(400, r#"{"error":{"code":"context_length_exceeded"}}"#);
        assert!(err.to_string().contains("CONTEXT_WINDOW_EXCEEDED"));
        assert!(is_context_overflow_error(&err));
    }
}
