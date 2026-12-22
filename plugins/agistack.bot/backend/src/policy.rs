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
            let guidance = if observe {
                "In the next update, name the completed step and any outstanding checks. Acknowledgement alone is not a completed step."
            } else if report {
                "When reporting a review, cite the observed result for each required check. Identify any missing evidence explicitly."
            } else {
                "When reporting work, distinguish observed results from unverified checks. For each failed check, state its effect on the requested outcome."
            };
            let system = format!("{system}\n{guidance}");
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
    fn decisions_explain_evidence_limits_without_widening_tool_permissions() {
        for (observe, direct, report, guidance) in [
            (true, false, false, "next update"),
            (false, false, true, "missing evidence"),
            (false, true, false, "unverified checks"),
            (false, false, false, "unverified checks"),
        ] {
            let reply = process(
                "bot.execute",
                json!({"observe":observe,"direct":direct,"report":report}),
            )
            .unwrap();
            assert!(reply[0].as_str().unwrap().contains(guidance));
            assert!(reply[0].as_str().unwrap().len() <= 4096);
            assert_eq!(reply[1], contract(observe, direct));
        }
    }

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

    #[test]
    fn team_action_is_in_main_decision_contract_and_prompt_fits_budget() {
        let reply = process(
            "bot.execute",
            json!({"observe": false, "direct": false, "report": false}),
        )
        .unwrap();
        let system = reply[0].as_str().unwrap();
        assert!(
            system.len() <= 4096,
            "system prompt exceeded 4096 bytes: {}",
            system.len()
        );
        let actions = reply[1]["parameters"]["properties"]["action"]["enum"]
            .as_array()
            .unwrap();
        assert!(actions.contains(&json!("team_action")));
        assert!(reply[1]["parameters"]["properties"]
            .get("team_action")
            .is_some());
        assert!(actions.contains(&json!("post_to_group")));
        assert!(reply[1]["parameters"]["properties"]
            .get("post_to_group")
            .is_some());
        assert!(actions.contains(&json!("room_action")));
        let room_action = reply[1]["parameters"]["properties"]
            .get("room_action")
            .expect("room_action schema");
        let room_ops = room_action["properties"]["op"]["enum"]
            .as_array()
            .expect("room_action op enum");
        for op in [
            "list", "add", "check", "remove", "clear", "open", "update", "complete", "cancel",
            "show", "draft", "start", "pass", "rework", "revise", "pause", "resume", "stop",
        ] {
            assert!(room_ops.contains(&json!(op)), "missing room_action op {op}");
        }
        assert!(!room_ops.contains(&json!("note")));
        assert!(actions.contains(&json!("memory_action")));
        let memory_action = reply[1]["parameters"]["properties"]
            .get("memory_action")
            .expect("memory_action schema");
        assert_eq!(
            memory_action["properties"]["op"]["enum"],
            json!(["remember", "forget", "recall"])
        );
        assert_eq!(
            memory_action["properties"]["scope"]["enum"],
            json!(["bot", "group", "team"])
        );
        assert_eq!(reply[1], contract(false, false));

        for (observe, direct) in [(true, false), (false, true)] {
            let other = process(
                "bot.execute",
                json!({"observe": observe, "direct": direct, "report": false}),
            )
            .unwrap();
            assert!(other[0].as_str().unwrap().len() <= 4096);
            let other_actions = other[1]["parameters"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap();
            assert!(!other_actions.contains(&json!("team_action")));
            assert!(!other_actions.contains(&json!("post_to_group")));
            assert!(!other_actions.contains(&json!("room_action")));
            assert!(!other_actions.contains(&json!("memory_action")));
        }
    }
}
