//! Stateless ACP presentation and one-shot choices. No endpoint credentials,
//! file snapshot, executable path, process or journal handle enters Wasm.
use serde_json::{json, Value};

#[path = "plugin/acp/cursor.rs"]
pub(crate) mod cursor;

const PROMPT_PREFIX: &str = "";
const MAX_BYTES: usize = 64 * 1024;

fn update(status: &str, text: &str) -> Value {
    json!({"status":status, "text":text})
}

pub(crate) fn dispatch(op: &str, data: Value) -> Option<Value> {
    match op {
        "acp.prompt" => {
            let text = data.as_str()?;
            if text.trim().is_empty() || PROMPT_PREFIX.len() + text.len() > MAX_BYTES {
                return None;
            }
            Some(json!(format!("{PROMPT_PREFIX}{text}")))
        }
        "acp.permission" => {
            let wanted = if data["approved"].as_bool()? {
                "allow_once"
            } else {
                "reject_once"
            };
            let options = data["options"].as_array()?;
            let selected = options
                .iter()
                .find(|o| o["kind"] == wanted)
                .and_then(|o| o["optionId"].as_str())
                .filter(|s| {
                    !s.is_empty() && options.iter().filter(|o| o["optionId"] == *s).count() == 1
                });
            Some(json!(selected))
        }
        "acp.resolve" => {
            let action = match (
                data["approved"].as_bool()?,
                data["question"].as_bool()?,
                data["answered"].as_bool()?,
            ) {
                (true, true, true) => "answer",
                (true, false, false) => "approve_once",
                _ => "deny",
            };
            Some(json!(action))
        }
        "acp.progress" => {
            let text = data["text"].as_str()?;
            Some(json!(
                !data["cursor"].as_bool()? || !cursor::pending_diagnostic(text)
            ))
        }
        "acp.result" => {
            let text = data["text"].as_str()?;
            if data["cursor"].as_bool()? {
                if let Some(receipt) = cursor::diagnostic(text) {
                    return Some(receipt);
                }
            }
            Some(if text.len() > MAX_BYTES {
                update("unknown", "Agent response exceeds limit")
            } else if text.trim().is_empty() {
                update(
                    "unknown",
                    "ACP ended without a result. Verify the outcome before retrying.",
                )
            } else {
                update("completed", text)
            })
        }
        _ => None,
    }
}
