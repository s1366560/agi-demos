use sha2::{Digest, Sha256};

use crate::model::{is_valid_skill_name, SkillCatalogEntry, SkillResourceBase};

pub const DEFAULT_CATALOG_DESCRIPTION_MAX_LENGTH: usize = 500;
pub const MIN_CATALOG_DESCRIPTION_MAX_LENGTH: usize = 3;

pub fn escape_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
}

pub fn escape_text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Collapses runs of whitespace into single spaces and truncates to `max_len` Unicode scalars.
pub fn catalog_description(value: &str, max_len: usize) -> String {
    let bound = max_len.max(MIN_CATALOG_DESCRIPTION_MAX_LENGTH);
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let count = normalized.chars().count();
    if count <= bound {
        normalized
    } else {
        let prefix: String = normalized.chars().take(bound - 3).collect();
        format!("{prefix}...")
    }
}

/// Deterministic SHA-256 digest over catalog entries and completeness status.
pub fn digest_catalog_entries(entries: &[SkillCatalogEntry], incomplete: bool) -> String {
    let mut hasher = Sha256::new();
    if incomplete {
        hasher.update(b"incomplete\n");
    }
    for (idx, entry) in entries.iter().enumerate() {
        if idx > 0 {
            hasher.update(b"\n");
        }
        let line = serde_json::to_string(&(&entry.name, &entry.description)).unwrap_or_default();
        hasher.update(line.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Canonical model-facing `<skill_content>` wrapper shared verbatim by the `skill` tool
/// and deterministic user-explicit `/name` injections.
pub fn render_skill_content(
    name: &str,
    provider: &str,
    resource_base: Option<&SkillResourceBase>,
    content: &str,
) -> String {
    let resource_hint = render_resource_hint(provider, resource_base);
    let mut lines = Vec::with_capacity(resource_hint.len() + 7);
    lines.push(format!("<skill_content name=\"{}\">", escape_attr(name)));
    lines.push("<skill_resources>".to_string());
    lines.extend(resource_hint);
    lines.push("</skill_resources>".to_string());
    lines.push(String::new());
    lines.push("<skill_instructions>".to_string());
    lines.push(content.to_string());
    lines.push("</skill_instructions>".to_string());
    lines.push("</skill_content>".to_string());
    lines.join("\n")
}

fn render_resource_hint(provider: &str, base: Option<&SkillResourceBase>) -> Vec<String> {
    match base {
        None => vec![
            format!(
                "Resources for this skill are managed by provider \"{}\".",
                escape_text(provider)
            ),
            "Load referenced resources only as needed.".to_string(),
        ],
        Some(SkillResourceBase::Directory { path, host }) => {
            let host_suffix = match host {
                Some(h) => {
                    let quoted = serde_json::to_string(h).unwrap_or_else(|_| format!("\"{h}\""));
                    format!(" on host {}", escape_text(&quoted))
                }
                None => String::new(),
            };
            vec![
                format!(
                    "Base directory for this skill: {}{}",
                    escape_text(path),
                    host_suffix
                ),
                "Resolve relative paths mentioned by this skill against the base directory before using them. Load referenced resources only as needed.".to_string(),
            ]
        }
        Some(SkillResourceBase::Url { url }) => vec![
            format!("Base URL for this skill: {}", escape_text(url)),
            "Resolve relative URLs mentioned by this skill against the base URL before using them. Load referenced resources only as needed.".to_string(),
        ],
        Some(SkillResourceBase::Opaque { description }) => vec![
            format!("Resources for this skill: {}", escape_text(description)),
            "Load referenced resources only as needed.".to_string(),
        ],
    }
}

fn incomplete_catalog_notice() -> &'static str {
    "Some skills could not be checked. Only confirmed skills are listed; a lower-priority definition of the same name may be selected when a preferred source is unavailable. Discovery will be retried on the next request."
}

fn render_catalog_entries(entries: &[SkillCatalogEntry]) -> Vec<String> {
    entries
        .iter()
        .map(|entry| format!("- `{}`: {}", entry.name, escape_text(&entry.description)))
        .collect()
}

pub fn render_catalog_initial(entries: &[SkillCatalogEntry], incomplete: bool) -> String {
    let mut lines = vec![
        "<system-reminder>".to_string(),
        if entries.is_empty() {
            "No skills could be confirmed in this discovery attempt.".to_string()
        } else {
            "A skill is a reusable set of task-specific instructions. The following skills are available in this session:".to_string()
        },
        String::new(),
        "<available_skills>".to_string(),
    ];
    lines.extend(render_catalog_entries(entries));
    lines.push("</available_skills>".to_string());
    lines.push(String::new());
    if incomplete {
        lines.push(incomplete_catalog_notice().to_string());
        lines.push(String::new());
    }
    if entries.is_empty() {
        lines.push("Wait for an updated catalog before calling the `skill` tool. Do not infer skill instructions from an empty catalog.".to_string());
    } else {
        lines.push("If the user names a skill, or the task clearly matches a skill's description, call the `skill` tool with the exact skill name before taking task actions. Load all applicable skills, then follow their full instructions. This catalog contains summaries only; do not infer or follow a skill's instructions until it has been loaded.".to_string());
    }
    lines.push("A user may also invoke a skill directly; its <skill_content> block then appears in this conversation. Follow it, and do not call the `skill` tool again for that skill.".to_string());
    lines.push("</system-reminder>".to_string());
    lines.join("\n")
}

pub fn render_catalog_update(entries: &[SkillCatalogEntry], incomplete: bool) -> String {
    let mut lines = vec![
        "<system-reminder>".to_string(),
        if incomplete {
            "Skill discovery is incomplete. This catalog of currently available skills replaces every earlier available-skills list in this session:".to_string()
        } else {
            "The available skill catalog changed. This complete catalog replaces every earlier available-skills list in this session:".to_string()
        },
        String::new(),
        "<available_skills>".to_string(),
    ];
    lines.extend(render_catalog_entries(entries));
    lines.push("</available_skills>".to_string());
    lines.push(String::new());
    if incomplete {
        lines.push(incomplete_catalog_notice().to_string());
        lines.push(String::new());
    }
    if entries.is_empty() {
        if incomplete {
            lines.push("No skills could be confirmed in this discovery attempt. Do not use names from earlier skill catalogs.".to_string());
        } else {
            lines.push("No skills are currently available through the `skill` tool. Do not use names from earlier skill catalogs.".to_string());
        }
        lines.push("A user may still invoke a skill directly; its <skill_content> block then appears in this conversation. Follow it, and do not call the `skill` tool for it.".to_string());
    } else {
        lines.push("Use only names in this replacement catalog. If the user names a listed skill, or the task clearly matches its description, call the `skill` tool with the exact name before acting.".to_string());
        lines.push("A user may also invoke a skill directly; its <skill_content> block then appears in this conversation. Follow it, and do not call the `skill` tool again for that skill.".to_string());
    }
    lines.push("</system-reminder>".to_string());
    lines.join("\n")
}

/// Extracts deduplicated, first-seen whitespace-bounded `/name` kebab-case tokens.
/// Matches `(^|\s)\/([a-z0-9]+(?:-[a-z0-9]+)*)(?=\s|$)`, excluding paths like `/usr/bin`,
/// fractions like `5/8`, uppercase names, or punctuation-suffixed tokens like `/plan.`.
pub fn extract_slash_skill_gestures(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for token in text.split_whitespace() {
        let Some(candidate) = token.strip_prefix('/') else {
            continue;
        };
        if is_valid_skill_name(candidate) && !names.iter().any(|n| n == candidate) {
            names.push(candidate.to_string());
        }
    }
    names
}

/// Returns whether relative path segments under a skill root represent a catalog-relevant skill file:
/// - depth 1: `<file>.md` (flat skill file)
/// - depth 2: `<dir>/SKILL.md` (directory bundle)
///
/// Resource subdirectories (`scripts/`, `references/`, `assets/`) return `false`.
pub fn is_potential_skill_rel_path(segments: &[&str], skip_system: bool) -> bool {
    if segments.is_empty() || segments.len() > 2 {
        return false;
    }
    if skip_system && segments[0] == ".system" {
        return false;
    }
    match segments {
        [file] => file.ends_with(".md"),
        [_dir, file] => *file == "SKILL.md",
        _ => false,
    }
}
