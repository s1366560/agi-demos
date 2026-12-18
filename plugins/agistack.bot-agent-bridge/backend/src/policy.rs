//! Pure delegation policy. The host alone supplies the private session and
//! authenticated approver. The guest never receives credentials or a call ID.
use serde_json::{json, Value};

const MESSAGE_PREFIX: &str = "";

pub fn process(op: &str, input: Value) -> Result<Value, &'static str> {
    match op {
        "bridge.prepare" => {
            let target = input["target"]
                .as_str()
                .and_then(|t| t.strip_prefix("agent:"))
                .filter(|v| !v.trim().is_empty())
                .ok_or("Agent target required")?;
            let message = input["message"]
                .as_str()
                .filter(|m| !m.trim().is_empty())
                .ok_or("Agent message required")?;
            let preset = (target != "default").then_some(target);
            Ok(json!({"preset_id":preset,"message":format!("{MESSAGE_PREFIX}{message}")}))
        }
        "bridge.approval" => {
            let tool = input["tool"].as_str().ok_or("tool name required")?.trim();
            match (input["kind"].as_str(), tool) {
                (Some("ask_user"), "ask_user") => Ok(json!(true)),
                (Some("approval" | "tool_approval"), name)
                    if !name.is_empty() && name != "ask_user" =>
                {
                    Ok(json!(false))
                }
                _ => Err("unknown approval type"),
            }
        }
        "bridge.decision" => {
            let action = match (
                input["approved"].as_bool(),
                input["question"].as_bool(),
                input["answered"].as_bool(),
            ) {
                (Some(true), Some(false), Some(false)) => "approve_once",
                (Some(true), Some(true), Some(true)) => "answer",
                _ => "deny",
            };
            Ok(json!(action))
        }
        "bridge.finish" => {
            let status = match input["reason"].as_str() {
                Some("completed") if input["has_text"] == true => "completed",
                Some("aborted") => "cancelled",
                Some("error" | "refusal" | "max_steps") => "failed",
                _ => "unknown",
            };
            Ok(json!(status))
        }
        _ => Err("unsupported Agent bridge operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_agent_targets_and_typed_approvals_can_be_dispatched() {
        let payload = json!({"target":"agent:default","message":"request"});
        assert_eq!(
            process("bridge.prepare", payload).unwrap(),
            json!({"preset_id":null,"message":"request"})
        );
        assert!(process(
            "bridge.prepare",
            json!({"target":"acp:default","message":"request"})
        )
        .is_err());
        assert!(process(
            "bridge.approval",
            json!({"kind":"tool_approval","tool":"ask_user"})
        )
        .is_err());
        let question = json!({"kind":"ask_user","tool":"ask_user"});
        assert_eq!(process("bridge.approval", question).unwrap(), true);
        assert_eq!(
            process(
                "bridge.decision",
                json!({"question":true,"approved":true,"answered":false})
            )
            .unwrap(),
            "deny"
        );
        assert_eq!(
            process(
                "bridge.decision",
                json!({"question":false,"approved":true,"answered":false})
            )
            .unwrap(),
            "approve_once"
        );
    }
}
