//! The cursor_login peer may terminate a prompt with end_turn and an error
//! in the message stream. Only classify complete peer diagnostics here.
use super::{update, Value};

const PAYMENT: &str = "Add a payment method to continue";
const PLAN: &str = "Upgrade your plan to continue";
const PREFIX: &str = "Error: w: ";

/// Hold possible diagnostics across chunk boundaries. Publishing the raw
/// prefix as progress can persist the peer's hostname before the final frame.
pub(super) fn pending_diagnostic(text: &str) -> bool {
    let text = text.trim();
    [PAYMENT, PLAN, PREFIX].iter().any(|s| s.starts_with(text))
        || text.starts_with(PREFIX) && !text.contains(['\r', '\n'])
}

pub(super) fn diagnostic(text: &str) -> Option<Value> {
    match text.trim() {
        PAYMENT => Some(update(
            "failed",
            "Cursor requires a payment method. No verification result was returned.",
        )),
        PLAN => Some(update(
            "failed",
            "The current Cursor plan cannot run this request. Check account access before retrying.",
        )),
        "Error: w: WritableIterable is closed" => Some(update(
            "unknown",
            "Cursor ACP stream closed before a result was received. Verify the outcome before retrying.",
        )),
        // Prompt delivery has already started. A transport error cannot
        // establish whether the remote session ran or was charged.
        line if !line.contains(['\r', '\n']) => {
            let (code, detail) = line.strip_prefix(PREFIX)?.strip_prefix('[')?.split_once("] ")?;
            if detail.is_empty() {
                return None;
            }
            match code {
                "unavailable" if detail.starts_with("getaddrinfo ") => {
                    let (_, host) = detail.strip_prefix("getaddrinfo ")?.split_once(' ')?;
                    if host.is_empty() || host.contains(char::is_whitespace) {
                        return None;
                    }
                    Some(update(
                        "unknown",
                        "Cursor DNS resolution failed. Verify the outcome before retrying.",
                    ))
                }
                "unavailable" | "deadline_exceeded" | "aborted" | "canceled" | "internal"
                | "unknown" | "resource_exhausted" | "unauthenticated" | "permission_denied" => {
                    Some(update(
                        "unknown",
                        "Cursor returned a service error. Verify the outcome before retrying.",
                    ))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_frames_stay_private_at_every_chunk_boundary() {
        for raw in [
            "\n\nError: w: [unavailable] getaddrinfo EAI_AGAIN private.invalid\n",
            "Error: w: [unavailable] read ECONNRESET",
            "Error: w: [deadline_exceeded] deadline expired",
            "Error: w: WritableIterable is closed",
            PAYMENT,
            PLAN,
        ] {
            for n in 0..=raw.len() {
                assert!(pending_diagnostic(&raw[..n]));
            }
            let receipt = diagnostic(raw).unwrap();
            assert_ne!(receipt["status"], "completed");
            assert!(!receipt.to_string().contains("private.invalid"));
        }
    }

    #[test]
    fn cursor_diagnostic_examples_are_ordinary_content() {
        let example = "Error: w: [unavailable] getaddrinfo ENOTFOUND example.invalid";
        for text in [
            format!("Sample: {example}"),
            format!("{example} is an example."),
            format!("{example}\nHere is how to address this."),
        ] {
            assert!(diagnostic(&text).is_none());
        }
        assert!(!pending_diagnostic("Error handling analysis"));
        assert!(!pending_diagnostic("An ordinary streamed answer"));
    }
}
