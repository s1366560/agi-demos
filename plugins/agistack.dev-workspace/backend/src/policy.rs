//! The package handles terminal sizing, workspace selection and folder
//! presentation. Paths, session IDs, filesystem access and PTYs stay native.
use serde_json::{json, Value};

const DEFAULT_COLS: u16 = 100;

pub(crate) fn dispatch(op: &str, input: Value) -> Option<Value> {
    let args = input.as_object()?;
    match op {
        "terminal.size" => {
            if args.keys().any(|k| !matches!(k.as_str(), "cols" | "rows")) {
                return None;
            }
            let dim = |key: &str, default: u16| match args.get(key) {
                None | Some(Value::Null) => Some(default),
                Some(v) => u16::try_from(v.as_u64()?).ok(),
            };
            let cols = dim("cols", DEFAULT_COLS)?.clamp(20, 400);
            let rows = dim("rows", 28)?.clamp(5, 160);
            Some(json!({"cols":cols,"rows":rows}))
        }
        "workspace.selection" => {
            let size = input["size"].as_u64()?;
            let mut seen = std::collections::BTreeSet::new();
            let mut result = Vec::new();
            for handle in input["handles"].as_array()? {
                let index = handle.as_u64()?;
                if index >= size {
                    return None;
                }
                if seen.insert(index) {
                    result.push(index);
                }
            }
            (!result.is_empty()).then(|| json!(result))
        }
        "workspace.query" => {
            let limit = input["limit"].as_u64().unwrap_or(200).min(10_000);
            let show_hidden = matches!(input["show_hidden"].as_str(), Some("1" | "true" | "yes"));
            Some(json!({"limit":limit,"show_hidden":show_hidden}))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_policy_defaults_and_clamps_but_never_accepts_untrusted_commands() {
        let shape = |args| dispatch("terminal.size", args);
        assert_eq!(shape(json!({})), Some(json!({"cols":100,"rows":28})));
        assert_eq!(
            shape(json!({"cols":10,"rows":400})),
            Some(json!({"cols":20,"rows":160}))
        );
        assert!(shape(json!({"command":"bad"})).is_none());
    }

    #[test]
    fn folder_policy_preserves_selection_order_and_refuses_unknown_handles() {
        let select = |indices| dispatch("workspace.selection", json!({"handles":indices,"size":3}));
        assert_eq!(select(json!([1, 0, 1, 2])), Some(json!([1, 0, 2])));
        assert!(select(json!([3])).is_none());
        assert!(select(json!([])).is_none());
        assert!(dispatch("workspace.query", json!({"limit":32})).is_some());
    }
}
