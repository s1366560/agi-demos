//! Portable body normalization, indexing plan and model distillation recipe.
//! The package never chooses an owner, ID, revision, project or storage key.
use agistack_memory_graph_contracts::DistillPlan;
use serde_json::{json, Value};

const TITLE_PREFIX: &str = "";

pub(crate) fn dispatch(op: &str, input: Value) -> Option<Value> {
    match op {
        "memory.prepare" => {
            let args = input.as_object()?;
            if args
                .keys()
                .any(|k| !matches!(k.as_str(), "title" | "content" | "tags"))
            {
                return None;
            }
            let title = input["title"].as_str()?.trim();
            // Titles appear in single-line navigation. Keep spacing within each line.
            let title = title
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let content = input["content"].as_str()?.trim();
            let mut tags = Vec::new();
            if let Some(list) = args.get("tags") {
                let mut seen = std::collections::BTreeSet::new();
                for tag in list.as_array()? {
                    let text = tag.as_str()?.trim();
                    if !text.is_empty() && seen.insert(text) {
                        tags.push(text);
                    }
                }
            }
            if title.is_empty() || content.is_empty() {
                return None;
            }
            Some(
                json!({"title":format!("{TITLE_PREFIX}{title}"),"content":content,"tags":tags,"index_fields":["title","content"]}),
            )
        }
        "memory.list" => {
            let limit = input["limit"].as_u64().unwrap_or(50).clamp(1, 500);
            Some(json!({"limit":limit}))
        }
        "memory.distill" => Some(json!(DistillPlan::default())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guest_derives_index_text_from_the_authorized_body_only() {
        let result = dispatch(
            "memory.prepare",
            json!({"title":" A ","content":" B ","tags":["one"," one ","two"]}),
        )
        .unwrap();
        assert_eq!(
            result,
            json!({"title":"A","content":"B","tags":["one","two"],"index_fields":["title","content"]})
        );
        assert!(dispatch(
            "memory.prepare",
            json!({"title":"A","content":"B","project_id":"other"})
        )
        .is_none());
        assert!(dispatch("memory.prepare", json!({"title":" ","content":"B"})).is_none());
        assert_eq!(
            dispatch("memory.list", json!({"limit":700})).unwrap()["limit"],
            500
        );
        let note = dispatch(
            "memory.prepare",
            json!({"title":" Daily  check\r\n  \n review ", "content":"one\ntwo"}),
        )
        .unwrap();
        assert_eq!(note["title"], "Daily  check review");
        assert_eq!(note["content"], "one\ntwo");
        let plan: DistillPlan =
            serde_json::from_value(dispatch("memory.distill", json!({})).unwrap()).unwrap();
        assert!(plan.valid());
    }
}
