//! Select listing behavior without transferring app inventory, credentials
//! or operation arguments to the package.
use serde_json::Value;

const ORDER: &str = "displayName";

pub fn dispatch(operation: &str, input: Value) -> Option<Value> {
    (operation == "cua.list_order" && input.is_null()).then(|| Value::from(ORDER))
}
