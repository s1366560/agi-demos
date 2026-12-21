//! Select listing behavior without transferring app inventory, credentials
//! or operation arguments to the package.
use serde_json::Value;

// Application IDs remain stable when the desktop language changes.
const ORDER: &str = "id";

pub fn dispatch(operation: &str, input: Value) -> Option<Value> {
    (operation == "cua.list_order" && input.is_null()).then(|| Value::from(ORDER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_uses_stable_ids_without_access_to_app_metadata() {
        assert_eq!(
            dispatch("cua.list_order", Value::Null),
            Some(Value::from("id"))
        );
        assert!(dispatch("cua.list_order", Value::from("app")).is_none());
        assert!(dispatch("cua.input", Value::Null).is_none());
    }
}
