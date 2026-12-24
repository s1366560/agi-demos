//! Closed desktop action batch validation, shortcut normalization, and
//! strict explicit `/` protocol command grammar.

use std::collections::BTreeMap;

use agistack_opensky_contracts::DesktopActionDto;
use serde::{Deserialize, Serialize};

use super::PolicyError;

mod local;

pub(crate) use local::is_allowlisted_open_target;
pub use local::parse_protocol_command;

pub const MAX_BATCH_SIZE: usize = 16;
pub(super) const MAX_TEXT_CHARS: usize = 5_000;
const MAX_EFFECT_CHARS: usize = 512;
pub(super) const MAX_LABEL_CHARS: usize = 500;
pub(super) const MAX_SCROLL_DELTA: i32 = 3_000;
const MAX_WAIT_MS: u64 = 15_000;
pub(super) const MAX_URL_BYTES: usize = 4_096;
pub(super) const MAX_BADGE_NUMBER: u32 = 48;

const CLOSED_ACTIONS: &[&str] = &[
    "click",
    "double_click",
    "right_click",
    "middle_click",
    "move",
    "drag",
    "scroll",
    "type",
    "press",
    "key_down",
    "key_up",
    "wait",
    "screenshot",
    "label",
    "zoom",
    "click_control",
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidatedBatch {
    pub actions: Vec<DesktopActionDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BrowserCommand {
    Open {
        url: String,
    },
    Click {
        name: String,
        scope: Option<String>,
    },
    Type {
        name: String,
        text: String,
        scope: Option<String>,
    },
    Select {
        name: String,
        option: String,
        scope: Option<String>,
    },
    Close,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LearningCommand {
    Learn { name: String },
    Review,
    Cancel,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", content = "payload", rename_all = "snake_case")]
pub enum LocalCommand {
    Open {
        target: String,
    },
    Scroll {
        dy: i32,
    },
    Click,
    DoubleClick,
    RightClick,
    Type {
        text: String,
    },
    Press {
        chord: String,
    },
    Label {
        text: String,
        x: f64,
        y: f64,
    },
    ShowNumbers,
    ClickNumber {
        number: u32,
    },
    HideNumbers,
    Screenshot,
    CopyRegion {
        x: f64,
        y: f64,
        w: f64,
        h: f64,
    },
    Record {
        seconds: u8,
    },
    UseThisWindow,
    CheckMyComputer,
    OpenBar,
    CloseBar,
    ToggleBar,
    Browser(BrowserCommand),
    Learning(LearningCommand),
    RunWorkflow {
        target: String,
        variables: BTreeMap<String, String>,
    },
    Stop,
}

pub(super) fn alias_key(part: &str) -> &str {
    match part {
        "control" | "ctl" => "ctrl",
        "cmd" | "command" => "primary",
        "win" | "windows" | "super" | "os" | "gui" => "meta",
        "option" | "opt" => "alt",
        "return" | "cr" => "enter",
        "esc" => "escape",
        "del" => "delete",
        "bs" => "backspace",
        "spacebar" | "space bar" => "space",
        "arrowup" | "arrow_up" | "arrow up" => "up",
        "arrowdown" | "arrow_down" | "arrow down" => "down",
        "arrowleft" | "arrow_left" | "arrow left" => "left",
        "arrowright" | "arrow_right" | "arrow right" => "right",
        "pgup" | "page_up" | "page up" | "prior" => "pageup",
        "pgdn" | "page_down" | "page down" | "next" => "pagedown",
        "equal" | "equals" => "=",
        "minus" | "dash" | "hyphen" => "-",
        "comma" => ",",
        "period" | "dot" => ".",
        "slash" | "forwardslash" => "/",
        "bracketleft" | "leftbracket" => "[",
        "bracketright" | "rightbracket" => "]",
        other => other,
    }
}

pub(super) fn collapse_spaces(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Normalize a key or modifier chord onto canonical tokens (`primary+l`, `ctrl+shift+tab`).
pub fn normalize_shortcut(raw: &str) -> String {
    let lowered = collapse_spaces(&raw.trim().to_ascii_lowercase());
    lowered
        .split('+')
        .map(|segment| alias_key(segment.trim()))
        .collect::<Vec<_>>()
        .join("+")
}

pub(crate) fn is_modifier(token: &str) -> bool {
    matches!(token, "primary" | "ctrl" | "alt" | "shift" | "meta")
}

fn is_valid_single_key(token: &str) -> bool {
    if token.len() == 1 {
        let b = token.as_bytes()[0];
        return b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || matches!(b, b',' | b'.' | b'/' | b'=' | b'[' | b']' | b'-');
    }
    matches!(
        token,
        "space"
            | "enter"
            | "tab"
            | "escape"
            | "backspace"
            | "delete"
            | "home"
            | "end"
            | "left"
            | "right"
            | "up"
            | "down"
            | "pageup"
            | "pagedown"
            | "f1"
            | "f2"
            | "f3"
            | "f4"
            | "f5"
            | "f6"
            | "f7"
            | "f8"
            | "f9"
            | "f10"
            | "f11"
            | "f12"
    )
}

pub(crate) fn is_valid_chord(chord: &str) -> bool {
    let parts: Vec<&str> = chord.split('+').collect();
    if parts.is_empty() || parts.len() > 5 {
        return false;
    }
    let Some((&key, modifiers)) = parts.split_last() else {
        return false;
    };
    is_valid_single_key(key) && modifiers.iter().all(|m| is_modifier(m))
}

fn check_coord(val: f64, index: usize, field: &str) -> Result<(), PolicyError> {
    if val.is_finite() && (0.0..=1000.0).contains(&val) {
        Ok(())
    } else {
        Err(PolicyError::CoordinateOutOfBounds {
            index,
            field: field.to_string(),
        })
    }
}

fn require_coord(val: Option<f64>, index: usize, field: &str) -> Result<f64, PolicyError> {
    let n = val.ok_or_else(|| PolicyError::CoordinateOutOfBounds {
        index,
        field: field.to_string(),
    })?;
    check_coord(n, index, field)?;
    Ok(n)
}

fn check_region(step: &DesktopActionDto, index: usize) -> Result<(), PolicyError> {
    let x = require_coord(step.x, index, "x")?;
    let y = require_coord(step.y, index, "y")?;
    let w = step.w.ok_or_else(|| PolicyError::CoordinateOutOfBounds {
        index,
        field: "w".into(),
    })?;
    let h = step.h.ok_or_else(|| PolicyError::CoordinateOutOfBounds {
        index,
        field: "h".into(),
    })?;
    if !w.is_finite() || w <= 0.0 || x + w > 1000.0 {
        return Err(PolicyError::CoordinateOutOfBounds {
            index,
            field: "w".into(),
        });
    }
    if !h.is_finite() || h <= 0.0 || y + h > 1000.0 {
        return Err(PolicyError::CoordinateOutOfBounds {
            index,
            field: "h".into(),
        });
    }
    Ok(())
}

fn validate_optional_point(action: &DesktopActionDto, index: usize) -> Result<(), PolicyError> {
    match (action.x, action.y) {
        (Some(x), Some(y)) => {
            check_coord(x, index, "x")?;
            check_coord(y, index, "y")
        }
        (None, None) => Ok(()),
        (Some(_), None) => Err(PolicyError::CoordinateOutOfBounds {
            index,
            field: "y".into(),
        }),
        (None, Some(_)) => Err(PolicyError::CoordinateOutOfBounds {
            index,
            field: "x".into(),
        }),
    }
}

fn is_valid_control_ref(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Validate a closed-set desktop model batch (14 + 2 actions, max 16 steps,
/// mandatory non-empty `effect`, `0..=1000` normalized coordinates, zero shell).
pub fn validate_desktop_batch(batch: &[DesktopActionDto]) -> Result<ValidatedBatch, PolicyError> {
    if batch.is_empty() || batch.len() > MAX_BATCH_SIZE {
        return Err(PolicyError::InvalidBatchSize {
            count: batch.len(),
            max: MAX_BATCH_SIZE,
        });
    }

    let mut normalized = Vec::with_capacity(batch.len());
    for (index, raw) in batch.iter().enumerate() {
        let kind = raw.action.trim().to_ascii_lowercase();
        if !CLOSED_ACTIONS.contains(&kind.as_str()) {
            return Err(PolicyError::UnsupportedAction {
                index,
                action: raw.action.clone(),
            });
        }
        let effect_trimmed = raw.effect.trim();
        if effect_trimmed.is_empty() {
            return Err(PolicyError::MissingEffect { index });
        }
        if effect_trimmed.chars().count() > MAX_EFFECT_CHARS {
            return Err(PolicyError::InvalidArgument {
                index,
                reason: "effect exceeds maximum length".into(),
            });
        }

        let mut step = raw.clone();
        step.action = kind.clone();
        step.effect = effect_trimmed.to_string();

        match kind.as_str() {
            "click" | "double_click" | "right_click" | "middle_click" => {
                validate_optional_point(&step, index)?;
            }
            "move" => {
                require_coord(step.x, index, "x")?;
                require_coord(step.y, index, "y")?;
            }
            "drag" => {
                require_coord(step.x, index, "x")?;
                require_coord(step.y, index, "y")?;
                require_coord(step.to_x, index, "to_x")?;
                require_coord(step.to_y, index, "to_y")?;
            }
            "scroll" => {
                validate_optional_point(&step, index)?;
                let dx = step.dx.unwrap_or(0);
                let dy = step.dy.unwrap_or(0);
                if (step.dx.is_none() && step.dy.is_none()) || (dx == 0 && dy == 0) {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "scroll requires non-zero dx or dy".into(),
                    });
                }
                if !(-MAX_SCROLL_DELTA..=MAX_SCROLL_DELTA).contains(&dx)
                    || !(-MAX_SCROLL_DELTA..=MAX_SCROLL_DELTA).contains(&dy)
                {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "scroll delta must be within -3000..=3000".into(),
                    });
                }
            }
            "type" => {
                if step.x.is_some() || step.y.is_some() {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "keyboard actions must not specify x/y coordinates".into(),
                    });
                }
                let text = step.text.as_deref().unwrap_or("");
                if text.is_empty() || text.chars().count() > MAX_TEXT_CHARS {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "type requires 1..=5000 characters".into(),
                    });
                }
            }
            "press" => {
                if step.x.is_some() || step.y.is_some() {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "keyboard actions must not specify x/y coordinates".into(),
                    });
                }
                let text = step.text.as_deref().unwrap_or("");
                let chord = normalize_shortcut(text);
                if !is_valid_chord(&chord) {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: format!("unsupported shortcut '{text}'"),
                    });
                }
                step.text = Some(chord);
            }
            "key_down" | "key_up" => {
                if step.x.is_some() || step.y.is_some() {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "keyboard actions must not specify x/y coordinates".into(),
                    });
                }
                let text = step.text.as_deref().unwrap_or("");
                let token = normalize_shortcut(text);
                if token.contains('+') || (!is_modifier(&token) && !is_valid_single_key(&token)) {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: format!("unsupported single key '{text}'"),
                    });
                }
                step.text = Some(token);
            }
            "wait" => {
                if let Some(ms) = step.duration_ms {
                    if ms > MAX_WAIT_MS {
                        return Err(PolicyError::InvalidArgument {
                            index,
                            reason: "wait duration exceeds 15000ms".into(),
                        });
                    }
                }
            }
            "screenshot" => {
                if step.x.is_some() || step.y.is_some() || step.w.is_some() || step.h.is_some() {
                    check_region(&step, index)?;
                }
            }
            "label" => {
                let text = step.text.as_deref().unwrap_or("").trim();
                if text.is_empty() || text.chars().count() > MAX_LABEL_CHARS {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "label requires 1..=500 characters".into(),
                    });
                }
                require_coord(step.x, index, "x")?;
                require_coord(step.y, index, "y")?;
            }
            "zoom" => {
                check_region(&step, index)?;
            }
            "click_control" => {
                let control_ref = step.control_ref.as_deref().unwrap_or("");
                if !is_valid_control_ref(control_ref) {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "click_control requires a valid control_ref".into(),
                    });
                }
                if step.x.is_some()
                    || step.y.is_some()
                    || step.to_x.is_some()
                    || step.to_y.is_some()
                    || step.w.is_some()
                    || step.h.is_some()
                {
                    return Err(PolicyError::InvalidArgument {
                        index,
                        reason: "click_control must not include coordinates".into(),
                    });
                }
            }
            _ => unreachable!("checked against CLOSED_ACTIONS"),
        }
        normalized.push(step);
    }

    Ok(ValidatedBatch {
        actions: normalized,
    })
}
