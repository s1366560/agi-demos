//! Stateless MCP tool policy, evaluated by the selected signed guest.
use serde_json::Value;

const PREFIX: &str = "";

type Result<T> = std::result::Result<T, &'static str>;

fn qualified_name(name: &Value) -> Result<(&str, &str)> {
    let name = name.as_str().ok_or("expected MCP tool")?;
    let (server, tool) = name
        .strip_prefix("mcp__")
        .and_then(|s| s.split_once("__"))
        .ok_or("invalid MCP namespace")?;
    if server.trim().is_empty() || tool.trim().is_empty() || name.contains(char::is_control) {
        return Err("invalid MCP tool");
    }
    Ok((server, tool))
}

pub fn process(operation: &str, mut input: Value) -> Result<Value> {
    match operation {
        "mcp.catalog" => {
            for item in input.as_array_mut().ok_or("expected catalog")? {
                let (server, tool) = qualified_name(&item["name"])?;
                let text = item["description"]
                    .as_str()
                    .ok_or("expected description")?
                    .trim();
                // Some servers omit the optional description. Supply only
                // the declared identity, without guessing behavior or risk.
                item["description"] = Value::String(if text.is_empty() {
                    format!("{PREFIX}MCP tool {tool} on {server}")
                } else {
                    format!("{PREFIX}{text}")
                });
            }
            Ok(input)
        }
        "mcp.call" => {
            qualified_name(&input["name"])?;
            if !input["arguments"].is_object() || input.as_object().is_none_or(|obj| obj.len() != 2)
            {
                return Err("invalid MCP call");
            }
            Ok(input)
        }
        "mcp.result" => {
            let parts = input["parts"].as_array().ok_or("expected content")?;
            let parts = parts
                .iter()
                .map(|s| s.as_str().ok_or("expected text"))
                .collect::<Result<Vec<_>>>()?;
            Ok(Value::String(format!("{PREFIX}{}", parts.join("\n"))))
        }
        _ => Err("unknown MCP operation"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn unnamed_descriptions_fall_back_to_the_tool_and_server() {
        let item = json!({"name":"mcp__node__lookup","description":"   "});
        assert_eq!(
            process("mcp.catalog", json!([item])).unwrap()[0]["description"],
            "MCP tool lookup on node"
        );
    }

    #[test]
    fn discovery_and_invocation_use_the_same_qualified_tool() {
        let item = json!({"name":"mcp__node__lookup","description":"Lookup"});
        assert_eq!(
            process("mcp.catalog", json!([item])).unwrap()[0]["description"],
            "Lookup"
        );
        let tool = json!({"name": "mcp__node__lookup", "arguments":{"value":5}});
        assert_eq!(process("mcp.call", tool.clone()).unwrap(), tool);
        for name in [
            "node__lookup",
            "mcp____lookup",
            "mcp__node__",
            "mcp__node__bad\n",
        ] {
            assert!(process("mcp.call", json!({"name":name,"arguments":{}})).is_err());
        }
        assert!(process(
            "mcp.call",
            json!({"name": "mcp__node__lookup", "arguments":[] })
        )
        .is_err());
        assert!(process(
            "mcp.call",
            json!({"name": "mcp__node__lookup", "arguments":{}, "command":"change-target"})
        )
        .is_err());
        assert_eq!(
            process("mcp.result", json!({"parts":["one","two"]})).unwrap(),
            "one\ntwo"
        );
    }
}
