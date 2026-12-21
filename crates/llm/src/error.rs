//! Canonical LLM error normalization so compaction recovery and retries react
//! to stable protocol codes instead of provider-specific prose.

use agistack_core::ports::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmErrorCode {
    ContextWindowExceeded,
    ImageOffloadRequired,
    RateLimited,
    InsufficientQuota,
    Interrupted,
    InvalidStream,
    IncompleteToolCall,
    FirstTokenTimeout,
    OutputLimit,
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
            Self::InsufficientQuota => "INSUFFICIENT_QUOTA",
            Self::Interrupted => "STREAM_INTERRUPTED",
            Self::InvalidStream => "INVALID_STREAM",
            Self::IncompleteToolCall => "INCOMPLETE_TOOL_CALL",
            Self::FirstTokenTimeout => "FIRST_TOKEN_TIMEOUT",
            Self::OutputLimit => "OUTPUT_LIMIT",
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
    } else if status == Some(402)
        || lower.contains("insufficient_quota")
        || lower.contains("insufficient_balance")
        || lower.contains("insufficient balance")
        || lower.contains("billing_hard_limit_reached")
    {
        LlmErrorCode::InsufficientQuota
    } else if status == Some(429) || lower.contains("rate_limit") {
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
    // Context diagnosis can use the message, but only an explicit provider
    // admission denial can authorize an automatic, pre-generation replan.
    if code == LlmErrorCode::ContextWindowExceeded && matches!(status, 400 | 413 | 422) {
        if let Ok(payload) = serde_json::from_str::<serde_json::Value>(body) {
            if matches!(
                payload["error"]["code"].as_str(),
                Some("context_length_exceeded" | "context_window_exceeded" | "prompt_too_long")
            ) {
                return CoreError::Llm("CONTEXT_WINDOW_EXCEEDED: request rejected".into());
            }
        }
    }
    CoreError::Llm(format!("{}: HTTP {status}", code.as_str()))
}

/// A provider retry hint is a minimum delay. Never copy free-form headers or
/// turn a quota or authentication rejection into a transient failure.
pub(crate) fn classify_stream_http_error(
    status: u16,
    body: &str,
    retry_after_ms: Option<u64>,
) -> CoreError {
    let error = classify_http_error(status, body);
    if let (CoreError::Llm(message), Some(delay)) = (&error, retry_after_ms) {
        if message.starts_with("RATE_LIMITED:") {
            return CoreError::Llm(format!("RATE_LIMITED: retry_after_ms={delay}"));
        }
    }
    error
}

/// Classify a mid-stream SSE error payload (`response.failed` or `error`) into a canonical `CoreError::Llm`.
pub fn classify_stream_error(code: Option<&str>, message: &str) -> CoreError {
    let combined = match code.map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) if !message.trim().is_empty() => format!("{c}: {}", message.trim()),
        Some(c) => c.to_string(),
        None => message.trim().to_string(),
    };
    let err_code = classify_error_code(None, &combined);
    CoreError::Llm(format!("{}: provider rejected stream", err_code.as_str()))
}

pub(crate) fn stream_error(code: LlmErrorCode) -> CoreError {
    CoreError::Llm(format!(
        "{}: incomplete or invalid model response",
        code.as_str()
    ))
}

pub fn empty_response_error(_provider: &str, _model: &str) -> CoreError {
    stream_error(LlmErrorCode::EmptyResponse)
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
        assert!(err.to_string().ends_with(": request rejected"));
        for error in [
            classify_http_error(500, r#"{"error":{"code":"context_length_exceeded"}}"#),
            classify_http_error(400, "maximum context length"),
            classify_stream_error(Some("context_length_exceeded"), "provider prose"),
        ] {
            assert!(!error.to_string().contains(": request rejected"));
        }
    }

    #[test]
    fn retry_after_is_numeric_and_never_masks_billing_denials() {
        let limited = classify_stream_http_error(429, "private", Some(3000));
        assert!(matches!(limited,CoreError::Llm(s) if s=="RATE_LIMITED: retry_after_ms=3000"));
        let quota = classify_stream_http_error(429, "insufficient_quota", Some(3000));
        assert!(matches!(quota,CoreError::Llm(s) if s=="INSUFFICIENT_QUOTA: HTTP 429"));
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
