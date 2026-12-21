//! Bounded streaming NDJSON and spoof-resistant truncated unary JSON parsers for CubeSandbox `envd`.

use base64::Engine;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedEnvdExec {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

pub(crate) fn push_utf8_bounded(dst: &mut String, truncated: &mut bool, chunk: &str, limit: usize) {
    if dst.len() >= limit {
        if !chunk.is_empty() {
            *truncated = true;
        }
        return;
    }
    let remaining = limit - dst.len();
    if chunk.len() <= remaining {
        dst.push_str(chunk);
        return;
    }
    let mut end = remaining;
    while end > 0 && !chunk.is_char_boundary(end) {
        end -= 1;
    }
    dst.push_str(&chunk[..end]);
    *truncated = true;
}

pub(crate) fn truncate_utf8_owned(raw: &str, limit: usize) -> (String, bool) {
    if raw.len() <= limit {
        return (raw.to_string(), false);
    }
    let mut end = limit;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    (raw[..end].to_string(), true)
}

pub(crate) fn append_rolling_tail(tail: &mut Vec<u8>, chunk: &[u8], cap: usize) {
    if chunk.len() >= cap {
        tail.clear();
        tail.extend_from_slice(&chunk[chunk.len() - cap..]);
        return;
    }
    let overflow = tail.len().saturating_add(chunk.len()).saturating_sub(cap);
    if overflow > 0 {
        tail.drain(..overflow);
    }
    tail.extend_from_slice(chunk);
}

pub(crate) fn scan_pid_from_lines(bytes: &[u8]) -> Option<u32> {
    let text = String::from_utf8_lossy(bytes);
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(val) = serde_json::from_str::<Value>(line) {
            if let Some(pid) = val
                .get("event")
                .and_then(|e| e.get("start"))
                .and_then(|s| s.get("pid"))
                .and_then(Value::as_u64)
            {
                if pid > 0 && pid <= u32::MAX as u64 {
                    return Some(pid as u32);
                }
            }
        }
    }
    None
}

fn decode_b64_or_raw_into(
    raw: &str,
    dst: &mut String,
    truncated: &mut bool,
    max_output_bytes: usize,
) {
    if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(raw) {
        let text = String::from_utf8_lossy(&decoded);
        push_utf8_bounded(dst, truncated, &text, max_output_bytes);
    } else {
        push_utf8_bounded(dst, truncated, raw, max_output_bytes);
    }
}

#[derive(Default)]
pub(crate) struct NdjsonStreamState {
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub observed_pid: Option<u32>,
    pub exit_code: Option<i32>,
    pub saw_end: bool,
    pub parsed_any: bool,
}

pub(crate) fn consume_ndjson_line(
    line_bytes: &[u8],
    line_overflowing: bool,
    state: &mut NdjsonStreamState,
    max_output_bytes: usize,
) {
    if !line_overflowing {
        let trimmed = String::from_utf8_lossy(line_bytes);
        let trimmed = trimmed.trim();
        if trimmed.is_empty() {
            return;
        }
        let Ok(ev) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };
        let Some(event) = ev.get("event") else {
            return;
        };
        state.parsed_any = true;
        if state.observed_pid.is_none() {
            if let Some(pid) = event
                .get("start")
                .and_then(|s| s.get("pid"))
                .and_then(Value::as_u64)
            {
                if pid > 0 && pid <= u32::MAX as u64 {
                    state.observed_pid = Some(pid as u32);
                }
            }
        }
        if let Some(data) = event.get("data") {
            if let Some(b64) = data.get("stdout").and_then(Value::as_str) {
                decode_b64_or_raw_into(
                    b64,
                    &mut state.stdout,
                    &mut state.stdout_truncated,
                    max_output_bytes,
                );
            }
            if let Some(b64) = data.get("stderr").and_then(Value::as_str) {
                decode_b64_or_raw_into(
                    b64,
                    &mut state.stderr,
                    &mut state.stderr_truncated,
                    max_output_bytes,
                );
            }
        }
        if let Some(end) = event.get("end") {
            state.saw_end = true;
            if let Some(code) = end.get("exitCode").and_then(Value::as_i64) {
                state.exit_code = Some(code as i32);
            }
        }
        return;
    }

    salvage_overflowing_ndjson_line(line_bytes, state, max_output_bytes);
}

fn salvage_overflowing_ndjson_line(
    prefix_bytes: &[u8],
    state: &mut NdjsonStreamState,
    max_output_bytes: usize,
) {
    let text = String::from_utf8_lossy(prefix_bytes);
    let mut cursor = JsonCursor::new(&text);
    cursor.skip_ws();
    if cursor.peek() != Some(b'{') {
        return;
    }
    cursor.pos += 1;
    let b64_cap = max_output_bytes
        .saturating_div(3)
        .saturating_add(2)
        .saturating_mul(4);

    loop {
        cursor.skip_ws();
        match cursor.peek() {
            Some(b'}') | None => break,
            Some(b',') => {
                cursor.pos += 1;
                continue;
            }
            _ => {}
        }
        let Some((key, _, closed)) = cursor.read_string(Some(128)) else {
            break;
        };
        if !closed {
            break;
        }
        cursor.skip_ws();
        if cursor.peek() != Some(b':') {
            break;
        }
        cursor.pos += 1;
        cursor.skip_ws();
        if key != "event" {
            if !cursor.skip_value() {
                break;
            }
            continue;
        }
        if cursor.peek() != Some(b'{') {
            break;
        }
        state.parsed_any = true;
        cursor.pos += 1;
        loop {
            cursor.skip_ws();
            match cursor.peek() {
                Some(b'}') | None => break,
                Some(b',') => {
                    cursor.pos += 1;
                    continue;
                }
                _ => {}
            }
            let Some((ev_key, _, ev_closed)) = cursor.read_string(Some(128)) else {
                break;
            };
            if !ev_closed {
                break;
            }
            cursor.skip_ws();
            if cursor.peek() != Some(b':') {
                break;
            }
            cursor.pos += 1;
            cursor.skip_ws();
            if ev_key != "data" || cursor.peek() != Some(b'{') {
                if !cursor.skip_value() {
                    break;
                }
                continue;
            }
            cursor.pos += 1;
            let mut saw_stream_key = false;
            loop {
                cursor.skip_ws();
                match cursor.peek() {
                    Some(b'}') | None => break,
                    Some(b',') => {
                        cursor.pos += 1;
                        continue;
                    }
                    _ => {}
                }
                let Some((dk, _, dk_closed)) = cursor.read_string(Some(128)) else {
                    break;
                };
                if !dk_closed {
                    break;
                }
                cursor.skip_ws();
                if cursor.peek() != Some(b':') {
                    break;
                }
                cursor.pos += 1;
                cursor.skip_ws();
                if (dk == "stdout" || dk == "stderr") && cursor.peek() == Some(b'"') {
                    saw_stream_key = true;
                    if let Some((raw, _, val_closed)) = cursor.read_string(Some(b64_cap)) {
                        let aligned_len = (raw.len() / 4) * 4;
                        let candidate = if raw.is_ascii() && aligned_len > 0 {
                            &raw[..aligned_len]
                        } else {
                            raw.as_str()
                        };
                        if dk == "stdout" {
                            decode_b64_or_raw_into(
                                candidate,
                                &mut state.stdout,
                                &mut state.stdout_truncated,
                                max_output_bytes,
                            );
                            state.stdout_truncated = true;
                        } else {
                            decode_b64_or_raw_into(
                                candidate,
                                &mut state.stderr,
                                &mut state.stderr_truncated,
                                max_output_bytes,
                            );
                            state.stderr_truncated = true;
                        }
                        if !val_closed {
                            break;
                        }
                    } else {
                        break;
                    }
                } else if !cursor.skip_value() {
                    break;
                }
            }
            if !saw_stream_key {
                state.stdout_truncated = true;
                state.stderr_truncated = true;
            }
            break;
        }
        break;
    }
}

struct JsonCursor<'a> {
    raw: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(raw: &'a str) -> Self {
        Self {
            raw,
            bytes: raw.as_bytes(),
            pos: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn read_hex4(&mut self) -> Option<u16> {
        if self.pos + 4 > self.bytes.len() {
            return None;
        }
        let hex = self.raw.get(self.pos..self.pos + 4)?;
        let val = u16::from_str_radix(hex, 16).ok()?;
        self.pos += 4;
        Some(val)
    }

    fn read_string(&mut self, max_bytes: Option<usize>) -> Option<(String, bool, bool)> {
        if self.peek() != Some(b'"') {
            return None;
        }
        self.pos += 1;
        let mut out = String::new();
        let mut truncated = false;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some((out, truncated, true));
            }
            let decoded_char = if b == b'\\' {
                self.pos += 1;
                let Some(esc) = self.raw[self.pos..].chars().next() else {
                    return Some((out, true, false));
                };
                self.pos += esc.len_utf8();
                match esc {
                    '"' => '"',
                    '\\' => '\\',
                    '/' => '/',
                    'b' => '\u{0008}',
                    'f' => '\u{000C}',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let Some(u1) = self.read_hex4() else {
                            return Some((out, true, false));
                        };
                        if (0xD800..=0xDBFF).contains(&u1) {
                            if self.bytes.get(self.pos..self.pos + 2) == Some(b"\\u") {
                                self.pos += 2;
                                let Some(u2) = self.read_hex4() else {
                                    return Some((out, true, false));
                                };
                                if (0xDC00..=0xDFFF).contains(&u2) {
                                    let cp = 0x10000
                                        + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                    char::from_u32(cp).unwrap_or('\u{FFFD}')
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                '\u{FFFD}'
                            }
                        } else {
                            char::from_u32(u1 as u32).unwrap_or('\u{FFFD}')
                        }
                    }
                    other => other,
                }
            } else {
                let ch = self.raw[self.pos..].chars().next()?;
                self.pos += ch.len_utf8();
                ch
            };

            if let Some(limit) = max_bytes {
                if !truncated {
                    let mut buf = [0u8; 4];
                    let encoded = decoded_char.encode_utf8(&mut buf);
                    push_utf8_bounded(&mut out, &mut truncated, encoded, limit);
                }
            } else {
                out.push(decoded_char);
            }
        }
        Some((out, true, false))
    }

    fn read_i32_delimited(&mut self) -> Option<i32> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digit_start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == digit_start {
            return None;
        }
        let next = self.peek()?;
        if !matches!(next, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
            return None;
        }
        self.raw[start..self.pos].parse::<i32>().ok()
    }

    fn skip_value(&mut self) -> bool {
        self.skip_ws();
        match self.peek() {
            None => false,
            Some(b'"') => self
                .read_string(Some(0))
                .is_some_and(|(_, _, closed)| closed),
            Some(b'{') | Some(b'[') => {
                let mut depth = 0usize;
                while let Some(b) = self.peek() {
                    match b {
                        b'"' => {
                            if !self
                                .read_string(Some(0))
                                .is_some_and(|(_, _, closed)| closed)
                            {
                                return false;
                            }
                        }
                        b'{' | b'[' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b'}' | b']' => {
                            self.pos += 1;
                            depth = depth.saturating_sub(1);
                            if depth == 0 {
                                return true;
                            }
                        }
                        _ => {
                            self.pos += 1;
                        }
                    }
                }
                false
            }
            Some(_) => {
                while let Some(b) = self.peek() {
                    if matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n') {
                        return true;
                    }
                    self.pos += 1;
                }
                false
            }
        }
    }
}

#[derive(Default)]
struct ScannedUnaryJson {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
    stdout_truncated: bool,
    stderr_truncated: bool,
    stdout_observed_complete: bool,
    stderr_observed_complete: bool,
}

fn scan_truncated_unary_json(raw: &str, max_bytes: usize) -> ScannedUnaryJson {
    let mut out = ScannedUnaryJson::default();
    let mut cursor = JsonCursor::new(raw);
    cursor.skip_ws();
    if cursor.peek() != Some(b'{') {
        return out;
    }
    cursor.pos += 1;

    loop {
        cursor.skip_ws();
        match cursor.peek() {
            Some(b'}') | None => break,
            Some(b',') => {
                cursor.pos += 1;
                continue;
            }
            _ => {}
        }
        let Some((key, _, closed)) = cursor.read_string(Some(256)) else {
            break;
        };
        if !closed {
            break;
        }
        cursor.skip_ws();
        if cursor.peek() != Some(b':') {
            break;
        }
        cursor.pos += 1;
        cursor.skip_ws();

        match key.as_str() {
            "exitCode" => {
                if let Some(code) = cursor.read_i32_delimited() {
                    out.exit_code = Some(code);
                } else {
                    break;
                }
            }
            "stdout" => {
                if cursor.peek() == Some(b'"') {
                    let Some((val, trunc, closed)) = cursor.read_string(Some(max_bytes)) else {
                        break;
                    };
                    out.stdout = val;
                    out.stdout_truncated = trunc || !closed;
                    out.stdout_observed_complete = closed;
                    if !closed {
                        break;
                    }
                } else if cursor.skip_value() {
                    out.stdout_observed_complete = true;
                } else {
                    break;
                }
            }
            "stderr" => {
                if cursor.peek() == Some(b'"') {
                    let Some((val, trunc, closed)) = cursor.read_string(Some(max_bytes)) else {
                        break;
                    };
                    out.stderr = val;
                    out.stderr_truncated = trunc || !closed;
                    out.stderr_observed_complete = closed;
                    if !closed {
                        break;
                    }
                } else if cursor.skip_value() {
                    out.stderr_observed_complete = true;
                } else {
                    break;
                }
            }
            _ => {
                if !cursor.skip_value() {
                    break;
                }
            }
        }
    }
    out
}

/// Recover a trailing top-level `"exitCode"` from the final bytes of a wire-truncated unary JSON
/// response. Verifies the opening `"` is preceded by an even number of backslashes (impossible
/// inside a JSON string literal) and that the response terminated with `}`.
pub(crate) fn extract_unescaped_tail_exit_code(tail: &[u8]) -> Option<i32> {
    let text = String::from_utf8_lossy(tail);
    if !text.trim_end().ends_with('}') {
        return None;
    }
    let bytes = text.as_bytes();
    for (idx, _) in text.rmatch_indices("\"exitCode\"") {
        let mut backslashes = 0usize;
        let mut i = idx;
        while i > 0 && bytes[i - 1] == b'\\' {
            backslashes += 1;
            i -= 1;
        }
        if !backslashes.is_multiple_of(2) {
            continue;
        }
        let rest = &text[idx + "\"exitCode\"".len()..];
        let mut cursor = JsonCursor::new(rest);
        cursor.skip_ws();
        if cursor.peek() != Some(b':') {
            continue;
        }
        cursor.pos += 1;
        cursor.skip_ws();
        if let Some(code) = cursor.read_i32_delimited() {
            return Some(code);
        }
    }
    None
}

/// Parse complete unary JSON, NDJSON Connect stream events, or wire-truncated unary JSON from
/// `envd` while strictly enforcing `max_output_bytes` on both `stdout` and `stderr`.
pub(crate) fn parse_envd_process_response_bounded(
    bytes: &[u8],
    wire_truncated: bool,
    max_output_bytes: usize,
) -> ParsedEnvdExec {
    let body = String::from_utf8_lossy(bytes);

    if let Ok(val) = serde_json::from_str::<Value>(&body) {
        if let Some(exit_code) = val.get("exitCode").and_then(Value::as_i64) {
            let raw_stdout = val.get("stdout").and_then(Value::as_str).unwrap_or("");
            let raw_stderr = val.get("stderr").and_then(Value::as_str).unwrap_or("");
            let (stdout, stdout_truncated) = truncate_utf8_owned(raw_stdout, max_output_bytes);
            let (stderr, stderr_truncated) = truncate_utf8_owned(raw_stderr, max_output_bytes);
            return ParsedEnvdExec {
                exit_code: exit_code as i32,
                stdout,
                stderr,
                stdout_truncated,
                stderr_truncated,
            };
        }
    }

    let mut ndjson_state = NdjsonStreamState::default();
    for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
        consume_ndjson_line(line.as_bytes(), false, &mut ndjson_state, max_output_bytes);
    }

    if ndjson_state.parsed_any {
        if wire_truncated && !ndjson_state.saw_end {
            ndjson_state.stdout_truncated = true;
            ndjson_state.stderr_truncated = true;
        }
        let exit_code = if wire_truncated && !ndjson_state.saw_end {
            ndjson_state.exit_code.unwrap_or(-1)
        } else {
            ndjson_state.exit_code.unwrap_or(0)
        };
        return ParsedEnvdExec {
            exit_code,
            stdout: ndjson_state.stdout,
            stderr: ndjson_state.stderr,
            stdout_truncated: ndjson_state.stdout_truncated,
            stderr_truncated: ndjson_state.stderr_truncated,
        };
    }

    if wire_truncated {
        let scanned = scan_truncated_unary_json(&body, max_output_bytes);
        return ParsedEnvdExec {
            exit_code: scanned.exit_code.unwrap_or(-1),
            stdout: scanned.stdout,
            stderr: scanned.stderr,
            stdout_truncated: scanned.stdout_truncated || !scanned.stdout_observed_complete,
            stderr_truncated: scanned.stderr_truncated || !scanned.stderr_observed_complete,
        };
    }

    ParsedEnvdExec {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
        stdout_truncated: false,
        stderr_truncated: false,
    }
}
