//! Local command parser: prefix stripping, isolated browser commands,
//! workflow learning commands, and deterministic desktop commands.

use super::phrases::{
    parse_english_number, parse_multilingual_phrases, parse_scroll_followup, parse_spoken_shortcut,
};
use super::{
    alias_key, collapse_spaces, is_modifier, is_valid_chord, normalize_shortcut, BrowserCommand,
    LearningCommand, LocalCommand, MAX_LABEL_CHARS, MAX_SCROLL_DELTA, MAX_TEXT_CHARS,
    MAX_URL_BYTES,
};

const ALLOWED_APPS: &[&str] = &[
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

const ALLOWED_FOLDERS: &[&str] = &["desktop", "downloads", "documents", "pictures", "videos"];

fn strip_prefix_ci<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    if input.len() < prefix.len() || !input.is_char_boundary(prefix.len()) {
        return None;
    }
    if input[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

fn strip_command_prefix(input: &str) -> &str {
    let mut s = input.trim_start();
    for prefix in [
        "hey, opensky, ",
        "hey, opensky ",
        "hey opensky, ",
        "hey opensky ",
        "hey, open sky, ",
        "hey open sky ",
        "opensky, ",
        "opensky ",
        "open sky, ",
        "open sky ",
    ] {
        if let Some(rest) = strip_prefix_ci(s, prefix) {
            s = rest.trim_start();
            break;
        }
    }
    for prefix in [
        "please, can you ",
        "please can you ",
        "please, could you ",
        "please could you ",
        "can you ",
        "could you ",
        "please, ",
        "please ",
    ] {
        if let Some(rest) = strip_prefix_ci(s, prefix) {
            s = rest.trim_start();
            break;
        }
    }
    s
}

fn strip_trailing_punctuation(input: &str) -> &str {
    input
        .trim()
        .trim_end_matches(['.', '!', '?', '。', '！', '？'])
        .trim()
}

fn spoken_normalized(input: &str) -> String {
    let stripped = strip_trailing_punctuation(input);
    let collapsed = collapse_spaces(stripped);
    let without_prefix = strip_command_prefix(&collapsed).to_lowercase();
    without_prefix
        .strip_suffix(", please")
        .or_else(|| without_prefix.strip_suffix(" please"))
        .unwrap_or(&without_prefix)
        .trim()
        .to_string()
}

fn resolve_app_alias(name: &str) -> String {
    let clean = collapse_spaces(name.trim())
        .to_ascii_lowercase()
        .trim_end_matches(".app")
        .to_string();
    match clean.as_str() {
        "safari" | "web browser" | "default browser" => "browser".into(),
        "google chrome" => "chrome".into(),
        "finder" | "file explorer" => "files".into(),
        "system settings" | "system preferences" => "settings".into(),
        "photo booth" => "camera".into(),
        "apple music" => "music".into(),
        _ => clean,
    }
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
    let rest = strip_prefix_ci(trimmed, "https://")?;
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

fn parse_browser_command(input: &str) -> Option<BrowserCommand> {
    let raw = strip_command_prefix(input.trim_start());
    let value = raw.trim_end();
    let lower = value.to_ascii_lowercase();
    let stripped_punct = strip_trailing_punctuation(&lower);
    if matches!(
        stripped_punct,
        "open browser" | "open browser app" | "open browser, please" | "open browser please"
    ) {
        return None;
    }
    let starts_browser = lower == "browser"
        || lower.starts_with("browser ")
        || lower.starts_with("open browser ")
        || lower == "close browser"
        || lower.starts_with("close browser ");
    if !starts_browser {
        return None;
    }
    if stripped_punct == "close browser" || stripped_punct == "browser close" {
        return Some(BrowserCommand::Close);
    }
    if let Some(url_part) = strip_prefix_ci(value, "open browser ") {
        return Some(match parse_https_url(url_part) {
            Some(url) => BrowserCommand::Open { url },
            None => BrowserCommand::Invalid,
        });
    }
    let Some(after_browser) = strip_prefix_ci(raw, "browser ").map(str::trim_start) else {
        return Some(BrowserCommand::Invalid);
    };
    let (scope, cmd) = if let Some(rest) = strip_prefix_ci(after_browser, "in ") {
        let Some((scope_raw, after_gt)) = rest.split_once('>') else {
            return Some(BrowserCommand::Invalid);
        };
        let Some(clean_scope) = clean_control_label(scope_raw) else {
            return Some(BrowserCommand::Invalid);
        };
        (Some(clean_scope), after_gt.trim_start())
    } else {
        (None, after_browser)
    };
    if let Some(name_raw) = strip_prefix_ci(cmd.trim_end(), "click ") {
        return Some(match clean_control_label(name_raw) {
            Some(name) => BrowserCommand::Click { name, scope },
            None => BrowserCommand::Invalid,
        });
    }
    for (verb, is_select) in [("type ", false), ("select ", true)] {
        if let Some(body) = strip_prefix_ci(cmd, verb) {
            if let Some((lhs, rhs)) = body.split_once('=') {
                let rhs = rhs.strip_prefix(' ').unwrap_or(rhs);
                if let Some(name) = clean_control_label(lhs) {
                    if is_select {
                        if let Some(option) = clean_control_label(rhs) {
                            return Some(BrowserCommand::Select {
                                name,
                                option,
                                scope,
                            });
                        }
                    } else if !rhs.trim().is_empty()
                        && rhs.chars().count() <= MAX_TEXT_CHARS
                        && !rhs.contains(['\0', '\r'])
                    {
                        return Some(BrowserCommand::Type {
                            name,
                            text: rhs.to_string(),
                            scope,
                        });
                    }
                }
            }
            return Some(BrowserCommand::Invalid);
        }
    }
    Some(BrowserCommand::Invalid)
}

fn parse_learning_command(input: &str) -> Option<LearningCommand> {
    let raw = strip_command_prefix(input.trim());
    let cleaned = strip_trailing_punctuation(raw);
    let lower = collapse_spaces(cleaned).to_ascii_lowercase();
    if lower == "cancel workflow" {
        return Some(LearningCommand::Cancel);
    }
    if lower == "review workflow" {
        return Some(LearningCommand::Review);
    }
    if let Some(rest) = lower.strip_prefix("learn workflow ") {
        let slug = rest.split_whitespace().collect::<Vec<_>>().join("-");
        let valid = !slug.is_empty()
            && slug.len() <= 48
            && slug.as_bytes()[0].is_ascii_lowercase()
            && slug
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        return Some(if valid {
            LearningCommand::Learn { name: slug }
        } else {
            LearningCommand::Invalid
        });
    }
    if lower == "learn workflow"
        || lower == "learn workflows"
        || lower.starts_with("learn workflows ")
        || lower.starts_with("cancel workflow ")
        || lower.starts_with("review workflow ")
    {
        return Some(LearningCommand::Invalid);
    }
    None
}

fn parse_press_candidate(raw: &str) -> Option<String> {
    let rest = strip_prefix_ci(raw.trim(), "press ")?.trim();
    if rest.is_empty() {
        return None;
    }
    let mut chord = normalize_shortcut(rest);
    if !chord.contains('+') && chord.contains(' ') {
        let mut words: Vec<&str> = chord.split(' ').collect();
        let mut mods = Vec::new();
        while mods.len() < 4 && words.len() > 1 {
            let candidate = alias_key(words[0]);
            if !is_modifier(candidate) {
                break;
            }
            mods.push(candidate.to_string());
            words.remove(0);
        }
        mods.push(normalize_shortcut(&words.join(" ")));
        chord = mods.join("+");
    }
    is_valid_chord(&chord).then_some(chord)
}

/// Parse a deterministic local Opensky command in `en`, `zh-CN`, `zh-TW`, or `ko`.
pub fn parse_local_command(
    text: &str,
    locale: &str,
    follow_up_active: bool,
) -> Option<LocalCommand> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(browser) = parse_browser_command(text) {
        return Some(LocalCommand::Browser(browser));
    }
    if let Some(learning) = parse_learning_command(text) {
        return Some(LocalCommand::Learning(learning));
    }

    let without_pref = strip_command_prefix(text.trim_start());
    if let Some(typed) = strip_prefix_ci(without_pref, "type ") {
        return (!typed.trim().is_empty() && typed.chars().count() <= MAX_TEXT_CHARS).then(|| {
            LocalCommand::Type {
                text: typed.to_string(),
            }
        });
    }
    if let Some(lbl) = strip_prefix_ci(without_pref.trim_end(), "label ") {
        let lbl = lbl.trim();
        return (!lbl.is_empty() && lbl.chars().count() <= MAX_LABEL_CHARS).then(|| {
            LocalCommand::Label {
                text: lbl.to_string(),
                x: 500.0,
                y: 400.0,
            }
        });
    }

    let raw_no_punct = strip_trailing_punctuation(trimmed);
    let spoken = spoken_normalized(trimmed);

    if matches!(spoken.as_str(), "stop" | "stop listening") {
        return Some(LocalCommand::Stop);
    }
    if follow_up_active {
        if let Some(kind) = parse_scroll_followup(&spoken, raw_no_punct, locale) {
            return Some(LocalCommand::ScrollFollowUp { kind });
        }
    }
    if let Some(multi) = parse_multilingual_phrases(raw_no_punct, locale) {
        return Some(multi);
    }

    match spoken.as_str() {
        "use this window" => return Some(LocalCommand::UseThisWindow),
        "check my computer" => return Some(LocalCommand::CheckMyComputer),
        "open bar" | "open floating bar" | "show bar" | "show floating bar" => {
            return Some(LocalCommand::OpenBar);
        }
        "close bar" | "close floating bar" | "hide bar" | "hide floating bar" => {
            return Some(LocalCommand::CloseBar);
        }
        "toggle bar" | "toggle floating bar" => return Some(LocalCommand::ToggleBar),
        "show numbers" | "show the numbers" => return Some(LocalCommand::ShowNumbers),
        "hide numbers" | "hide the numbers" => return Some(LocalCommand::HideNumbers),
        "click" => return Some(LocalCommand::Click),
        "double click" | "double-click" => return Some(LocalCommand::DoubleClick),
        "right click" | "right-click" => return Some(LocalCommand::RightClick),
        "screenshot" | "take a screenshot" => return Some(LocalCommand::Screenshot),
        "copy a screenshot" | "copy screen" => {
            return Some(LocalCommand::CopyRegion {
                x: 0.0,
                y: 0.0,
                w: 1000.0,
                h: 1000.0,
            });
        }
        _ => {}
    }

    if let Some(region_str) = spoken
        .strip_prefix("copy region ")
        .or_else(|| spoken.strip_prefix("copy_region "))
    {
        let nums: Option<Vec<f64>> = region_str
            .split_whitespace()
            .map(|p| p.parse::<f64>().ok())
            .collect();
        return nums.and_then(|nums| {
            (nums.len() == 4
                && nums.iter().all(|n| n.is_finite())
                && (0.0..=1000.0).contains(&nums[0])
                && (0.0..=1000.0).contains(&nums[1])
                && nums[2] > 0.0
                && nums[3] > 0.0
                && nums[0] + nums[2] <= 1000.0
                && nums[1] + nums[3] <= 1000.0)
                .then(|| LocalCommand::CopyRegion {
                    x: nums[0],
                    y: nums[1],
                    w: nums[2],
                    h: nums[3],
                })
        });
    }

    if let Some(rest) = spoken
        .strip_prefix("click number ")
        .or_else(|| spoken.strip_prefix("click "))
    {
        if let Some(number) = parse_english_number(rest) {
            return Some(LocalCommand::ClickNumber { number });
        }
    }

    if let Some(rest) = spoken.strip_prefix("record ") {
        let num_str = rest
            .strip_suffix(" seconds")
            .or_else(|| rest.strip_suffix(" second"))
            .or_else(|| rest.strip_suffix('s'))
            .unwrap_or(rest)
            .trim();
        return num_str
            .parse::<u8>()
            .ok()
            .filter(|s| (1..=15).contains(s))
            .map(|seconds| LocalCommand::Record { seconds });
    }

    if let Some(rest) = spoken.strip_prefix("scroll ") {
        let (sign, tail) = if let Some(t) = rest.strip_prefix("up") {
            (-1, t.trim())
        } else {
            let t = rest.strip_prefix("down")?;
            (1, t.trim())
        };
        let amount = match tail {
            "" | "more" | "again" => Some(600),
            "a little" | "a bit" | "a little bit" | "a little more" | "a bit more" => Some(200),
            other => other
                .parse::<i32>()
                .ok()
                .filter(|&n| n > 0 && n <= MAX_SCROLL_DELTA),
        };
        if let Some(mag) = amount {
            return Some(LocalCommand::Scroll { dy: sign * mag });
        }
    }

    if let Some(rest) = spoken.strip_prefix("open ") {
        let rest = rest.strip_prefix("up ").unwrap_or(rest);
        let rest = rest
            .strip_prefix("my ")
            .or_else(|| rest.strip_prefix("the "))
            .unwrap_or(rest);
        let (name_raw, kind) = if let Some(n) = rest.strip_suffix(" app") {
            (n, Some("app"))
        } else if let Some(n) = rest.strip_suffix(" folder") {
            (n, Some("folder"))
        } else {
            (rest, None)
        };
        let target = resolve_app_alias(name_raw);
        let is_folder = ALLOWED_FOLDERS.contains(&target.as_str());
        let is_app = ALLOWED_APPS.contains(&target.as_str());
        if (kind != Some("app") && is_folder) || (kind != Some("folder") && is_app) {
            return Some(LocalCommand::Open { target });
        }
    }

    if let Some(shortcut) = parse_spoken_shortcut(&spoken) {
        return Some(shortcut);
    }

    for candidate in [trimmed, without_pref, spoken.as_str()] {
        if let Some(chord) = parse_press_candidate(candidate) {
            return Some(LocalCommand::Press { chord });
        }
    }

    None
}
