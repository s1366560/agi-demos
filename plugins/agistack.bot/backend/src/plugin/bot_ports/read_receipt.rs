//! Only the authorized workspace provider can issue read evidence. Keep the
//! provider's target key in the CAS observation, never in the prompt.
use agistack_bot_protocol::BotReadReceipt;
use agistack_core::ports::{CoreError, CoreResult};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Component, Path};

fn relative(payload: &Value) -> String {
    let path = Path::new(payload["arguments"]["path"].as_str().unwrap_or_default());
    if path
        .components()
        .all(|part| matches!(part, Component::Normal(_) | Component::CurDir))
    {
        path.components()
            .filter_map(|part| {
                if let Component::Normal(name) = part {
                    name.to_str()
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("/")
    } else {
        String::new()
    }
}

pub(super) fn bound(reply: &Value, payload: &Value) -> CoreResult<String> {
    let invalid = || CoreError::Tool("Missing workspace read evidence".into());
    let meta: Value = serde_json::from_str(reply["output"].as_str().ok_or_else(invalid)?)
        .map_err(|_| invalid())?;
    let content = meta["content"].as_str().ok_or_else(invalid)?;
    let offset = meta["offset_line"].as_u64().ok_or_else(invalid)?;
    let count = meta["returned_lines"].as_u64().ok_or_else(invalid)?;
    let partial_end = meta["truncated_bytes"] == true
        && meta["total_lines"].as_u64() == Some(offset.saturating_sub(1).saturating_add(count));
    let mut result = json!({
        "path":relative(payload),"fs_version":meta["fs_version"],"offset_line":offset,
        "total_lines":meta["total_lines"],"returned_lines":count,"truncated_bytes":meta["truncated_bytes"],
        "truncated":false,"content":""
    });
    // Budget escaped JSON bytes, so truncation can never split UTF-8, a line
    // number or an escape sequence. The post-policy will see a complete value.
    let mut remaining = 32_768usize
        .checked_sub(result.to_string().len())
        .ok_or_else(invalid)?;
    let mut lines = Vec::new();
    for (n, line) in content
        .lines()
        .take(count.saturating_sub(u64::from(partial_end)) as usize)
        .enumerate()
    {
        if !line.starts_with(&format!("{}: ", offset + n as u64)) {
            return Err(invalid());
        }
        let cost = json!(line).to_string().len() - 2 + if n == 0 { 0 } else { 2 };
        if cost > remaining {
            break;
        }
        remaining -= cost;
        lines.push(line);
    }
    result["truncated"] = json!(lines.len() as u64 != count || meta["truncated_bytes"] == true);
    result["content"] = json!(lines.join("\n"));
    Ok(result.to_string())
}

pub(super) fn receipt(
    payload: &Value,
    call_id: &str,
    output: &str,
    denied: bool,
) -> BotReadReceipt {
    let body: Value = if denied {
        Value::Null
    } else {
        serde_json::from_str(output).unwrap_or_default()
    };
    let count = |v: &Value| v.as_u64().unwrap_or_default().min(u32::MAX as u64) as u32;
    let args = &payload["arguments"];
    let version = body["fs_version"].as_str().unwrap_or_default();
    let root = payload["binding"].as_str().unwrap_or_default();
    BotReadReceipt {
        call_id: call_id.into(),
        workspace: format!("{:x}", Sha256::digest(root.as_bytes())),
        path: relative(payload),
        version: version.into(),
        requested_offset: Some(count(&args["offset_line"]).max(1)),
        requested_limit: Some(if args["limit_lines"].is_null() {
            400
        } else {
            count(&args["limit_lines"]).max(1)
        }),
        offset_line: count(&body["offset_line"]),
        returned_lines: count(&body["returned_lines"]),
        delivered_lines: body["content"]
            .as_str()
            .map_or(0, |s| s.lines().count() as u32),
        model_lines: 0,
        model_ranges: None,
        truncated: body["truncated"] == true,
        failed: denied || version.is_empty(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_unicode_is_bounded_to_whole_numbered_lines() {
        let payload = json!({"arguments":{"path":"src/file","offset_line":7},"binding":"private"});
        let raw = json!({"resolved":"/private/root","fs_version":"v1","offset_line":7,"returned_lines":2,
            "total_lines":8,"content":format!("7: 原文\n8: {}", "\"\t文".repeat(16000))});
        let text = bound(&json!({"output":raw.to_string()}), &payload).unwrap();
        assert!(text.len() <= 32768 && !text.contains("/private"));
        let proof = receipt(&payload, "test", &text, false);
        assert!(proof.truncated && !proof.failed);
        assert_eq!(
            (
                proof.offset_line,
                proof.returned_lines,
                proof.delivered_lines,
                proof.model_lines
            ),
            (7, 2, 1, 0)
        );
        assert_ne!(
            receipt(&json!({"binding":"elsewhere"}), "test", &text, false).workspace,
            proof.workspace
        );
        let denied = receipt(&payload, "test", &text, true);
        assert!(denied.failed && denied.delivered_lines == 0);
    }
}
