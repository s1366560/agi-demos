use agistack_ptc_wasm_contracts::run_code_definition;
use serde_json::{json, Value};

const OUTPUT_PREFIX: &str = "";

pub fn dispatch(op: &str, mut input: Value) -> Option<Value> {
    match op {
        "ptc.catalog" => {
            let definition = run_code_definition();
            Some(
                json!({"description":definition.description,"input_schema":definition.input_schema}),
            )
        }
        "ptc.prepare" => {
            let args = &input["arguments"];
            let source = args["source"].as_str().filter(|s| !s.trim().is_empty())?;
            Some(json!({"source":source,"input":args["input"],"tools":input["tools"]}))
        }
        "ptc.output" => {
            if let Some(text) = input.as_str() {
                input = Value::String(format!("{OUTPUT_PREFIX}{text}"));
            }
            Some(input)
        }
        _ => None,
    }
}
