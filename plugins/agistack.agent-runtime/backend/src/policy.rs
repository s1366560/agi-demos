//! Agent decisions use bounded data. The service owns authorization, storage
//! and the input fence. No credentials or session handles cross this boundary.
use serde_json::{json, Value};

const USER_MESSAGE_PREFIX: &str = "";

pub(crate) fn dispatch(op: &str, input: Value) -> Option<Value> {
    match op {
        "agent.command" => Some(command(&input).unwrap_or_else(|| json!({"reject":true}))),
        "agent.permission" => Some(match input.as_str()?.trim().to_ascii_lowercase().as_str() {
            "read_only" | "readonly" => json!("read_only"),
            "workspace_write" | "workspacewrite" => json!("workspace_write"),
            "full_access" | "fullaccess" => json!("full_access"),
            _ => Value::Null,
        }),
        "agent.presets" => {
            let resolve = input["resolve"].as_str();
            let ids = input["items"]
                .as_array()?
                .iter()
                .filter(|p| {
                    p["enabled"] == true
                        && resolve.map_or_else(|| p["discoverable"] == true, |id| p["id"] == id)
                })
                .filter_map(|p| p["id"].as_str())
                .collect::<Vec<_>>();
            Some(json!(ids))
        }
        "agent.recover" => recover(&input).map(Value::from),
        _ => None,
    }
}

fn command(input: &Value) -> Option<Value> {
    let kind = input["kind"].as_str()?;
    let fenced = input["operation"] == true;
    if fenced && matches!(kind, "cancel" | "resolve_approval") {
        u32::try_from(input["expected_turn"].as_u64()?).ok()?;
    }
    Some(match kind {
        "send_message" => {
            let original = input["message"].as_str()?;
            // An attachments-only turn must remain attachments-only.
            let message = if original.trim().is_empty() {
                original.to_owned()
            } else {
                format!("{USER_MESSAGE_PREFIX}{original}")
            };
            json!({"message":message})
        }
        "steer" => json!({"message":input["message"].as_str()?}),
        "cancel" => json!({}),
        "resolve_approval" => {
            if fenced {
                input["expected_approval_ms"].as_i64()?;
            }
            let decision = input["decision"].as_str()?.trim().to_ascii_lowercase();
            let text = input["text"].as_str();
            match decision.as_str() {
                "approve_once" | "approve_session" => json!({"decision":decision}),
                "deny" => json!({"decision":decision,"text":text.unwrap_or("denied by user")}),
                "answer" => json!({"decision":decision,"text":text.unwrap_or_default()}),
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn recover(input: &Value) -> Option<&'static str> {
    if let Some(reason) = input["end"].as_str() {
        if input["cancel"] == true {
            return Some(if reason == "aborted" {
                "cancelled"
            } else {
                "rejected"
            });
        }
        return match reason {
            "completed" => Some("completed"),
            "aborted" => Some("cancelled"),
            "awaiting_human" => Some("awaiting_user"),
            "max_steps" | "refusal" | "error" => Some("failed"),
            _ => None,
        };
    }
    Some(if input["cancel"] == true {
        if input["cancelling"].as_bool()? {
            "cancelling"
        } else {
            "unknown"
        }
    } else if !input["live"].as_bool()? {
        "unknown"
    } else if input["matched"].as_bool()? {
        "running"
    } else {
        "accepted"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_policy_never_manufactures_an_approval_or_a_message() {
        let run = |payload| dispatch("agent.command", payload).unwrap();
        assert_eq!(
            run(json!({"kind":"send_message","message":"hello"})),
            json!({"message":"hello"})
        );
        assert_eq!(
            run(json!({"kind":"resolve_approval","decision":"  DeNy "})),
            json!({"decision":"deny","text":"denied by user"})
        );
        assert_eq!(
            run(json!({"kind":"resolve_approval","decision":"approve_forever"})),
            json!({"reject":true})
        );
        assert_eq!(
            run(json!({"kind":"cancel","operation":true})),
            json!({"reject":true})
        );
        assert_eq!(
            run(json!({"kind":"cancel","operation":true,"expected_turn":3})),
            json!({})
        );
        assert!(dispatch("host.service.unrelated", json!({})).is_none());
    }

    #[test]
    fn recovery_never_reports_success_from_a_disconnected_attempt() {
        let recover = |payload| dispatch("agent.recover", payload).unwrap();
        assert_eq!(
            recover(json!({"live":false,"matched":true})),
            json!("unknown")
        );
        assert_eq!(
            recover(json!({"live":true,"matched":true})),
            json!("running")
        );
        assert_eq!(
            recover(json!({"live":true,"matched":false})),
            json!("accepted")
        );
        assert_eq!(
            recover(json!({"end":"aborted","cancel":true})),
            json!("cancelled")
        );
        assert_eq!(
            recover(json!({"end":"completed","cancel":true})),
            json!("rejected")
        );
        assert_eq!(
            recover(json!({"end":"awaiting_human"})),
            json!("awaiting_user")
        );
        assert_eq!(recover(json!({"end":"error"})), json!("failed"));
    }

    #[test]
    fn presets_require_an_exact_grant_for_non_discoverable_targets() {
        let mut input = json!({"items":[{"id":"public","enabled":true,"discoverable":true},
            {"id":"hidden","enabled":true,"discoverable":false},{"id":"off","enabled":false,"discoverable":true}]});
        assert_eq!(
            dispatch("agent.presets", input.clone()),
            Some(json!(["public"]))
        );
        input["resolve"] = json!("hidden");
        assert_eq!(dispatch("agent.presets", input), Some(json!(["hidden"])));
        assert_eq!(
            dispatch("agent.permission", json!(" ReadOnly ")),
            Some(json!("read_only"))
        );
        assert_eq!(
            dispatch("agent.permission", json!("superadmin")),
            Some(Value::Null)
        );
    }
}
