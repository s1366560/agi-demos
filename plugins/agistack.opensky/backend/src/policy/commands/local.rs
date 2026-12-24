//! Strict explicit `/` protocol command parser (zero natural-language intent
//! inference, zero conversational prefix stripping, zero multilingual phrase
//! matching, and zero context-sensitive follow-up heuristics).
//!
//! Any input that does not begin with an explicit `/` protocol directive returns
//! `None` so it routes through the audited desktop agent (`agent.command.send_message`).

use std::collections::BTreeMap;

use super::{
    collapse_spaces, is_valid_chord, normalize_shortcut, BrowserCommand, LearningCommand,
    LocalCommand, MAX_BADGE_NUMBER, MAX_LABEL_CHARS, MAX_SCROLL_DELTA, MAX_TEXT_CHARS,
    MAX_URL_BYTES,
};

pub(crate) const ALLOWED_APPS: &[&str] = &[
    "calendar",
    "mail",
    "calculator",
    "notes",
    "files",
    "browser",
    "settings",
    "music",
    "camera",
    "spotify",
    "chrome",
    "slack",
    "textedit",
    "notepad",
];

pub(crate) const ALLOWED_FOLDERS: &[&str] =
    &["desktop", "downloads", "documents", "pictures", "videos"];

/// Returns `true` when `target` is an exact ASCII allowlisted app or folder token.
pub(crate) fn is_allowlisted_open_target(target: &str) -> bool {
    ALLOWED_APPS.contains(&target) || ALLOWED_FOLDERS.contains(&target)
}

fn is_format_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x2069
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0xE0000..=0xE007F
    )
}

fn parse_https_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_BYTES {
        return None;
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c == '\\' || c.is_control() || is_format_char(c))
    {
        return None;
    }
    let rest = trimmed.strip_prefix("https://")?;
    let end_auth = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end_auth];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host_ok = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        let ipv6 = &after_open[..close];
        let rem = &after_open[close + 1..];
        let port_ok = match rem.strip_prefix(':') {
            Some(p) => p.parse::<u16>().ok().is_some_and(|n| n > 0),
            None => rem.is_empty(),
        };
        port_ok
            && !ipv6.is_empty()
            && ipv6
                .bytes()
                .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
    } else {
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        };
        let port_ok = match port {
            Some(p) => p.parse::<u16>().ok().is_some_and(|n| n > 0),
            None => true,
        };
        port_ok
            && !host.is_empty()
            && !host.starts_with('.')
            && !host.ends_with('.')
            && !host.contains("..")
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
    };
    host_ok.then(|| format!("https://{rest}"))
}

fn clean_control_label(raw: &str) -> Option<String> {
    let trimmed = collapse_spaces(raw.trim());
    if trimmed.is_empty()
        || trimmed.chars().count() > 96
        || trimmed.chars().any(|c| c.is_control() || is_format_char(c))
    {
        return None;
    }
    Some(trimmed)
}

fn parse_browser_protocol(rest: &str) -> BrowserCommand {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return BrowserCommand::Invalid;
    }
    if trimmed == "close" {
        return BrowserCommand::Close;
    }
    if let Some(url_part) = trimmed.strip_prefix("open ") {
        return match parse_https_url(url_part) {
            Some(url) => BrowserCommand::Open { url },
            None => BrowserCommand::Invalid,
        };
    }

    let (scope, cmd) = if let Some(after_in) = trimmed.strip_prefix("in ") {
        let Some((scope_raw, after_gt)) = after_in.split_once('>') else {
            return BrowserCommand::Invalid;
        };
        let Some(clean_scope) = clean_control_label(scope_raw) else {
            return BrowserCommand::Invalid;
        };
        (Some(clean_scope), after_gt.trim_start())
    } else {
        (None, trimmed)
    };

    if let Some(name_raw) = cmd.strip_prefix("click ") {
        return match clean_control_label(name_raw) {
            Some(name) => BrowserCommand::Click { name, scope },
            None => BrowserCommand::Invalid,
        };
    }
    for (verb, is_select) in [("type ", false), ("select ", true)] {
        if let Some(body) = cmd.strip_prefix(verb) {
            if let Some((lhs, rhs)) = body.split_once('=') {
                let rhs = rhs.strip_prefix(' ').unwrap_or(rhs);
                if let Some(name) = clean_control_label(lhs) {
                    if is_select {
                        if let Some(option) = clean_control_label(rhs) {
                            return BrowserCommand::Select {
                                name,
                                option,
                                scope,
                            };
                        }
                    } else if !rhs.trim().is_empty()
                        && rhs.chars().count() <= MAX_TEXT_CHARS
                        && !rhs.contains(['\0', '\r'])
                    {
                        return BrowserCommand::Type {
                            name,
                            text: rhs.to_string(),
                            scope,
                        };
                    }
                }
            }
            return BrowserCommand::Invalid;
        }
    }
    BrowserCommand::Invalid
}

fn parse_learn_protocol(rest: &str) -> LearningCommand {
    let trimmed = rest.trim();
    if trimmed == "review" {
        return LearningCommand::Review;
    }
    if trimmed == "cancel" {
        return LearningCommand::Cancel;
    }
    if let Some(slug_raw) = trimmed.strip_prefix("start ") {
        let slug = slug_raw.trim();
        let valid = !slug.is_empty()
            && slug.len() <= 48
            && slug.as_bytes()[0].is_ascii_lowercase()
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        return if valid {
            LearningCommand::Learn {
                name: slug.to_string(),
            }
        } else {
            LearningCommand::Invalid
        };
    }
    LearningCommand::Invalid
}

fn parse_region_coords(raw: &str) -> Option<(f64, f64, f64, f64)> {
    let nums: Option<Vec<f64>> = raw
        .split_whitespace()
        .map(|p| p.parse::<f64>().ok())
        .collect();
    let nums = nums?;
    (nums.len() == 4
        && nums.iter().all(|n| n.is_finite())
        && (0.0..=1000.0).contains(&nums[0])
        && (0.0..=1000.0).contains(&nums[1])
        && nums[2] > 0.0
        && nums[3] > 0.0
        && nums[0] + nums[2] <= 1000.0
        && nums[1] + nums[3] <= 1000.0)
        .then_some((nums[0], nums[1], nums[2], nums[3]))
}

fn parse_workflow_protocol(rest: &str) -> Option<LocalCommand> {
    let mut parts = rest.split_whitespace();
    let target = parts.next()?.trim();
    if target.is_empty() || target.len() > 80 {
        return None;
    }
    let mut variables = BTreeMap::new();
    for token in parts {
        let (k, v) = token.split_once('=')?;
        let key = k.trim();
        if key.is_empty() {
            return None;
        }
        variables.insert(key.to_string(), v.trim().to_string());
    }
    Some(LocalCommand::RunWorkflow {
        target: target.to_string(),
        variables,
    })
}

/// Parses strictly structured explicit `/` protocol directives.
///
/// Any natural-language utterance (no leading `/`) returns `None` so it is
/// interpreted by the audited agent via structured tool calls.
pub fn parse_protocol_command(text: &str) -> Option<LocalCommand> {
    let trimmed = text.trim();
    let body = trimmed.strip_prefix('/')?;
    if body.is_empty() {
        return None;
    }

    let (verb, rest) = match body.split_once(char::is_whitespace) {
        Some((v, r)) => (v, r.trim_start()),
        None => (body, ""),
    };

    match verb {
        "stop" if rest.is_empty() => Some(LocalCommand::Stop),
        "click" if rest.is_empty() => Some(LocalCommand::Click),
        "double_click" if rest.is_empty() => Some(LocalCommand::DoubleClick),
        "right_click" if rest.is_empty() => Some(LocalCommand::RightClick),
        "diagnostics" if rest.is_empty() => Some(LocalCommand::CheckMyComputer),
        "bar" => match rest.trim() {
            "open" => Some(LocalCommand::OpenBar),
            "close" => Some(LocalCommand::CloseBar),
            "toggle" => Some(LocalCommand::ToggleBar),
            _ => None,
        },
        "window" => match rest.trim() {
            "lock" => Some(LocalCommand::UseThisWindow),
            _ => None,
        },
        "badges" => {
            let trimmed_rest = rest.trim();
            if trimmed_rest == "show" {
                Some(LocalCommand::ShowNumbers)
            } else if trimmed_rest == "hide" {
                Some(LocalCommand::HideNumbers)
            } else if let Some(num_raw) = trimmed_rest.strip_prefix("click ") {
                num_raw
                    .trim()
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_BADGE_NUMBER).contains(n))
                    .map(|number| LocalCommand::ClickNumber { number })
            } else {
                None
            }
        }
        "screenshot" => {
            let trimmed_rest = rest.trim();
            if trimmed_rest.is_empty() {
                Some(LocalCommand::Screenshot)
            } else {
                let (x, y, w, h) = parse_region_coords(trimmed_rest)?;
                Some(LocalCommand::CopyRegion { x, y, w, h })
            }
        }
        "record" => rest
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|s| (1..=15).contains(s))
            .map(|seconds| LocalCommand::Record { seconds }),
        "open" => {
            let target = rest.trim();
            is_allowlisted_open_target(target).then(|| LocalCommand::Open {
                target: target.to_string(),
            })
        }
        "scroll" => {
            let dy = rest.trim().parse::<i32>().ok()?;
            (dy != 0 && (-MAX_SCROLL_DELTA..=MAX_SCROLL_DELTA).contains(&dy))
                .then_some(LocalCommand::Scroll { dy })
        }
        "type" => (!rest.trim().is_empty() && rest.chars().count() <= MAX_TEXT_CHARS).then(|| {
            LocalCommand::Type {
                text: rest.to_string(),
            }
        }),
        "press" => {
            let raw = rest.trim();
            if raw.is_empty() || raw.contains(char::is_whitespace) {
                return None;
            }
            let chord = normalize_shortcut(raw);
            is_valid_chord(&chord).then_some(LocalCommand::Press { chord })
        }
        "label" => {
            let trimmed_rest = rest.trim();
            if trimmed_rest.is_empty() || trimmed_rest.chars().count() > MAX_LABEL_CHARS {
                return None;
            }
            if let Some((x_raw, after_x)) = trimmed_rest.split_once(char::is_whitespace) {
                let after_x = after_x.trim_start();
                if let Some((y_raw, label_raw)) = after_x.split_once(char::is_whitespace) {
                    if let (Ok(x), Ok(y)) = (x_raw.parse::<f64>(), y_raw.parse::<f64>()) {
                        let lbl = label_raw.trim();
                        if x.is_finite()
                            && y.is_finite()
                            && (0.0..=1000.0).contains(&x)
                            && (0.0..=1000.0).contains(&y)
                            && !lbl.is_empty()
                        {
                            return Some(LocalCommand::Label {
                                text: lbl.to_string(),
                                x,
                                y,
                            });
                        }
                    }
                }
            }
            Some(LocalCommand::Label {
                text: trimmed_rest.to_string(),
                x: 500.0,
                y: 400.0,
            })
        }
        "browser" => Some(LocalCommand::Browser(parse_browser_protocol(rest))),
        "learn" => Some(LocalCommand::Learning(parse_learn_protocol(rest))),
        "workflow" => parse_workflow_protocol(rest),
        _ => None,
    }
}
