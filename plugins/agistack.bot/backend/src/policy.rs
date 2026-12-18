//! Compute the bounded tool-call contract, never an inferred user intent.
use agistack_bot_contracts::decisions::{contract, instruction};
use serde_json::{json, Value};

pub(crate) fn process(topic: &str, input: Value) -> Result<Value, &'static str> {
    match topic {
        "bot.receive" => {
            let (kind, id) = input["conversation_id"]
                .as_str()
                .and_then(|key| key.split_once(':'))
                .filter(|(kind, id)| matches!(*kind, "bot" | "room") && !id.is_empty())
                .ok_or("invalid conversation")?;
            Ok(json!([kind, id]))
        }
        "bot.execute" => {
            let observe = input["observe"].as_bool().ok_or("missing phase")?;
            let direct = input["direct"].as_bool().ok_or("missing task shape")?;
            let report = input["report"].as_bool().ok_or("missing report flag")?;
            let system = instruction(observe, direct || report);
            Ok(json!([system, contract(observe, direct)]))
        }
        "bot.route" => {
            let target = input["target"]
                .as_str()
                .ok_or("missing delegation target")?;
            let channel = if target.starts_with("acp:") {
                "bot.acp.v1"
            } else {
                "bot.agent.v1"
            };
            Ok(json!(channel))
        }
        _ => Err("unknown Bot policy"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn intake_and_task_contracts_are_selected_in_the_package() {
        assert_eq!(
            process("bot.receive", json!({"conversation_id":"room:sales"})).unwrap(),
            json!(["room", "sales"])
        );
        assert!(process("bot.receive", json!({"conversation_id":"admin:a"})).is_err());
        assert_eq!(
            process("bot.route", json!({"target":"acp:local"})).unwrap(),
            "bot.acp.v1"
        );
        for (observe, direct, action) in [
            (true, false, "steer"),
            (false, true, "answer"),
            (false, false, "delegate"),
        ] {
            let reply = process(
                "bot.execute",
                json!({"observe":observe,"direct":direct,"report":false}),
            )
            .unwrap();
            assert!(reply[0].as_str().is_some_and(|v| v.contains("bot_decide")));
            let actions = reply[1]["parameters"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap();
            assert!(actions.contains(&json!(action)));
            assert_eq!(actions.contains(&json!("tool")), !observe && !direct);
        }
    }
}
