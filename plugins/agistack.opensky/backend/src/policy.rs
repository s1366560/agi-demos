//! Pure Wasm32-clean Opensky policy engine: closed desktop batch validation,
//! strict explicit `/` protocol parsing, deterministic structural risk floors
//! with bidi/hidden-character escaping, workflow placeholder compilation/binding,
//! and non-overlapping numbered badge layout.

use std::fmt;

use agistack_opensky_contracts::{DesktopActionDto, OpenskyWorkflowStepDto};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub mod badges;
pub mod commands;
pub mod risk;
pub mod workflows;

#[cfg(test)]
mod tests;

pub use badges::{layout_numbered_badges, ControlRect, NumberedBadge, MAX_NUMBERED_BADGES};
pub use commands::{
    normalize_shortcut, parse_protocol_command, validate_desktop_batch, BrowserCommand,
    LearningCommand, LocalCommand, ValidatedBatch, MAX_BATCH_SIZE,
};
pub use risk::{
    classify_risk, escape_hidden_chars, higher_risk_cost, structural_risk_floor, RiskContext,
    RiskCost, RiskVerdict, StructuralRiskFloor,
};
pub use workflows::{bind_workflow_placeholders, compile_workflow_step};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum PolicyError {
    InvalidBatchSize { count: usize, max: usize },
    UnsupportedAction { index: usize, action: String },
    MissingEffect { index: usize },
    CoordinateOutOfBounds { index: usize, field: String },
    InvalidArgument { index: usize, reason: String },
    InvalidWorkflowStep { reason: String },
    MissingWorkflowVariable { name: String },
    InvalidWorkflowVariable { name: String, reason: String },
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBatchSize { count, max } => {
                write!(f, "batch size {count} out of bounds (expected 1..={max})")
            }
            Self::UnsupportedAction { index, action } => {
                write!(f, "step {index} uses unsupported action '{action}'")
            }
            Self::MissingEffect { index } => {
                write!(f, "step {index} requires a non-empty effect")
            }
            Self::CoordinateOutOfBounds { index, field } => {
                write!(
                    f,
                    "step {index} coordinate '{field}' must be finite and within 0..=1000"
                )
            }
            Self::InvalidArgument { index, reason } => {
                write!(f, "step {index} has invalid argument: {reason}")
            }
            Self::InvalidWorkflowStep { reason } => {
                write!(f, "invalid workflow step: {reason}")
            }
            Self::MissingWorkflowVariable { name } => {
                write!(f, "missing required workflow variable '{name}'")
            }
            Self::InvalidWorkflowVariable { name, reason } => {
                write!(f, "invalid workflow variable '{name}': {reason}")
            }
        }
    }
}

impl std::error::Error for PolicyError {}

/// Import-free guest policy dispatcher wired to `service_adapter!`.
pub fn dispatch(operation: &str, input: Value) -> Option<Value> {
    match operation {
        "opensky.validate_batch" => {
            let batch: Vec<DesktopActionDto> = serde_json::from_value(input).ok()?;
            match validate_desktop_batch(&batch) {
                Ok(validated) => {
                    serde_json::to_value(json!({ "ok": true, "batch": validated })).ok()
                }
                Err(err) => serde_json::to_value(json!({ "ok": false, "error": err })).ok(),
            }
        }
        "opensky.parse_command" => {
            let text = input.get("text")?.as_str()?;
            serde_json::to_value(parse_protocol_command(text)).ok()
        }
        "opensky.classify_risk" => {
            let action: DesktopActionDto =
                serde_json::from_value(input.get("action")?.clone()).ok()?;
            let ctx: RiskContext = input
                .get("context")
                .cloned()
                .map(serde_json::from_value)
                .transpose()
                .ok()?
                .unwrap_or_default();
            serde_json::to_value(classify_risk(&action, &ctx)).ok()
        }
        "opensky.compile_workflow_step" => {
            let line = input.get("line")?.as_str()?;
            let allow_states = input
                .get("allow_states")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            match compile_workflow_step(line, allow_states) {
                Ok(step) => serde_json::to_value(json!({ "ok": true, "step": step })).ok(),
                Err(err) => serde_json::to_value(json!({ "ok": false, "error": err })).ok(),
            }
        }
        "opensky.bind_workflow" => {
            let steps: Vec<OpenskyWorkflowStepDto> =
                serde_json::from_value(input.get("steps")?.clone()).ok()?;
            let vars = serde_json::from_value(input.get("variables")?.clone()).ok()?;
            match bind_workflow_placeholders(&steps, &vars) {
                Ok(bound) => serde_json::to_value(json!({ "ok": true, "steps": bound })).ok(),
                Err(err) => serde_json::to_value(json!({ "ok": false, "error": err })).ok(),
            }
        }
        "opensky.layout_badges" => {
            let controls: Vec<ControlRect> =
                serde_json::from_value(input.get("controls")?.clone()).ok()?;
            let max_count = input
                .get("max_count")
                .and_then(Value::as_u64)
                .map(|n| n.min(MAX_NUMBERED_BADGES as u64) as usize)
                .unwrap_or(MAX_NUMBERED_BADGES);
            serde_json::to_value(layout_numbered_badges(&controls, max_count)).ok()
        }
        _ => None,
    }
}
