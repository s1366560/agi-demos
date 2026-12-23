//! Untrusted OS control name sanitization (`clean_name`) and per-frame
//! single-use `c<12hex>-<n>` control reference table.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::policy::escape_hidden_chars;

use super::verify::{BoundsRect, RawControlNode};

const MAX_CLEAN_NAME_CHARS: usize = 160;

/// One single-use per-frame control reference entry.
#[derive(Debug, Clone)]
pub struct ControlRefEntry {
    pub control_ref: String,
    pub control_id: String,
    pub clean_name: String,
    pub raw_name: String,
    pub role: String,
    pub bounds: BoundsRect,
    pub window_id: Option<String>,
    pub actions: Vec<String>,
}

/// Public sanitized view of an issued control ref (safe to share with model when enabled).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SanitizedControlView {
    pub control_ref: String,
    pub name: String,
    pub role: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Per-frame random `c<12hex>-<n>` single-use control reference table.
#[derive(Debug, Default)]
pub struct ControlRefTable {
    frame_prefix: String,
    entries: HashMap<String, ControlRefEntry>,
}

impl ControlRefTable {
    /// Replaces all refs from prior frames with a brand-new random `c<12hex>` prefix.
    pub fn issue_frame(
        &mut self,
        controls: Vec<RawControlNode>,
        window_id: Option<String>,
    ) -> Vec<SanitizedControlView> {
        let prefix = generate_frame_prefix();
        self.frame_prefix = prefix.clone();
        self.entries.clear();

        let mut views = Vec::new();
        let mut idx = 0u32;
        for node in controls {
            if node.is_password || is_password_role(&node.role) {
                continue;
            }
            idx += 1;
            let control_ref = format!("{prefix}-{idx}");
            let cleaned = clean_name(&node.name);
            let entry = ControlRefEntry {
                control_ref: control_ref.clone(),
                control_id: node.id,
                clean_name: cleaned.clone(),
                raw_name: node.name,
                role: node.role.clone(),
                bounds: node.bounds.clone(),
                window_id: window_id.clone(),
                actions: node.actions,
            };
            self.entries.insert(control_ref.clone(), entry);
            views.push(SanitizedControlView {
                control_ref,
                name: cleaned,
                role: node.role,
                x: node.bounds.x,
                y: node.bounds.y,
                width: node.bounds.width,
                height: node.bounds.height,
            });
        }
        views
    }

    /// Consumes a single-use control ref atomically. Any second use fails closed.
    pub fn take_once(&mut self, control_ref: &str) -> Result<ControlRefEntry, String> {
        self.entries.remove(control_ref).ok_or_else(|| {
            format!(
                "control_ref_consumed_or_expired: '{control_ref}' is invalid, expired, or already used"
            )
        })
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

pub fn is_password_role(role: &str) -> bool {
    matches!(
        role.trim().to_ascii_lowercase().as_str(),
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

pub fn generate_frame_prefix() -> String {
    let mut bytes = [0u8; 6];
    if getrandom::getrandom(&mut bytes).is_err() {
        let id = uuid::Uuid::new_v4();
        bytes.copy_from_slice(&id.as_bytes()[..6]);
    }
    let mut out = String::with_capacity(13);
    out.push('c');
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Redacts emails, API/Bearer/JWT tokens, credit/debit cards, and SSNs from
/// untrusted OS accessibility names and escapes hidden/bidi characters with `[U+XXXX]`.
pub fn clean_name(raw: &str) -> String {
    let cards_redacted = redact_card_spans(raw);
    let mut out_words = Vec::new();
    let mut prev_was_bearer = false;

    for token in cards_redacted.split_whitespace() {
        if prev_was_bearer {
            out_words.push("[token]".to_string());
            prev_was_bearer = false;
            continue;
        }
        let bearer_trimmed = token.trim_end_matches(':');
        if bearer_trimmed.eq_ignore_ascii_case("bearer") {
            out_words.push("Bearer".to_string());
            prev_was_bearer = true;
            continue;
        }
        out_words.push(redact_single_token(token));
    }

    let escaped = escape_hidden_chars(&out_words.join(" "));
    let trimmed = escaped.trim();
    if trimmed.chars().count() > MAX_CLEAN_NAME_CHARS {
        trimmed.chars().take(MAX_CLEAN_NAME_CHARS).collect()
    } else {
        trimmed.to_string()
    }
}

fn redact_card_spans(input: &str) -> String {
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let prev_ok = i == 0 || !chars[i - 1].is_ascii_alphanumeric();
            if prev_ok {
                let mut j = i;
                let mut digits = Vec::new();
                let mut groups = Vec::new();
                let mut cur_group = 0usize;
                let mut last_sep = false;

                while j < chars.len() {
                    let c = chars[j];
                    if c.is_ascii_digit() {
                        digits.push((c as u8) - b'0');
                        cur_group += 1;
                        last_sep = false;
                        j += 1;
                    } else if (c == '-' || c == ' ')
                        && !last_sep
                        && j + 1 < chars.len()
                        && chars[j + 1].is_ascii_digit()
                    {
                        groups.push(cur_group);
                        cur_group = 0;
                        last_sep = true;
                        j += 1;
                    } else {
                        break;
                    }
                }
                if cur_group > 0 {
                    groups.push(cur_group);
                }
                let next_ok = j >= chars.len() || !chars[j].is_ascii_alphanumeric();
                let is_four_by_four = groups == [4, 4, 4, 4];
                if next_ok
                    && (13..=19).contains(&digits.len())
                    && (is_four_by_four || passes_luhn(&digits))
                {
                    out.push_str("[card]");
                    i = j;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn passes_luhn(digits: &[u8]) -> bool {
    let mut sum = 0u32;
    let mut double = false;
    for &d in digits.iter().rev() {
        let mut val = u32::from(d);
        if double {
            val *= 2;
            if val > 9 {
                val -= 9;
            }
        }
        sum += val;
        double = !double;
    }
    sum.is_multiple_of(10)
}

fn redact_core_value(core: &str) -> Option<String> {
    if let Some((prefix, rhs)) = core.split_once(':') {
        let valid_prefix = !prefix.is_empty()
            && prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if valid_prefix && !rhs.is_empty() {
            if prefix.eq_ignore_ascii_case("bearer") {
                return Some("Bearer:[token]".to_string());
            }
            let addr = rhs.split('?').next().unwrap_or("");
            if is_email_like(addr) {
                return Some(format!("{prefix}:[email]"));
            }
            if is_ssn_like(rhs) {
                return Some(format!("{prefix}:[redacted]"));
            }
            if is_secret_token(rhs) {
                return Some(format!("{prefix}:[token]"));
            }
        }
    }

    if is_email_like(core) {
        return Some("[email]".to_string());
    }
    if is_ssn_like(core) {
        return Some("[redacted]".to_string());
    }
    if is_secret_token(core) {
        return Some("[token]".to_string());
    }
    None
}

fn redact_single_token(token: &str) -> String {
    let lead_trim: &str = token.trim_start_matches(['(', '[', '{', '"', '\'', '<']);
    let lead_len = token.len() - lead_trim.len();
    let lead = &token[..lead_len];
    let core = lead_trim.trim_end_matches([',', '.', ';', ':', ')', ']', '}', '"', '\'', '>']);
    let trail = &lead_trim[core.len()..];

    if core.is_empty() {
        return token.to_string();
    }

    if let Some((k, v)) = core.split_once('=') {
        let kl = k.to_ascii_lowercase();
        if matches!(
            kl.as_str(),
            "token"
                | "api_key"
                | "apikey"
                | "secret"
                | "password"
                | "passwd"
                | "auth"
                | "key"
                | "bearer"
        ) && !v.is_empty()
        {
            return format!("{lead}{k}=[token]{trail}");
        }
        let v_trimmed = v.trim_matches(['"', '\'', '<', '>']);
        if let Some(redacted_v) = redact_core_value(v_trimmed) {
            return format!("{lead}{k}={redacted_v}{trail}");
        }
    }

    if let Some(redacted) = redact_core_value(core) {
        return format!("{lead}{redacted}{trail}");
    }
    token.to_string()
}

fn is_email_like(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let Some((host, tld)) = domain.rsplit_once('.') else {
        return false;
    };
    !host.is_empty()
        && tld.len() >= 2
        && tld.bytes().all(|b| b.is_ascii_alphabetic())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
}

fn is_ssn_like(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 11
        && b[3] == b'-'
        && b[6] == b'-'
        && b[0..3].iter().all(u8::is_ascii_digit)
        && b[4..6].iter().all(u8::is_ascii_digit)
        && b[7..11].iter().all(u8::is_ascii_digit)
}

fn is_secret_token(s: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "sk-",
        "sk_live_",
        "sk_test_",
        "pk_live_",
        "pk_test_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "github_pat_",
        "AKIA",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xoxs-",
        "AIza",
        "ya29.",
    ];
    if s.len() >= 12 && PREFIXES.iter().any(|p| s.starts_with(p)) {
        return true;
    }
    if s.starts_with("eyJ") && s.matches('.').count() == 2 && s.len() >= 20 {
        return true;
    }
    if s.len() >= 32
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && s.bytes().any(|b| b.is_ascii_digit())
        && s.bytes().any(|b| b.is_ascii_alphabetic())
    {
        return true;
    }
    false
}
