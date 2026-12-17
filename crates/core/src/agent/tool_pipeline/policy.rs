//! Plugin policies cannot synthesize a successful tool result. Only the
//! approval port can complete an Ask, and old denials always take precedence.
use super::PreToolDecision;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ToolPolicyDecision {
    Allow {},
    Deny { code: String, reason: String },
    Ask { reason: String },
}

impl ToolPolicyDecision {
    pub fn from_response(reply: &Value) -> PreToolDecision {
        let invalid = || PreToolDecision::Deny {
            code: "INVALID_POLICY_RESPONSE".into(),
            reason: "tool policy returned an invalid decision".into(),
        };
        if let Some(reason) = reply
            .get("denied_reason")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            return PreToolDecision::Deny {
                code: reply["denied_code"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("PLUGIN_POLICY_DENIED")
                    .into(),
                reason: reason.into(),
            };
        }
        if reply.get("denied_reason").is_some_and(|v| !v.is_null())
            || reply.get("denied").is_some_and(|v| v != false)
            || reply.get("denied_code").is_some_and(|v| !v.is_null())
        {
            return invalid();
        }
        let Some(value) = reply.get("decision") else {
            return if reply.get("denied_reason") == Some(&Value::Null) {
                PreToolDecision::Allow
            } else {
                invalid()
            };
        };
        match serde_json::from_value::<Self>(value.clone()) {
            Ok(Self::Allow {}) => PreToolDecision::Allow,
            Ok(Self::Deny { code, reason })
                if !code.trim().is_empty() && !reason.trim().is_empty() =>
            {
                PreToolDecision::Deny { code, reason }
            }
            Ok(Self::Ask { reason }) if !reason.trim().is_empty() => {
                PreToolDecision::Ask { reason }
            }
            _ => invalid(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn policy_requires_an_explicit_unambiguous_result() {
        for response in [
            json!({}),
            json!({"denied_reason":null,"denied":true}),
            json!({"denied_reason":null,"decision":{"kind":"unknown"}}),
            json!({"decision":{"kind":"allow","output":"spoofed"}}),
            json!({"decision":{"kind":"allow"},"denied_reason":"blocked"}),
            json!({"decision":{"kind":"ask","reason":""}}),
            json!({"decision":{"kind":"deny","code":"NO","reason":"blocked"}}),
        ] {
            assert!(matches!(
                ToolPolicyDecision::from_response(&response),
                PreToolDecision::Deny { .. }
            ));
        }
        assert_eq!(
            ToolPolicyDecision::from_response(&json!({"denied_reason":null})),
            PreToolDecision::Allow
        );
        assert_eq!(
            ToolPolicyDecision::from_response(&json!({"decision":{"kind":"allow"}})),
            PreToolDecision::Allow
        );
        assert_eq!(
            ToolPolicyDecision::from_response(
                &json!({"decision":{"kind":"ask","reason":"confirm"}})
            ),
            PreToolDecision::Ask {
                reason: "confirm".into()
            }
        );
    }
}
