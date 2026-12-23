//! Deterministic secret and credential detector for memory writes and restores.
use crate::Result;

pub const SECRET_REJECTED: &str = "Memory rejected: looks like a secret or credential";

pub(crate) fn check_no_secret(text: &str) -> Result<()> {
    if looks_like_secret(text) {
        return Err(SECRET_REJECTED.into());
    }
    Ok(())
}

/// Returns `true` when `text` matches known API key prefixes, PEM private key
/// headers, `Bearer <token>` credentials, or credential assignments (`password=`,
/// `secret=`, `token=`, `api_key=`).
pub fn looks_like_secret(text: &str) -> bool {
    has_pem_private_key(text)
        || has_api_key_prefix(text)
        || has_bearer_token(text)
        || has_credential_assignment(text)
}

fn is_token_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_')
}

fn is_key_boundary(prev: Option<char>) -> bool {
    prev.is_none_or(|c| !c.is_ascii_alphanumeric())
}

fn count_while(s: &str, pred: impl Fn(u8) -> bool) -> usize {
    s.bytes().take_while(|&b| pred(b)).count()
}

fn is_pem_private_key_line(line: &str) -> bool {
    let upper = line.to_ascii_uppercase();
    let Some(start) = upper.find("-----BEGIN ") else {
        return false;
    };
    let rest = &upper[start + "-----BEGIN ".len()..];
    rest.contains("PRIVATE KEY-----")
}

fn has_pem_private_key(text: &str) -> bool {
    text.lines().any(is_pem_private_key_line)
}

fn has_api_key_prefix(text: &str) -> bool {
    let mut prev: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        if is_token_boundary(prev) {
            let rest = &text[idx..];
            if let Some(after) = rest
                .strip_prefix("sk-")
                .or_else(|| rest.strip_prefix("sk_live_"))
                .or_else(|| rest.strip_prefix("sk_test_"))
            {
                if count_while(after, |b| {
                    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
                }) >= 8
                {
                    return true;
                }
            }
            if let Some(after) = rest
                .strip_prefix("ghp_")
                .or_else(|| rest.strip_prefix("gho_"))
                .or_else(|| rest.strip_prefix("ghu_"))
                .or_else(|| rest.strip_prefix("ghs_"))
                .or_else(|| rest.strip_prefix("ghr_"))
            {
                if count_while(after, |b| b.is_ascii_alphanumeric() || b == b'_') >= 8 {
                    return true;
                }
            }
            if let Some(after) = rest.strip_prefix("AIza") {
                if count_while(after, |b| {
                    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
                }) >= 8
                {
                    return true;
                }
            }
            if let Some(after) = rest.strip_prefix("xox") {
                let bytes = after.as_bytes();
                if bytes.len() >= 10
                    && matches!(bytes[0], b'b' | b'a' | b'p' | b'r' | b's')
                    && bytes[1] == b'-'
                    && count_while(&after[2..], |b| b.is_ascii_alphanumeric() || b == b'-') >= 8
                {
                    return true;
                }
            }
            if let Some(after) = rest.strip_prefix("AKIA") {
                if count_while(after, |b| b.is_ascii_alphanumeric()) >= 8 {
                    return true;
                }
            }
        }
        prev = Some(ch);
    }
    false
}

fn looks_like_bearer_value(tok: &str) -> bool {
    if tok.len() < 8 {
        return false;
    }
    let bytes = tok.as_bytes();
    let has_digit = bytes.iter().any(u8::is_ascii_digit);
    let has_token_punct = bytes
        .iter()
        .any(|b| matches!(*b, b'.' | b'_' | b'-' | b'+' | b'/' | b'='));
    let has_inner_upper = bytes[1..].iter().any(u8::is_ascii_uppercase);
    let all_upper = bytes
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    has_digit || has_token_punct || has_inner_upper || all_upper
}

fn has_bearer_token(text: &str) -> bool {
    let mut prev: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        if is_token_boundary(prev) {
            let rest = &text[idx..];
            if rest
                .as_bytes()
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"bearer"))
            {
                let after = &rest[6..];
                let ws = count_while(after, |b| b == b' ' || b == b'\t');
                if ws > 0 {
                    let tail = &after[ws..];
                    let tok_len = count_while(tail, |b| {
                        b.is_ascii_alphanumeric()
                            || matches!(b, b'.' | b'_' | b'-' | b'~' | b'+' | b'/' | b'=')
                    });
                    if looks_like_bearer_value(&tail[..tok_len]) {
                        return true;
                    }
                }
            }
        }
        prev = Some(ch);
    }
    false
}

const CREDENTIAL_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "access_key",
    "private_key",
];

fn has_nonempty_assigned_value(after_eq: &str) -> bool {
    let trimmed = after_eq.trim_start_matches([' ', '\t']);
    let mut chars = trimmed.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if first == '"' || first == '\'' {
        let Some(inner) = chars.next() else {
            return false;
        };
        return inner != first && !inner.is_whitespace();
    }
    !first.is_whitespace() && !matches!(first, ',' | ';' | ')' | '}' | ']')
}

fn has_credential_assignment(text: &str) -> bool {
    let mut prev: Option<char> = None;
    for (idx, ch) in text.char_indices() {
        if is_key_boundary(prev) {
            let rest = &text[idx..];
            for &key in CREDENTIAL_KEYS {
                let klen = key.len();
                if rest
                    .as_bytes()
                    .get(..klen)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(key.as_bytes()))
                {
                    let after = &rest[klen..];
                    let after_ws = after.trim_start_matches([' ', '\t']);
                    if let Some(val_part) = after_ws.strip_prefix('=') {
                        if has_nonempty_assigned_value(val_part) {
                            return true;
                        }
                    }
                    // Also catch JSON credential pairs like `"api_key": "value"`.
                    if prev == Some('"') {
                        if let Some(after_quote) = after.strip_prefix('"') {
                            let after_colon = after_quote
                                .trim_start_matches([' ', '\t'])
                                .strip_prefix(':');
                            if let Some(val_part) = after_colon {
                                let val_part = val_part.trim_start_matches([' ', '\t']);
                                if let Some(inner) = val_part.strip_prefix('"') {
                                    if inner
                                        .chars()
                                        .next()
                                        .is_some_and(|c| c != '"' && !c.is_whitespace())
                                    {
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        prev = Some(ch);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_api_keys_pem_bearer_and_credential_assignments() {
        for sample in [
            "sk-live-1234567890abcdef",
            "use sk-proj-abcdef1234567890 for eval",
            "密钥 sk-live-1234567890abcdef",
            "ghp_1234567890abcdef123456",
            "gho_abcdef1234567890123456",
            "AIzaSyDaGmWKa4JsXZ-HjGw7ISLn_3namBGqe",
            "xoxb-1234567890-abcdef123456",
            "xoxa-1234567890-abcdef123456",
            "xoxp-1234567890-abcdef123456",
            "xoxr-1234567890-abcdef123456",
            "xoxs-1234567890-abcdef123456",
            "AKIAIOSFODNN7EXAMPLE",
            "-----BEGIN PRIVATE KEY-----",
            "-----BEGIN RSA PRIVATE KEY-----\nMIIE...",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "Bearer eyJhbGci...",
            "Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.a.b",
            "password=hunter2",
            "DB_PASSWORD = \"s3cr3t\"",
            "secret=my_secret_123",
            "token=abc123def456",
            "api_key=key_987654321",
            "{\"api_key\": \"abc12345\"}",
        ] {
            assert!(looks_like_secret(sample), "should reject: {sample}");
            assert_eq!(check_no_secret(sample).unwrap_err(), SECRET_REJECTED);
        }
    }

    #[test]
    fn allows_ordinary_synthesized_facts_without_false_positives() {
        for sample in [
            "User prefers concise Rust code with unit tests",
            "Always run task-12345678 and disk-check before deploy",
            "Use ask-before-action approval mode by default",
            "API uses Bearer authentication headers",
            "Use Bearer Authorization scheme for HTTP calls",
            "Never store passwords or API keys in plain text",
            "Max token budget is 8000 characters",
            "Deploy target is Singapore region",
            "请使用中文回复，避免保存密钥或密码",
        ] {
            assert!(!looks_like_secret(sample), "should allow: {sample}");
            assert!(check_no_secret(sample).is_ok());
        }
    }
}
