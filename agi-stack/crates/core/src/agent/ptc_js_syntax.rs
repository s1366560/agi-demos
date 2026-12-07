//! Syntax parsing & pure JSON value operators for `PortableJsPtcRuntime` (ADR-0014).

use serde_json::{json, Value};

use crate::ports::{CoreError, CoreResult};

pub(super) enum ToolTarget<'a> {
    Literal(&'a str),
    Expr(&'a str),
}

pub(super) enum MemberAccess<'a> {
    Prop(&'a str),
    Index(&'a str),
}

pub(super) fn unwrap_entry_function(source: &str) -> (Option<String>, String) {
    let s = source.trim();
    if let Some(after_async) = s
        .strip_prefix("async function")
        .or_else(|| s.strip_prefix("function"))
    {
        if let Some(open_paren) = after_async.find('(') {
            if let Ok((params, after_params)) =
                extract_balanced(&after_async[open_paren..], '(', ')')
            {
                if let Ok((body, _)) = extract_balanced(after_params.trim_start(), '{', '}') {
                    let param = params.split(':').next().unwrap_or("").trim();
                    let param_opt = (!param.is_empty()).then(|| param.to_string());
                    return (param_opt, body.to_string());
                }
            }
        }
    }
    (None, s.to_string())
}

pub(super) fn split_statements(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut start = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_bracket = 0usize;
    let mut quote: Option<u8> = None;
    let mut escape = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = Some(b),
            b'(' => depth_paren += 1,
            b')' => depth_paren = depth_paren.saturating_sub(1),
            b'[' => depth_bracket += 1,
            b']' => depth_bracket = depth_bracket.saturating_sub(1),
            b'{' => depth_brace += 1,
            b'}' => {
                depth_brace = depth_brace.saturating_sub(1);
                if depth_brace == 0 && depth_paren == 0 && depth_bracket == 0 {
                    let lookahead = src[i + 1..].trim_start();
                    if !lookahead.starts_with("else") {
                        out.push(&src[start..=i]);
                        start = i + 1;
                    }
                }
            }
            b';' if depth_brace == 0 && depth_paren == 0 && depth_bracket == 0 => {
                out.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < src.len() {
        let tail = src[start..].trim();
        if !tail.is_empty() {
            out.push(tail);
        }
    }
    out
}

pub(super) fn extract_balanced(src: &str, open: char, close: char) -> CoreResult<(&str, &str)> {
    let mut chars = src.char_indices();
    let Some((_, first)) = chars.next() else {
        return Err(CoreError::Tool("unexpected end of PTC block".into()));
    };
    if first != open {
        return Err(CoreError::Tool(format!("expected '{open}' in PTC source")));
    }
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    let mut escape = false;
    for (idx, ch) in chars {
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => quote = Some(ch),
            c if c == open => depth += 1,
            c if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Ok((&src[first.len_utf8()..idx], &src[idx + ch.len_utf8()..]));
                }
            }
            _ => {}
        }
    }
    Err(CoreError::Tool(format!("unclosed '{open}' in PTC source")))
}

pub(super) fn parse_var_decl(stmt: &str) -> Option<(&str, &str)> {
    let rest = strip_word_prefix(stmt, "const")
        .or_else(|| strip_word_prefix(stmt, "let"))
        .or_else(|| strip_word_prefix(stmt, "var"))?;
    let eq = rest.find('=')?;
    let lhs = rest[..eq].trim();
    is_ident(lhs).then(|| (lhs, rest[eq + 1..].trim()))
}

pub(super) fn parse_array_push(stmt: &str) -> Option<(&str, &str)> {
    let dot_push = ".push(";
    let idx = stmt.find(dot_push)?;
    let target = stmt[..idx].trim();
    if !is_ident(target) {
        return None;
    }
    let rest = &stmt[idx + dot_push.len() - 1..];
    let (arg, tail) = extract_balanced(rest, '(', ')').ok()?;
    tail.trim().is_empty().then_some((target, arg))
}

pub(super) fn split_assignment(stmt: &str) -> Option<(&str, &str)> {
    let bytes = stmt.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'=' {
            let prev = i.checked_sub(1).and_then(|k| bytes.get(k).copied());
            let next = bytes.get(i + 1).copied();
            if !matches!(prev, Some(b'=') | Some(b'!') | Some(b'<') | Some(b'>'))
                && next != Some(b'=')
            {
                let lhs = stmt[..i].trim();
                if is_ident(lhs) {
                    return Some((lhs, stmt[i + 1..].trim()));
                }
            }
        }
    }
    None
}

pub(super) fn parse_for_of_header(head: &str) -> Option<(&str, &str)> {
    let stripped = strip_word_prefix(head.trim(), "const")
        .or_else(|| strip_word_prefix(head.trim(), "let"))
        .unwrap_or(head.trim());
    let (var, rhs) = stripped.split_once(" of ")?;
    let v = var.trim();
    is_ident(v).then_some((v, rhs.trim()))
}

pub(super) fn parse_promise_all(expr: &str) -> Option<&str> {
    let rest = expr.strip_prefix("Promise.all")?.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let (inner, tail) = extract_balanced(rest, '(', ')').ok()?;
    tail.trim().is_empty().then_some(inner.trim())
}

pub(super) fn parse_tool_invocation(expr: &str) -> Option<(ToolTarget<'_>, &str)> {
    if let Some(after_tools) = expr.strip_prefix("tools.") {
        let open = after_tools.find('(')?;
        let name = after_tools[..open].trim();
        if is_ident(name) {
            let (args, tail) = extract_balanced(&after_tools[open..], '(', ')').ok()?;
            if tail.trim().is_empty() {
                return Some((ToolTarget::Literal(name), args));
            }
        }
    }
    if let Some(after_call) = expr.strip_prefix("callTool") {
        let trimmed = after_call.trim_start();
        if trimmed.starts_with('(') {
            let (inner, tail) = extract_balanced(trimmed, '(', ')').ok()?;
            if tail.trim().is_empty() {
                let parts = split_top_level(inner, ',');
                if !parts.is_empty() {
                    let arg = parts.get(1).copied().unwrap_or("");
                    return Some((ToolTarget::Expr(parts[0].trim()), arg));
                }
            }
        }
    }
    None
}

pub(super) fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut esc = false;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}

pub(super) fn split_key_value(entry: &str) -> Option<(&str, &str)> {
    let parts = split_top_level(entry, ':');
    (parts.len() >= 2).then(|| {
        let head = parts[0];
        let offset = entry.find(':').unwrap_or(0);
        (head, &entry[offset + 1..])
    })
}

pub(super) fn split_binary_rightmost<'a>(
    expr: &'a str,
    ops: &[&'static str],
) -> Option<(&'a str, &'static str, &'a str)> {
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut esc = false;
    let bytes = expr.as_bytes();
    let mut found: Option<(usize, &'static str)> = None;
    for (i, ch) in expr.char_indices() {
        if let Some(q) = quote {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => quote = Some(ch),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                for &op in ops {
                    if expr[i..].starts_with(op) {
                        if matches!(op, "+" | "-") && i == 0 {
                            continue;
                        }
                        if matches!(op, "<" | ">") && bytes.get(i + 1) == Some(&b'=') {
                            continue;
                        }
                        found = Some((i, op));
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    let (idx, op) = found?;
    let lhs = expr[..idx].trim();
    let rhs = expr[idx + op.len()..].trim();
    (!lhs.is_empty() && !rhs.is_empty()).then_some((lhs, op, rhs))
}

pub(super) fn split_member_chain(expr: &str) -> Vec<MemberAccess<'_>> {
    let mut parts = Vec::new();
    let mut i = 0usize;
    let bytes = expr.as_bytes();
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if i == 0 {
        return parts;
    }
    parts.push(MemberAccess::Prop(&expr[..i]));
    while i < bytes.len() {
        if bytes[i] == b'.' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            if end == start {
                break;
            }
            parts.push(MemberAccess::Prop(&expr[start..end]));
            i = end;
        } else if bytes[i] == b'[' {
            if let Ok((inner, tail)) = extract_balanced(&expr[i..], '[', ']') {
                parts.push(MemberAccess::Index(inner.trim()));
                i = expr.len() - tail.len();
            } else {
                break;
            }
        } else {
            break;
        }
    }
    parts
}

pub(super) fn apply_binary(op: &str, l: Value, r: Value) -> Value {
    match op {
        "&&" => Value::Bool(is_truthy(&l) && is_truthy(&r)),
        "||" => Value::Bool(is_truthy(&l) || is_truthy(&r)),
        "===" | "==" => Value::Bool(l == r),
        "!==" | "!=" => Value::Bool(l != r),
        "<" => Value::Bool(num(&l) < num(&r)),
        "<=" => Value::Bool(num(&l) <= num(&r)),
        ">" => Value::Bool(num(&l) > num(&r)),
        ">=" => Value::Bool(num(&l) >= num(&r)),
        "+" => match (l, r) {
            (Value::String(a), Value::String(b)) => Value::String(format!("{a}{b}")),
            (Value::String(a), b) => Value::String(format!("{a}{b}")),
            (a, Value::String(b)) => Value::String(format!("{a}{b}")),
            (a, b) => num_value(num(&a) + num(&b)),
        },
        "-" => num_value(num(&l) - num(&r)),
        "*" => num_value(num(&l) * num(&r)),
        _ => Value::Null,
    }
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn num_value(n: f64) -> Value {
    if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
        json!(n as i64)
    } else {
        json!(n)
    }
}

pub(super) fn is_truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

pub(super) fn strip_outer_parens(mut s: &str) -> &str {
    while s.starts_with('(') && s.ends_with(')') {
        if let Ok((inner, tail)) = extract_balanced(s, '(', ')') {
            if tail.trim().is_empty() {
                s = inner.trim();
                continue;
            }
        }
        break;
    }
    s
}

pub(super) fn strip_word_prefix<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

pub(super) fn unquote_str(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'"' | b'\'' | b'`')
        && bytes[0] == bytes[bytes.len() - 1]
    {
        Some(s[1..s.len() - 1].to_string())
    } else {
        None
    }
}

pub(super) fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .enumerate()
            .all(|(i, b)| (i > 0 && b.is_ascii_digit()) || b.is_ascii_alphabetic() || b == b'_')
}
