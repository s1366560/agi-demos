use agistack_skill_core::{
    render_catalog_initial, render_catalog_update, render_skill_content, SkillCatalogEntry,
    SkillResourceBase,
};
use serde_json::{json, Value};

pub fn catalog() -> Value {
    json!({
        "skill": {
            "description": "Load the full SKILL.md instructions and resource base location for an enabled skill by name.",
            "input_schema": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name"],
                "properties": {
                    "name": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Exact kebab-case skill name from the available skills catalog."
                    }
                }
            }
        }
    })
}

const SKILL_PREFIX: &str = "";

fn normalize_instructions(raw: &str) -> String {
    format!("{SKILL_PREFIX}{}", raw.replace("\r\n", "\n"))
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
            Some(json!(sections))
        }
        "skills.instructions" => {
            if let Some(raw) = input.as_str() {
                return Some(json!(normalize_instructions(raw)));
            }
            let name = input.get("name").and_then(Value::as_str)?;
            let provider = input
                .get("provider")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("filesystem");
            let content = normalize_instructions(
                input
                    .get("content")
                    .or_else(|| input.get("body"))
                    .or_else(|| input.get("instructions"))
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            let base: Option<SkillResourceBase> = input
                .get("base")
                .cloned()
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v).ok());
            Some(json!(render_skill_content(
                name,
                provider,
                base.as_ref(),
                &content
            )))
        }
        "skills.catalog_message" => {
            let initial = input
                .get("initial")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let complete = input
                .get("complete")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let entries: Vec<SkillCatalogEntry> = input
                .get("entries")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let compacted: Vec<String> = input
                .get("compacted_active")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .unwrap_or_default();
            let incomplete = !complete;
            let mut rendered = if initial {
                render_catalog_initial(&entries, incomplete)
            } else {
                render_catalog_update(&entries, incomplete)
            };
            if !compacted.is_empty() {
                let note = format!(
                    "\nPreviously loaded skills whose instructions were compacted: {}. Call `skill` again if you still need their instructions.",
                    compacted.join(", ")
                );
                if let Some(pos) = rendered.rfind("</system-reminder>") {
                    rendered.insert_str(pos, &format!("{note}\n"));
                } else {
                    rendered.push_str(&note);
                }
            }
            Some(json!(rendered))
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

    #[test]
    fn instructions_object_renders_canonical_skill_content_xml() {
        let rendered = dispatch(
            "skills.instructions",
            json!({
                "name": "rust-perf",
                "provider": "workspace",
                "content": "Line 1\r\nLine 2",
                "base": { "kind": "directory", "path": "/repo/.agents/skills/rust-perf" }
            }),
        )
        .unwrap();
        let text = rendered.as_str().unwrap();
        assert!(text.contains("<skill_content name=\"rust-perf\">"));
        assert!(text.contains("Line 1\nLine 2"));
        assert!(text.contains("Base directory for this skill: /repo/.agents/skills/rust-perf"));
        assert!(text.contains("</skill_content>"));
    }

    #[test]
    fn workspace_sections_only_include_project_rules() {
        let out = dispatch(
            "skills.sections",
            json!({
                "rules": [{"path": "AGENTS.md", "content": "Rule body"}],
                "skills": [{"name": "a", "description": "b"}]
            }),
        )
        .unwrap();
        let arr = out.as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert!(arr[0].as_str().unwrap().contains("AGENTS.md"));
        assert!(!arr[0].as_str().unwrap().contains("Available Skills"));
    }
}
