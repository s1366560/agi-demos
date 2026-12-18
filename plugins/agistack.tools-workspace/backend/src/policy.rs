//! Portable catalog, argument defaults and result presentation. Delegating
//! a formatting decision never gives a package credentials or write access.
use agistack_tools_workspace_contracts::definition;
use serde_json::{json, Value};

const READ_PREFIX: &str = "";

pub(crate) fn dispatch(op: &str, input: Value) -> Option<Value> {
    match op {
        "tools.catalog" => {
            let definitions = input
                .as_array()?
                .iter()
                .map(|name| {
                    let name = name.as_str()?;
                    let (description, input_schema) = definition(name)?;
                    Some(json!({"name":name,"description":description,"input_schema":input_schema}))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(Value::Array(definitions))
        }
        "tools.plan" => {
            let name = input["name"].as_str()?;
            let (_, schema) = definition(name)?;
            let mut defaults = serde_json::Map::new();
            for (key, field) in schema["properties"].as_object()? {
                if let Some(value) = field.get("default") {
                    if input["provided"]
                        .as_array()
                        .is_none_or(|keys| !keys.iter().any(|k| k == key))
                    {
                        defaults.insert(key.to_string(), value.clone());
                    }
                }
            }
            let prefix = if name == "read" { READ_PREFIX } else { "" };
            Some(json!({"defaults":defaults,"content_prefix":prefix}))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_selects_tool_definitions_and_never_advertises_extra_authority() {
        let defs = dispatch("tools.catalog", json!(["read", "write"])).unwrap();
        assert_eq!(defs.as_array().unwrap().len(), 2);
        assert_eq!(defs[0]["name"], "read");
        assert_eq!(
            defs[1]["input_schema"]["required"],
            json!(["path", "content"])
        );
        assert!(dispatch("tools.catalog", json!(["memory_save"])).is_none());
    }

    #[test]
    fn guest_applies_read_defaults_and_keeps_write_targets_opaque() {
        let plan = |name| dispatch("tools.plan", json!({"name":name})).unwrap();
        assert_eq!(plan("read")["defaults"]["limit_lines"], 400);
        assert_eq!(plan("read")["content_prefix"], "");
        assert_eq!(plan("write")["defaults"], json!({}));
        assert!(dispatch("tools.plan", json!({"name":"host.exec"})).is_none());
    }
}
