//! In-memory 5-minute TTL `WorkflowLesson` recorder with strict secret redaction.
//!
//! Lessons stay strictly in memory until explicitly reviewed and saved via
//! `POST /learning/save`. Raw typed values, keystrokes, password fields, and
//! screenshots are NEVER retained.

use std::time::{Duration, Instant};

use agistack_opensky_contracts::{
    DesktopActionDto, OpenskyLessonDto, OpenskyWorkflowDto, OpenskyWorkflowStepDto,
};
use agistack_runtime::{PrincipalContext, ScopedHostApi};

use crate::guard::verify::clean_name;
use crate::plugin::OpenskyState;
use crate::policy::{compile_workflow_step, normalize_shortcut};
use crate::workflows::{create_workflow, CreateWorkflowInput, WorkflowError};

pub const LESSON_TTL: Duration = Duration::from_secs(300);
pub const MAX_LESSON_STEPS: usize = 32;
const MAX_LEARNED_CONTROL_CHARS: usize = 96;

#[derive(Debug, Clone)]
pub struct WorkflowLesson {
    pub name: String,
    pub steps: Vec<String>,
    pub input_counter: usize,
    pub started_at: Instant,
    pub failed: bool,
}

impl WorkflowLesson {
    pub fn new(name: String) -> Self {
        Self {
            name,
            steps: Vec::new(),
            input_counter: 0,
            started_at: Instant::now(),
            failed: false,
        }
    }

    pub fn is_expired(&self) -> bool {
        self.started_at.elapsed() > LESSON_TTL
    }

    pub fn to_dto(&self) -> OpenskyLessonDto {
        let draft_command = if self.steps.is_empty() {
            None
        } else {
            Some(self.steps.join("\n"))
        };
        OpenskyLessonDto {
            active: true,
            name: Some(self.name.clone()),
            steps: self.steps.clone(),
            max_steps: MAX_LESSON_STEPS,
            failed: self.failed,
            draft_command,
        }
    }
}

pub fn inactive_lesson_dto() -> OpenskyLessonDto {
    OpenskyLessonDto {
        active: false,
        name: None,
        steps: Vec::new(),
        max_steps: MAX_LESSON_STEPS,
        failed: false,
        draft_command: None,
    }
}

pub fn validate_lesson_slug(raw: &str) -> Result<String, String> {
    let slug = raw
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-");
    let valid = !slug.is_empty()
        && slug.len() <= 48
        && slug.as_bytes()[0].is_ascii_lowercase()
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if valid {
        Ok(slug)
    } else {
        Err("workflow name must be 1..=48 lowercase alphanumeric/hyphen characters starting with a letter".into())
    }
}

pub fn start_lesson(
    state: &OpenskyState,
    tenant_id: &str,
    raw_name: &str,
) -> Result<OpenskyLessonDto, String> {
    let slug = validate_lesson_slug(raw_name)?;
    let dto = state.start_lesson_inner(tenant_id, slug);
    state.broadcast_status_for_tenant(tenant_id);
    Ok(dto)
}

pub fn cancel_lesson(state: &OpenskyState, tenant_id: &str) -> OpenskyLessonDto {
    state.clear_lesson_inner(tenant_id);
    state.broadcast_status_for_tenant(tenant_id);
    inactive_lesson_dto()
}

pub fn review_lesson(state: &OpenskyState, tenant_id: &str) -> Result<OpenskyLessonDto, String> {
    let Some(lesson) = state.active_lesson_snapshot(tenant_id) else {
        return Err("no active workflow learning lesson (or 5-minute TTL expired)".into());
    };
    let mut dto = lesson.to_dto();
    let mut compiled_ok = true;
    for line in &dto.steps {
        if compile_workflow_step(line, true).is_err() {
            compiled_ok = false;
            break;
        }
    }
    dto.failed = dto.failed || !compiled_ok;
    Ok(dto)
}

pub async fn save_lesson(
    state: &OpenskyState,
    host: &ScopedHostApi,
    principal: &PrincipalContext,
    override_name: Option<String>,
    override_lines: Option<Vec<String>>,
) -> Result<OpenskyWorkflowDto, WorkflowError> {
    let lesson = state
        .active_lesson_snapshot(&principal.tenant_id)
        .ok_or_else(|| {
            WorkflowError::Invalid(
                "no active workflow learning lesson (or 5-minute TTL expired)".into(),
            )
        })?;

    let final_name = match override_name {
        Some(n) if !n.trim().is_empty() => {
            validate_lesson_slug(&n).map_err(WorkflowError::Invalid)?
        }
        _ => lesson.name.clone(),
    };
    let lines = override_lines.unwrap_or(lesson.steps);
    if lines.is_empty() {
        return Err(WorkflowError::Invalid(
            "cannot save an empty workflow lesson".into(),
        ));
    }

    let mut compiled_steps: Vec<OpenskyWorkflowStepDto> = Vec::with_capacity(lines.len());
    for line in &lines {
        let step =
            compile_workflow_step(line, true).map_err(|e| WorkflowError::Invalid(e.to_string()))?;
        compiled_steps.push(step);
    }

    let saved = create_workflow(
        host,
        &principal.tenant_id,
        CreateWorkflowInput {
            name: final_name,
            description: "Learned from sanitized desktop workflow session".into(),
            lines: None,
            steps: Some(compiled_steps),
        },
    )
    .await?;

    state.clear_lesson_inner(&principal.tenant_id);
    state.broadcast_status_for_tenant(&principal.tenant_id);
    Ok(saved)
}

fn is_named_non_printable_key(key: &str) -> bool {
    matches!(
        key,
        "enter"
            | "tab"
            | "escape"
            | "backspace"
            | "delete"
            | "space"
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

fn is_safe_learned_press(chord: &str) -> bool {
    let parts: Vec<&str> = chord.split('+').collect();
    let Some((&key, mods)) = parts.split_last() else {
        return false;
    };
    let all_known_mods = mods
        .iter()
        .all(|m| matches!(*m, "primary" | "ctrl" | "alt" | "shift" | "meta"));
    if !all_known_mods {
        return false;
    }
    if is_named_non_printable_key(key) {
        return true;
    }
    // Single printable keys MUST include a command modifier (`primary`/`ctrl`/`alt`/`meta`),
    // never bare characters or `shift+<char>` (which can leak typed secrets/passwords).
    mods.iter()
        .any(|m| matches!(*m, "primary" | "ctrl" | "alt" | "meta"))
}

/// Records one strictly sanitized step into the active in-memory lesson.
///
/// Guarantees:
/// - `type` actions ALWAYS become parameterized `type {{input_N}}` (ZERO raw typed text).
/// - `click` / `click_control` actions ONLY record PII-redacted `clean_name(target)` clamped to 96 chars.
/// - Password targets are NEVER recorded.
/// - `press` only records named keys or command-modifier chords (never bare or `shift+<char>`).
/// - `screenshot` / `zoom` / `label` / `move` NEVER record screenshots or coordinates.
pub fn record_sanitized_action(
    state: &OpenskyState,
    tenant_id: &str,
    action: &DesktopActionDto,
    target_control_name: Option<&str>,
    is_password_target: bool,
) {
    if is_password_target {
        return;
    }
    state.record_lesson_step(tenant_id, |lesson| {
        if lesson.steps.len() >= MAX_LESSON_STEPS {
            return;
        }
        let kind = action.action.trim().to_ascii_lowercase();
        let maybe_line = match kind.as_str() {
            "click" | "double_click" | "right_click" | "middle_click" | "click_control" => {
                target_control_name.and_then(|raw| {
                    let sanitized = clean_name(raw);
                    let clamped: String = sanitized
                        .chars()
                        .take(MAX_LEARNED_CONTROL_CHARS)
                        .collect::<String>()
                        .trim()
                        .to_string();
                    (!clamped.is_empty() && !clamped.contains('{') && !clamped.contains('}'))
                        .then(|| format!("click {clamped}"))
                })
            }
            "type" => {
                // Parameterize unconditionally: never retain raw typed values or secrets.
                lesson.input_counter += 1;
                Some(format!("type {{{{input_{}}}}}", lesson.input_counter))
            }
            "press" => action.text.as_deref().and_then(|raw| {
                let chord = normalize_shortcut(raw);
                is_safe_learned_press(&chord).then(|| format!("press {chord}"))
            }),
            "scroll" => {
                let dy = action.dy.unwrap_or(0);
                if dy > 0 {
                    Some(format!("scroll down {dy}"))
                } else if dy < 0 {
                    Some(format!("scroll up {}", dy.saturating_abs()))
                } else {
                    None
                }
            }
            "wait" => {
                let ms = action.duration_ms.unwrap_or(400).min(15_000);
                Some(format!("wait {ms}"))
            }
            // Screenshots, zoom crops, raw pointer moves, and drags are never retained.
            _ => None,
        };

        if let Some(line) = maybe_line {
            if compile_workflow_step(&line, true).is_ok() {
                lesson.steps.push(line);
            }
        }
    });
}

/// Records an allowlisted `open <target>` action during learning.
pub fn record_open_target(state: &OpenskyState, tenant_id: &str, target: &str) {
    let line = format!("open {}", target.trim().to_ascii_lowercase());
    state.record_lesson_step(tenant_id, |lesson| {
        if lesson.steps.len() < MAX_LESSON_STEPS && compile_workflow_step(&line, true).is_ok() {
            lesson.steps.push(line);
        }
    });
}
