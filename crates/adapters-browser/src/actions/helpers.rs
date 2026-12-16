use serde_json::{json, Value};

use agistack_core::ports::CoreResult;

use crate::host::tool_err;

pub(super) fn required_str<'a>(input: &'a Value, key: &str) -> CoreResult<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            tool_err(format!(
                "missing or invalid '{key}' (expected a non-empty string)"
            ))
        })
}

/// Snapshot refs look like `e12` (assigned by the snapshot script).
pub(super) fn valid_ref(ref_: &str) -> bool {
    ref_.len() >= 2 && ref_.starts_with('e') && ref_[1..].chars().all(|c| c.is_ascii_digit())
}

pub(super) fn bad_ref_err(ref_: &str) -> agistack_core::ports::CoreError {
    tool_err(format!(
        "invalid 'ref' format: {ref_:?} (expected a snapshot ref like \"e12\")"
    ))
}

pub(super) fn required_ref(input: &Value) -> CoreResult<&str> {
    let ref_ = required_str(input, "ref")?;
    if !valid_ref(ref_) {
        return Err(bad_ref_err(ref_));
    }
    Ok(ref_)
}

/// Structured tool *result* for an unresolvable ref — the agent should
/// recover by taking a fresh snapshot, not by retrying the same ref.
pub(super) fn stale_ref_output(ref_: &str) -> Value {
    json!({
        "error": "stale_ref",
        "ref": ref_,
        "hint": "call browser_snapshot again to refresh element refs",
    })
}

/// Only http/https/about:blank are navigable; everything else (chrome://,
/// file://, javascript:, data:, ...) is refused before any bridge call.
pub(super) fn validate_navigable_url(url: &str) -> CoreResult<()> {
    if url == "about:blank" || url.starts_with("http://") || url.starts_with("https://") {
        return Ok(());
    }
    Err(tool_err(format!(
        "url scheme not allowed for navigation: {} (only http://, https:// and about:blank are allowed)",
        clip(url, 200)
    )))
}

/// Schemes a user tab may have that the agent must never claim.
pub(super) fn is_browser_internal_url(url: &str) -> bool {
    const INTERNAL: &[&str] = &[
        "chrome://",
        "chrome-extension://",
        "devtools://",
        "edge://",
        "brave://",
        "opera://",
        "vivaldi://",
        "view-source:",
    ];
    INTERNAL.iter().any(|prefix| url.starts_with(prefix))
}

/// Clip to `max_chars` chars (outputs stay compact).
pub(super) fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}
