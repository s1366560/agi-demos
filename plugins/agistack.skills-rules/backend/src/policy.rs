use serde_json::{json, Value};

const SKILL_PREFIX: &str = "";

pub fn catalog() -> Value {
    json!({
        "load_skill":{
            "description":"Load the full SKILL.md instructions and resource manifest for an enabled skill.",
            "input_schema":{"type":"object","additionalProperties":false,"required":["name"],
                "properties":{"name":{"type":"string","minLength":1}}}
        },
        "read_skill_resource":{
            "description":"Read a bundled reference file or script inside an enabled skill directory.",
            "input_schema":{"type":"object","additionalProperties":false,"required":["name","path"],
                "properties":{"name":{"type":"string","minLength":1},"path":{"type":"string","minLength":1}}}
        }
    })
}

pub fn dispatch(op: &str, input: Value) -> Option<Value> {
    match op {
        "skills.catalog" => Some(catalog()),
        "skills.sections" => {
            let mut sections = Vec::new();
            let rules = input["rules"].as_array()?;
            if !rules.is_empty() {
                let mut out = String::from("\n\n# Workspace Project Rules\n");
                for rule in rules {
                    out.push_str(&format!(
                        "\n## {}\n{}\n",
                        rule["path"].as_str()?,
                        rule["content"].as_str()?.trim()
                    ));
                }
                sections.push(out);
            }
            let enabled = input["skills"].as_array()?;
            if !enabled.is_empty() {
                let mut lines = vec![
                    "<system-reminder>".to_owned(),
                    "Available Skills (call `load_skill` to read full instructions when relevant):"
                        .to_owned(),
                ];
                for s in enabled {
                    lines.push(format!(
                        "- {}: {}",
                        s["name"].as_str()?,
                        s["description"].as_str()?
                    ));
                }
                lines.push("</system-reminder>".to_owned());
                sections.push(lines.join("\n"));
            }
            Some(json!(sections))
        }
        "skills.instructions" => {
            let instructions = format!("{SKILL_PREFIX}{}", input.as_str()?);
            Some(json!(instructions.replace("\r\n", "\n")))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instructions_normalize_windows_newlines_and_preserve_markdown_indentation() {
        assert_eq!(
            dispatch("skills.instructions", json!("Review  \r\n\t- totals")),
            Some(json!("Review  \n\t- totals"))
        );
    }
}
