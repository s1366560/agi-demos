//! Deterministic, zero-dependency operational log redaction and line bounding.
//!
//! Strips credentials, bearer/API/device tokens, embedded URI passwords, and
//! query-string secrets from operational log text and structured JSON details
//! while preserving non-secret telemetry fields (such as `prompt_tokens` and
//! `completion_tokens`) and bounding single-line output length.

use serde_json::Value;

pub const REDACTED: &str = "[REDACTED]";
pub const DEFAULT_MAX_LOG_LINE_BYTES: usize = 4_096;
pub const DEFAULT_MAX_DETAIL_STRING_BYTES: usize = 1_024;
const MAX_JSON_REDACT_DEPTH: usize = 16;
const TRUNCATED_SUFFIX: &str = "...[truncated]";

const TOKEN_PREFIXES: &[(&str, usize)] = &[
    ("as_sk_", 1),
    ("as_dev_", 1),
    ("sk-", 12),
    ("ghp_", 8),
    ("gho_", 8),
    ("github_pat_", 8),
];

const QUERY_SECRET_KEYS: &[&str] = &[
    "ticket",
    "token",
    "api_key",
    "access_token",
    "refresh_token",
    "secret",
    "password",
];

const NAMED_SECRET_KEYS: &[&str] = &[
    "agistack_ipc_secret",
    "agistack_vault_master_key",
    "x-agistack-ipc-secret",
    "x-api-key",
    "authorization",
    "secret_key",
    "api_key",
    "apikey",
    "api_token",
    "access_token",
    "refresh_token",
    "bearer_token",
    "id_token",
    "session_token",
    "device_token",
    "client_secret",
    "ipc_secret",
    "jwt_secret",
    "master_key",
    "signing_key",
    "private_key",
    "private-key",
    "password",
    "passwd",
    "secret",
    "token",
];

/// Return true when a structured log field name denotes sensitive credential material.
///
/// Explicitly preserves non-secret telemetry counters such as `prompt_tokens` and
/// `completion_tokens`.
pub fn is_sensitive_field_name(name: &str) -> bool {
    let trimmed = name.trim();
    NAMED_SECRET_KEYS
        .iter()
        .any(|key| trimmed.eq_ignore_ascii_case(key))
}

/// Strip complete ANSI CSI (`ESC [ ...`) and OSC (`ESC ] ... BEL/ST`) escape sequences
/// so terminal styling can never split a field name from its separator prior to redaction.
pub fn strip_ansi_escapes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'[' => {
                    i += 2;
                    while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() {
                        i += 1;
                    }
                    continue;
                }
                b']' => {
                    i += 2;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                _ => {}
            }
        }
        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Redact known secret patterns from free-form operational log text.
pub fn redact_log_text(input: &str) -> String {
    let s = strip_ansi_escapes(input);
    let s = redact_uri_credentials(&s);
    let s = redact_auth_schemes(&s);
    let s = redact_prefixed_tokens(&s);
    let s = redact_query_secrets(&s);
    redact_named_kv_secrets(&s)
}

/// Redact secrets, flatten embedded control/newline characters for single-line log
/// readability, and bound UTF-8 byte length cleanly at a character boundary.
pub fn sanitize_and_bound_line(input: &str, max_bytes: usize) -> String {
    let trailing_nl = input.ends_with('\n');
    let body = input.trim_end_matches(['\r', '\n']);
    let redacted = redact_log_text(body);

    let mut clean = String::with_capacity(redacted.len());
    for ch in redacted.chars() {
        if ch == '\t' {
            clean.push('\t');
        } else if ch.is_control() {
            clean.push(' ');
        } else {
            clean.push(ch);
        }
    }

    let mut bounded = truncate_utf8_bytes(&clean, max_bytes);
    if trailing_nl {
        bounded.push('\n');
    }
    bounded
}

/// Recursively redact both sensitive JSON object keys (via `agistack_runtime`) and
/// secrets embedded inside string leaf values, bounding string leaf length.
pub fn redact_json_value(value: &Value, max_str_bytes: usize) -> Value {
    let key_redacted = agistack_runtime::redact_event_payload(value);
    redact_json_leaves(&key_redacted, max_str_bytes, 0)
}

fn redact_json_leaves(value: &Value, max_str_bytes: usize, depth: usize) -> Value {
    if depth >= MAX_JSON_REDACT_DEPTH {
        return Value::String(TRUNCATED_SUFFIX.to_owned());
    }
    match value {
        Value::String(raw) => {
            if raw == REDACTED {
                Value::String(raw.clone())
            } else {
                Value::String(sanitize_and_bound_line(raw, max_str_bytes))
            }
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| redact_json_leaves(item, max_str_bytes, depth + 1))
                .collect(),
        ),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), redact_json_leaves(v, max_str_bytes, depth + 1)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    if max_bytes <= TRUNCATED_SUFFIX.len() {
        let mut end = max_bytes;
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        return s[..end].to_owned();
    }
    let mut end = max_bytes - TRUNCATED_SUFFIX.len();
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + TRUNCATED_SUFFIX.len());
    out.push_str(&s[..end]);
    out.push_str(TRUNCATED_SUFFIX);
    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'~' | b'+' | b'/' | b'=')
}

fn is_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_scheme_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-')
}

fn is_value_terminator(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b',' | b'}' | b']' | b')' | b';' | b'`')
}

fn redact_uri_credentials(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;

    while let Some(rel) = input[pos..].find("://") {
        let sep = pos + rel;
        let mut scheme_start = sep;
        while scheme_start > pos && is_scheme_char(bytes[scheme_start - 1]) {
            scheme_start -= 1;
        }
        let valid_scheme = scheme_start < sep && bytes[scheme_start].is_ascii_alphabetic();
        let auth_start = sep + 3;
        if !valid_scheme || auth_start >= bytes.len() {
            out.push_str(&input[pos..auth_start]);
            pos = auth_start;
            continue;
        }

        let mut auth_end = auth_start;
        while auth_end < bytes.len()
            && !bytes[auth_end].is_ascii_whitespace()
            && !matches!(
                bytes[auth_end],
                b'/' | b'?' | b'#' | b'"' | b'\'' | b')' | b']' | b'}'
            )
        {
            auth_end += 1;
        }
        let authority = &input[auth_start..auth_end];
        if let Some(at_idx) = authority.rfind('@') {
            let userinfo = &authority[..at_idx];
            if let Some(colon_idx) = userinfo.find(':') {
                out.push_str(&input[pos..auth_start + colon_idx + 1]);
                out.push_str(REDACTED);
                out.push_str(&authority[at_idx..]);
                pos = auth_end;
                continue;
            }
        }
        out.push_str(&input[pos..auth_end]);
        pos = auth_end;
    }

    out.push_str(&input[pos..]);
    out
}

fn redact_auth_schemes(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let prev_ok = i == 0 || !is_key_char(bytes[i - 1]);
        let mut matched = None;
        if prev_ok {
            for scheme in ["Bearer ", "Basic "] {
                if bytes.len() >= i + scheme.len()
                    && bytes[i..i + scheme.len()].eq_ignore_ascii_case(scheme.as_bytes())
                {
                    matched = Some(scheme.len());
                    break;
                }
            }
        }
        if let Some(slen) = matched {
            let mut val_start = i + slen;
            while val_start < bytes.len() && bytes[val_start] == b' ' {
                val_start += 1;
            }
            let mut val_end = val_start;
            while val_end < bytes.len() && is_token_char(bytes[val_end]) {
                val_end += 1;
            }
            if val_end - val_start >= 8 {
                out.push_str(&input[i..val_start]);
                out.push_str(REDACTED);
                i = val_end;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_prefixed_tokens(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let prev_ok = i == 0 || !is_key_char(bytes[i - 1]);
        let mut matched = None;
        if prev_ok {
            for &(prefix, min_tail) in TOKEN_PREFIXES {
                if input[i..].starts_with(prefix) {
                    let mut end = i + prefix.len();
                    while end < bytes.len()
                        && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'_' | b'-'))
                    {
                        end += 1;
                    }
                    if end - (i + prefix.len()) >= min_tail {
                        matched = Some(end);
                        break;
                    }
                }
            }
        }
        if let Some(end) = matched {
            out.push_str(REDACTED);
            i = end;
        } else {
            let ch = input[i..].chars().next().expect("valid utf8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn redact_query_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if matches!(bytes[i], b'?' | b'&') {
            let mut matched = None;
            for &key in QUERY_SECRET_KEYS {
                let start = i + 1;
                let end = start + key.len();
                if end < bytes.len()
                    && bytes[start..end].eq_ignore_ascii_case(key.as_bytes())
                    && bytes[end] == b'='
                {
                    let val_start = end + 1;
                    let mut val_end = val_start;
                    while val_end < bytes.len()
                        && bytes[val_end] != b'&'
                        && !is_value_terminator(bytes[val_end])
                    {
                        val_end += 1;
                    }
                    if val_end > val_start {
                        matched = Some((val_start, val_end));
                        break;
                    }
                }
            }
            if let Some((val_start, val_end)) = matched {
                out.push_str(&input[i..val_start]);
                out.push_str(REDACTED);
                i = val_end;
                continue;
            }
        }
        let ch = input[i..].chars().next().expect("valid utf8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_named_kv_secrets(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < bytes.len() {
        let prev_ok = i == 0 || !is_key_char(bytes[i - 1]);
        let mut matched = None;
        if prev_ok {
            for &key in NAMED_SECRET_KEYS {
                let klen = key.len();
                if bytes.len() <= i + klen
                    || !bytes[i..i + klen].eq_ignore_ascii_case(key.as_bytes())
                {
                    continue;
                }
                let mut cursor = i + klen;
                // Optional closing quote around JSON key name.
                if cursor < bytes.len() && matches!(bytes[cursor], b'"' | b'\'') {
                    cursor += 1;
                }
                if cursor < bytes.len() && is_key_char(bytes[cursor]) {
                    continue;
                }
                while cursor < bytes.len() && bytes[cursor] == b' ' {
                    cursor += 1;
                }
                if cursor >= bytes.len() || !matches!(bytes[cursor], b'=' | b':') {
                    continue;
                }
                cursor += 1;
                while cursor < bytes.len() && bytes[cursor] == b' ' {
                    cursor += 1;
                }
                let quote = if cursor < bytes.len() && matches!(bytes[cursor], b'"' | b'\'') {
                    let q = bytes[cursor];
                    cursor += 1;
                    Some(q)
                } else {
                    None
                };
                let val_start = cursor;
                let mut val_end = val_start;
                if let Some(q) = quote {
                    while val_end < bytes.len() && bytes[val_end] != q {
                        if bytes[val_end] == b'\\' && val_end + 1 < bytes.len() {
                            val_end += 2;
                        } else {
                            val_end += 1;
                        }
                    }
                } else {
                    while val_end < bytes.len() && !is_value_terminator(bytes[val_end]) {
                        val_end += 1;
                    }
                }
                if val_end > val_start && &input[val_start..val_end] != REDACTED {
                    matched = Some((val_start, val_end));
                    break;
                }
            }
        }
        if let Some((val_start, val_end)) = matched {
            out.push_str(&input[i..val_start]);
            out.push_str(REDACTED);
            i = val_end;
        } else {
            let ch = input[i..].chars().next().expect("valid utf8 boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redacts_tokens_headers_env_query_and_uri_credentials() {
        let raw = "connect postgres://alice:super_secret_pw@db.internal:5432/app \
            Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.synthetic.sig \
            X-AgiStack-IPC-Secret: deadbeef12345678 \
            X-API-Key: as_sk_live_synthetic_123 \
            device=as_dev_synthetic_456 \
            openai=sk-proj_synthetic_1234567890 \
            AGISTACK_IPC_SECRET=ipc_val_999 SECRET_KEY=jwt_secret_val_999 \
            ws://127.0.0.1:8000/api/v1/ws?ticket=one_time_ticket_val&foo=bar";

        let safe = redact_log_text(raw);
        for leaked in [
            "super_secret_pw",
            "eyJhbGciOiJIUzI1NiJ9.synthetic.sig",
            "deadbeef12345678",
            "as_sk_live_synthetic_123",
            "as_dev_synthetic_456",
            "sk-proj_synthetic_1234567890",
            "ipc_val_999",
            "jwt_secret_val_999",
            "one_time_ticket_val",
        ] {
            assert!(
                !safe.contains(leaked),
                "secret '{leaked}' leaked in: {safe}"
            );
        }
        assert!(safe.contains("postgres://alice:[REDACTED]@db.internal:5432/app"));
        assert!(safe.contains("foo=bar"));
    }

    #[test]
    fn preserves_non_secret_telemetry_and_operational_fields() {
        let line = "2026-12-25T00:00:00Z INFO agistack::http: settled status=200 latency_ms=14 \
            prompt_tokens=1200 completion_tokens=340 cached_tokens=900 trace_id=abc123";
        assert_eq!(redact_log_text(line), line);
    }

    #[test]
    fn sanitize_and_bound_flattens_controls_and_truncates_utf8_safely() {
        let raw = "line1\r\nforged_line\x00with_secret password=my_pw_123 你好世界你好世界\n";
        let bounded = sanitize_and_bound_line(raw, 48);
        assert!(bounded.ends_with('\n'));
        assert!(!bounded.contains("my_pw_123"));
        assert!(!bounded.contains('\r'));
        assert!(!bounded.contains('\0'));
        assert_eq!(bounded.matches('\n').count(), 1);
        assert!(bounded.trim_end_matches('\n').len() <= 48);
        assert!(bounded.contains(TRUNCATED_SUFFIX));
    }

    #[test]
    fn redact_json_value_scrubs_keys_and_nested_string_secrets() {
        let input = json!({
            "api_key": "raw_api_key_val",
            "error": "failed dial neo4j+s://neo4j:dbpass123@graph.local:7687 with Bearer tok_987654321",
            "usage": {
                "prompt_tokens": 500,
                "completion_tokens": 120
            }
        });
        let safe = redact_json_value(&input, 256);
        assert_eq!(safe["api_key"], REDACTED);
        assert!(!safe["error"].as_str().unwrap().contains("dbpass123"));
        assert!(!safe["error"].as_str().unwrap().contains("tok_987654321"));
        assert_eq!(safe["usage"]["prompt_tokens"], 500);
        assert_eq!(safe["usage"]["completion_tokens"], 120);
    }

    #[test]
    fn sensitive_field_classifier_distinguishes_credentials_from_telemetry() {
        for sensitive in [
            "api_key",
            "API_KEY",
            "password",
            "token",
            "client_secret",
            "X-API-Key",
            "X-AgiStack-IPC-Secret",
        ] {
            assert!(
                is_sensitive_field_name(sensitive),
                "expected '{sensitive}' to be classified sensitive"
            );
        }
        for telemetry in [
            "prompt_tokens",
            "completion_tokens",
            "cached_tokens",
            "latency_ms",
            "status",
            "trace_id",
            "message",
        ] {
            assert!(
                !is_sensitive_field_name(telemetry),
                "expected '{telemetry}' to remain non-sensitive"
            );
        }
    }

    #[test]
    fn strips_ansi_escapes_before_redacting_styled_structured_fields() {
        let styled = "\x1b[2m2026-12-25T00:00:00Z\x1b[0m \x1b[33mWARN\x1b[0m \
            \x1b[3mapi_key\x1b[0m\x1b[2m=\x1b[0m\"opaque_styled_key\" \
            \x1b[3mpassword\x1b[0m\x1b[2m=\x1b[0m\"opaque_styled_pw\" \
            \x1b[3mprompt_tokens\x1b[0m\x1b[2m=\x1b[0m1200";
        let safe = redact_log_text(styled);
        assert!(!safe.contains('\x1b'));
        assert!(!safe.contains("opaque_styled_key"));
        assert!(!safe.contains("opaque_styled_pw"));
        assert!(safe.contains("api_key=\"[REDACTED]\""));
        assert!(safe.contains("password=\"[REDACTED]\""));
        assert!(safe.contains("prompt_tokens=1200"));
    }
}
