//! Portable run policy. Workflow inputs are data and never change executable
//! source, preset IDs, tool grants or the structure of the registered steps.
use agistack_workflows_contracts::{WorkflowDefinition, WorkflowStep};
use serde_json::{json, Value};
use std::collections::BTreeMap;

const AGENT_PREFIX: &str = "";
const MAX_PROMPT_BYTES: usize = 256 * 1024;

pub fn process(op: &str, value: Value) -> Result<Value, &'static str> {
    evaluate(op, value, AGENT_PREFIX)
}

pub fn evaluate(op: &str, mut value: Value, prefix: &str) -> Result<Value, &'static str> {
    match op {
        "workflow.prepare" => {
            let mut def: WorkflowDefinition = serde_json::from_value(value["definition"].take())
                .map_err(|_| "invalid workflow definition")?;
            let input = serde_json::from_value(value["input"].take())
                .map_err(|_| "invalid workflow input")?;
            let mut program = Program {
                input,
                prefix,
                remaining: 256,
                available: MAX_PROMPT_BYTES,
            };
            if def.id.trim().is_empty() || !program.resolve(&mut def.steps, 0) {
                return Ok(Value::Null);
            }
            Ok(json!(def))
        }
        "workflow.decision" => {
            let approved = value["approve"].as_bool().ok_or("missing decision")?;
            let status = if !approved {
                "rejected"
            } else if value["siblings"] == true {
                "awaiting_approval"
            } else if value["more"] == true {
                "running"
            } else {
                "completed"
            };
            Ok(json!({"gate":if approved {"completed"} else {"rejected"},"status":status}))
        }
        "workflow.advance" => {
            let states = value["states"].as_array().ok_or("missing results")?;
            let status = [
                "failed",
                "cancelled",
                "rejected",
                "resumable",
                "awaiting_approval",
            ]
            .into_iter()
            .find(|s| states.iter().any(|v| v == *s))
            .unwrap_or(if value["more"] == true {
                "running"
            } else {
                "completed"
            });
            Ok(json!(status))
        }
        _ => Err("unknown workflow operation"),
    }
}

struct Program<'a> {
    input: BTreeMap<String, Value>,
    prefix: &'a str,
    remaining: usize,
    available: usize,
}

impl Program<'_> {
    fn resolve(&mut self, steps: &mut [WorkflowStep], depth: usize) -> bool {
        if (depth > 0 && steps.is_empty()) || depth > 12 {
            return false;
        }
        for step in steps {
            let id = match step {
                WorkflowStep::Parallel { id, branches } => {
                    if !self.resolve(branches, depth + 1) {
                        return false;
                    }
                    id
                }
                WorkflowStep::ApprovalGate { id, prompt } => {
                    if !self.expand(prompt, "") {
                        return false;
                    }
                    id
                }
                WorkflowStep::AgentPrompt { id, prompt, .. } => {
                    if !self.expand(prompt, self.prefix) {
                        return false;
                    }
                    id
                }
                WorkflowStep::PtcScript { id, .. } => id,
            };
            if id.trim().is_empty() || self.remaining == 0 {
                return false;
            }
            self.remaining -= 1;
        }
        true
    }

    // One pass: a value containing another placeholder remains literal.
    fn expand(&mut self, prompt: &mut String, prefix: &str) -> bool {
        let mut rendered = prefix.to_owned();
        let mut rest = prompt.as_str();
        while let Some((text, token)) = rest.split_once("{{input.") {
            let Some((key, tail)) = token.split_once("}}") else {
                return false;
            };
            // Literal keys containing dots predate nested object lookups.
            let Some(value) = self.input.get(key).or_else(|| {
                let mut path = key.split('.');
                let root = self.input.get(path.next()?)?;
                path.try_fold(root, |item, part| item.as_object()?.get(part))
            }) else {
                return false;
            };
            rendered.push_str(text);
            if let Some(v) = value.as_str() {
                rendered.push_str(v);
            } else {
                rendered.push_str(&value.to_string());
            }
            if rendered.len() > self.available {
                return false;
            }
            rest = tail;
        }
        rendered.push_str(rest);
        let Some(available) = self.available.checked_sub(rendered.len()) else {
            return false;
        };
        self.available = available;
        *prompt = rendered;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_gate_labels_remain_legal_and_are_not_approval_ids() {
        let gate = json!({"id":"confirm","kind":"approval_gate","prompt":"Approve?"});
        let request = json!({"input":{},"definition":{
            "id":"gates","name":"Repeat","steps":[gate,gate]
        }});
        assert_eq!(
            process("workflow.prepare", request.clone()).unwrap()["steps"],
            request["definition"]["steps"]
        );
    }

    #[test]
    fn nested_inputs_respect_literal_keys_and_do_not_expand_twice() {
        let mut request = json!({"input":{"project":{"name":"{{input.x}}"},"x":"secret"},
        "definition":{"id":"check","name":"test","steps":[
            {"kind":"approval_gate","id":"review","prompt":"Check {{input.project.name}}?"}
        ]}});
        let prompt =
            |value| process("workflow.prepare", value).unwrap()["steps"][0]["prompt"].clone();
        assert_eq!(prompt(request.clone()), "Check {{input.x}}?");
        request["input"]["project.name"] = json!("literal");
        assert_eq!(prompt(request), "Check literal?");
    }

    #[test]
    fn inputs_are_single_pass_data_and_never_executable_source_or_capabilities() {
        let mut value = json!({"input":{"q":"{{input.x}}","x":"secret"},"definition":{
            "id":"workflow","name":"test","steps":[
                {"kind":"agent","id":"a","prompt":"ask {{input.q}}","preset_id":"{{input.q}}"},
                {"kind":"ptc","id":"b","source":"{{input.q}}","allowed_tools":["{{input.q}}"]}
            ]
        }});
        let result = process("workflow.prepare", value.clone()).unwrap();
        assert_eq!(result["steps"][0]["prompt"], "ask {{input.x}}");
        assert_eq!(result["steps"][0]["preset_id"], "{{input.q}}");
        assert_eq!(result["steps"][1]["source"], "{{input.q}}");
        assert_eq!(result["steps"][1]["allowed_tools"], json!(["{{input.q}}"]));
        value["input"] = json!({});
        assert_eq!(process("workflow.prepare", value).unwrap(), Value::Null);
    }
}
