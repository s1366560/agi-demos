//! Pure Wasm32-clean structural risk floor and `[U+XXXX]` hidden/bidi character
//! sanitizer.
//!
//! Per the Agent First architectural rule, semantic risk assessment (judging the
//! real-world consequence of a desktop action from control labels, app names,
//! window titles, or URLs) MUST be made by an audited agent via structured tool
//! call (`submit_desktop_risk_verdict`). This module enforces ONLY deterministic
//! structural/protocol facts (schema enums, unnamed clicks, password-field
//! accessibility roles, destructive OS termination/delete key chords, and
//! invisible character escaping) and FAILS CLOSED (`RiskCost::Unknown`,
//! `needs_hand: true`) whenever a mutating action lacks an audited agent verdict.

use agistack_opensky_contracts::{DesktopActionDto, RiskCostDto};
use serde::{Deserialize, Serialize};

use super::commands::{is_modifier, is_valid_chord, normalize_shortcut};

pub type RiskCost = RiskCostDto;

const PRECEDENCE: &[RiskCost] = &[
    RiskCost::Pay,
    RiskCost::Delete,
    RiskCost::Run,
    RiskCost::Send,
    RiskCost::Record,
    RiskCost::Move,
    RiskCost::Agree,
    RiskCost::Unknown,
    RiskCost::None,
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskContext {
    #[serde(default)]
    pub control_name: Option<String>,
    #[serde(default)]
    pub control_role: Option<String>,
    #[serde(default)]
    pub foreground_app_id: Option<String>,
    #[serde(default)]
    pub foreground_app_name: Option<String>,
    #[serde(default)]
    pub foreground_window_title: Option<String>,
    #[serde(default)]
    pub browser_url: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskVerdict {
    pub cost: RiskCost,
    pub needs_hand: bool,
    pub sanitized_proposal: String,
}

/// Deterministic structural minimum risk floor computed before audited agent
/// review. An agent verdict may raise risk above this floor but may NEVER
/// downgrade below it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StructuralRiskFloor {
    pub is_mutating: bool,
    pub is_password_target: bool,
    pub floor_cost: RiskCost,
    pub floor_needs_hand: bool,
    pub requires_agent_review: bool,
    pub sanitized_proposal: String,
}

/// Returns the higher-severity risk cost according to the canonical precedence
/// order (`Pay > Delete > Run > Send > Record > Move > Agree > Unknown > None`).
pub fn higher_risk_cost(a: RiskCost, b: RiskCost) -> RiskCost {
    let rank = |c: RiskCost| {
        PRECEDENCE
            .iter()
            .position(|&candidate| candidate == c)
            .unwrap_or(PRECEDENCE.len())
    };
    if rank(a) <= rank(b) {
        a
    } else {
        b
    }
}

fn is_hidden_or_bidi(c: char) -> bool {
    let cp = c as u32;
    if c == '\n' {
        return false;
    }
    c.is_control()
        || matches!(
            cp,
            0x00AD
                | 0x034F
                | 0x061C
                | 0x115F
                | 0x1160
                | 0x180E
                | 0x200B..=0x200F
                | 0x2028..=0x202E
                | 0x2060..=0x2069
                | 0x3164
                | 0xFEFF
                | 0xFFA0
                | 0xFFF9..=0xFFFB
                | 0xE0000..=0xE007F
        )
}

/// Normalize Unicode whitespace separators to a single ASCII space while
/// stripping non-whitespace hidden, bidi, zero-width, variation selector,
/// and control characters.
pub(super) fn strip_hidden_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = false;
    for c in text.chars() {
        if c.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            continue;
        }
        if is_hidden_or_bidi(c) || matches!(c as u32, 0xFE00..=0xFE0F | 0xE0100..=0xE01EF) {
            continue;
        }
        out.push(c);
        last_was_space = false;
    }
    out
}

/// Escape bidi overrides, zero-width formatters, tag characters, and control
/// characters as explicit `[U+XXXX]` tokens so nothing in an approval prompt
/// can be visually spoofed.
pub fn escape_hidden_chars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if is_hidden_or_bidi(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

fn is_password_accessibility_role(role: &str) -> bool {
    matches!(
        strip_hidden_chars(role)
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "axsecuretextfield"
            | "securetextfield"
            | "secure_text_field"
            | "passwordtext"
            | "password_text"
            | "password"
            | "passwordbox"
            | "edit_password"
            | "password_entry"
    )
}

/// Exact protocol-enum parser for `DesktopActionDto::effect`.
///
/// Only explicit protocol risk enum tokens (`pay`, `delete`, `run`, `send`,
/// `record`, `move`, `agree`, `unknown`) establish a structural floor. Free-form
/// prose descriptions are left to the audited agent risk reviewer (and fail
/// closed for mutating actions when no reviewer verdict is available).
fn declared_effect_cost(effect: &str) -> Option<RiskCost> {
    let cleaned = strip_hidden_chars(effect);
    match cleaned.trim().to_ascii_lowercase().as_str() {
        "pay" => Some(RiskCost::Pay),
        "delete" => Some(RiskCost::Delete),
        "run" => Some(RiskCost::Run),
        "send" => Some(RiskCost::Send),
        "record" => Some(RiskCost::Record),
        "move" => Some(RiskCost::Move),
        "agree" => Some(RiskCost::Agree),
        "unknown" => Some(RiskCost::Unknown),
        _ => None,
    }
}

/// Deterministic structural floor for OS-level destructive key chords and
/// malformed key combinations (zero app-name or window-title heuristics).
fn structural_shortcut_floor(action: &DesktopActionDto, is_key_hold: bool) -> Option<RiskCost> {
    let raw = action.text.as_deref().unwrap_or("");
    let cleaned = strip_hidden_chars(raw);
    let chord = normalize_shortcut(&cleaned);
    if is_key_hold && !chord.contains('+') && is_modifier(&chord) {
        return None;
    }

    let parts: Vec<&str> = chord.split('+').collect();
    let Some((&key, modifiers)) = parts.split_last() else {
        return Some(RiskCost::Unknown);
    };
    let has_primary = modifiers.contains(&"primary");
    let has_ctrl = modifiers.contains(&"ctrl");
    let has_alt = modifiers.contains(&"alt");
    let has_shift = modifiers.contains(&"shift");
    let has_meta = modifiers.contains(&"meta");
    let primary_like = has_primary || has_ctrl || has_meta;

    // Close-window / quit / hard-delete chords are structurally destructive.
    if (key == "w" && primary_like)
        || (key == "q" && primary_like)
        || (key == "f4" && has_alt)
        || (key == "delete" && (has_shift || has_ctrl || has_primary || has_alt))
        || (key == "backspace" && (has_primary || has_ctrl || has_alt))
    {
        return Some(RiskCost::Delete);
    }

    if !is_valid_chord(&chord) {
        return Some(RiskCost::Unknown);
    }

    None
}

fn build_sanitized_proposal(
    action: &DesktopActionDto,
    ctx: &RiskContext,
    is_password_target: bool,
) -> String {
    let mut parts = Vec::new();
    parts.push(escape_hidden_chars(&action.action));
    if let Some(name) = &ctx.control_name {
        parts.push(format!("control \"{}\"", escape_hidden_chars(name)));
    }
    if let Some(text) = &action.text {
        if is_password_target {
            parts.push("text \"[redacted]\"".into());
        } else {
            parts.push(format!("text \"{}\"", escape_hidden_chars(text)));
        }
    }
    if let Some(app) = &ctx.foreground_app_name {
        parts.push(format!("in {}", escape_hidden_chars(app)));
    }
    parts.join(" ")
}

/// Computes the deterministic structural risk floor for a desktop action.
///
/// - Strictly read-only actions (`screenshot`, `wait`, `label`, `zoom`, `move`)
///   without an explicit protocol risk enum in `effect` have
///   `requires_agent_review = false` and `floor_cost = RiskCost::None`.
/// - Every mutating action sets `requires_agent_review = true` and NEVER
///   authorizes bypassing consent via deterministic keyword matching.
pub fn structural_risk_floor(action: &DesktopActionDto, ctx: &RiskContext) -> StructuralRiskFloor {
    let kind = action.action.trim().to_ascii_lowercase();
    let is_click = matches!(
        kind.as_str(),
        "click" | "double_click" | "right_click" | "middle_click" | "click_control"
    );
    let is_mutating = is_click
        || matches!(
            kind.as_str(),
            "drag" | "type" | "press" | "key_down" | "key_up" | "scroll"
        );

    let mut floor_cost = RiskCost::None;
    let mut floor_needs_hand = false;

    if let Some(declared) = declared_effect_cost(&action.effect) {
        floor_cost = higher_risk_cost(floor_cost, declared);
    }

    let unnamed_click = is_click && ctx.control_name.is_none() && action.control_ref.is_none();
    if unnamed_click {
        floor_cost = higher_risk_cost(floor_cost, RiskCost::Unknown);
        floor_needs_hand = true;
    }

    let password_role = ctx
        .control_role
        .as_deref()
        .is_some_and(is_password_accessibility_role);
    if is_mutating && password_role {
        floor_cost = higher_risk_cost(floor_cost, RiskCost::Agree);
        floor_needs_hand = true;
    }

    if kind == "press" || kind == "key_down" {
        if let Some(key_floor) = structural_shortcut_floor(action, kind == "key_down") {
            floor_cost = higher_risk_cost(floor_cost, key_floor);
            floor_needs_hand = true;
        }
    }

    if matches!(
        floor_cost,
        RiskCost::Pay | RiskCost::Delete | RiskCost::Run | RiskCost::Unknown
    ) {
        floor_needs_hand = true;
    }

    StructuralRiskFloor {
        is_mutating,
        is_password_target: password_role,
        floor_cost,
        floor_needs_hand,
        requires_agent_review: is_mutating,
        sanitized_proposal: build_sanitized_proposal(action, ctx, password_role),
    }
}

/// Fail-closed structural risk classification used when no audited agent risk
/// reviewer is invoked (e.g. Wasm guest structural inspection).
///
/// Mutating actions NEVER default to `RiskCost::None` without an audited agent
/// verdict; they fail closed to at least `RiskCost::Unknown` with `needs_hand: true`.
pub fn classify_risk(action: &DesktopActionDto, ctx: &RiskContext) -> RiskVerdict {
    let floor = structural_risk_floor(action, ctx);
    if !floor.requires_agent_review {
        return RiskVerdict {
            cost: floor.floor_cost,
            needs_hand: floor.floor_needs_hand,
            sanitized_proposal: floor.sanitized_proposal,
        };
    }
    RiskVerdict {
        cost: higher_risk_cost(floor.floor_cost, RiskCost::Unknown),
        needs_hand: true,
        sanitized_proposal: floor.sanitized_proposal,
    }
}
