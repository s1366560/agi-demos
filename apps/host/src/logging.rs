//! Operational `tracing` stderr subscriber that redacts structured fields before
//! formatting, disables ANSI escape styling for clean redaction and readability,
//! and bounds every emitted line to a fixed byte ceiling.
//!
//! Performs strictly local formatting on `stderr` with zero additional user data
//! collection, remote transmission, or extra filesystem permissions.

use std::fmt::{self, Write as _};
use std::io::{self, Write};

use agistack_plugins::log_redact::{
    is_sensitive_field_name, redact_log_text, sanitize_and_bound_line, DEFAULT_MAX_LOG_LINE_BYTES,
    REDACTED,
};
use tracing::field::{Field, Visit};
use tracing_subscriber::field::RecordFields;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FormatFields, MakeWriter};

/// Structured `tracing` field formatter that redacts sensitive fields before
/// any styling or serialization occurs while preserving normal scalar telemetry.
#[derive(Clone, Copy, Default)]
pub(crate) struct RedactingFields;

struct RedactingFieldVisitor<'a, 'writer> {
    writer: &'a mut Writer<'writer>,
    has_fields: bool,
    result: fmt::Result,
}

impl<'a, 'writer> RedactingFieldVisitor<'a, 'writer> {
    fn new(writer: &'a mut Writer<'writer>) -> Self {
        Self {
            writer,
            has_fields: false,
            result: Ok(()),
        }
    }

    fn write_separator(&mut self) -> fmt::Result {
        if self.has_fields {
            self.writer.write_char(' ')?;
        }
        self.has_fields = true;
        Ok(())
    }

    fn write_scalar(&mut self, field: &Field, value: fmt::Arguments<'_>) {
        if self.result.is_err() {
            return;
        }
        self.result = (|| {
            self.write_separator()?;
            if is_sensitive_field_name(field.name()) {
                write!(self.writer, "{}={REDACTED}", field.name())
            } else if field.name() == "message" {
                let mut rendered = String::new();
                let _ = rendered.write_fmt(value);
                self.writer.write_str(&redact_log_text(&rendered))
            } else {
                write!(self.writer, "{}={value}", field.name())
            }
        })();
    }

    fn write_redacted_text(&mut self, field: &Field, raw: &str) {
        if self.result.is_err() {
            return;
        }
        self.result = (|| {
            self.write_separator()?;
            if is_sensitive_field_name(field.name()) {
                write!(self.writer, "{}={REDACTED}", field.name())
            } else {
                let safe = redact_log_text(raw);
                if field.name() == "message" {
                    self.writer.write_str(&safe)
                } else {
                    write!(self.writer, "{}={safe}", field.name())
                }
            }
        })();
    }
}

impl Visit for RedactingFieldVisitor<'_, '_> {
    fn record_i64(&mut self, field: &Field, value: i64) {
        self.write_scalar(field, format_args!("{value}"));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.write_scalar(field, format_args!("{value}"));
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        self.write_scalar(field, format_args!("{value}"));
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        self.write_scalar(field, format_args!("{value}"));
    }

    fn record_f64(&mut self, field: &Field, value: f64) {
        self.write_scalar(field, format_args!("{value}"));
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.write_scalar(field, format_args!("{value}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if is_sensitive_field_name(field.name()) {
            self.write_redacted_text(field, "");
        } else {
            self.write_redacted_text(field, value);
        }
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        if is_sensitive_field_name(field.name()) {
            self.write_redacted_text(field, "");
        } else {
            self.write_redacted_text(field, &value.to_string());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        if is_sensitive_field_name(field.name()) {
            self.write_redacted_text(field, "");
        } else {
            let rendered = format!("{value:?}");
            self.write_redacted_text(field, &rendered);
        }
    }
}

impl<'writer> FormatFields<'writer> for RedactingFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'writer>,
        fields: R,
    ) -> fmt::Result {
        let mut visitor = RedactingFieldVisitor::new(&mut writer);
        fields.record(&mut visitor);
        visitor.result
    }
}

/// Line-buffered writer that redacts secrets and bounds each emitted log line.
pub(crate) struct RedactingLineWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
    max_line_bytes: usize,
    discarding_overflow: bool,
}

impl<W: Write> RedactingLineWriter<W> {
    pub(crate) fn new(inner: W, max_line_bytes: usize) -> Self {
        Self {
            inner,
            buf: Vec::new(),
            max_line_bytes: max_line_bytes.max(64),
            discarding_overflow: false,
        }
    }

    fn flush_line(&mut self, trailing_nl: bool) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let raw = String::from_utf8_lossy(&self.buf);
        let mut safe = sanitize_and_bound_line(&raw, self.max_line_bytes);
        if trailing_nl && !safe.ends_with('\n') {
            safe.push('\n');
        }
        self.buf.clear();
        self.inner.write_all(safe.as_bytes())
    }
}

impl<W: Write> Write for RedactingLineWriter<W> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        // Keep lookahead past `max_line_bytes` so secrets straddling the
        // truncation boundary are still redacted before the line is truncated.
        let overflow_limit = self.max_line_bytes.saturating_add(2_048);
        let mut idx = 0usize;
        while idx < input.len() {
            if self.discarding_overflow {
                if let Some(nl) = input[idx..].iter().position(|&b| b == b'\n') {
                    self.discarding_overflow = false;
                    idx += nl + 1;
                    continue;
                }
                return Ok(input.len());
            }
            if let Some(nl) = input[idx..].iter().position(|&b| b == b'\n') {
                let end = idx + nl;
                let space = overflow_limit.saturating_sub(self.buf.len());
                let take = (end - idx).min(space);
                self.buf.extend_from_slice(&input[idx..idx + take]);
                self.flush_line(true)?;
                idx = end + 1;
            } else {
                let space = overflow_limit.saturating_sub(self.buf.len());
                let take = (input.len() - idx).min(space);
                self.buf.extend_from_slice(&input[idx..idx + take]);
                idx += take;
                if self.buf.len() >= overflow_limit {
                    self.flush_line(true)?;
                    self.discarding_overflow = true;
                }
            }
        }
        Ok(input.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_line(false)?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for RedactingLineWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush_line(false);
    }
}

#[derive(Clone, Copy)]
struct RedactingStderrMakeWriter {
    max_line_bytes: usize,
}

impl Default for RedactingStderrMakeWriter {
    fn default() -> Self {
        Self {
            max_line_bytes: DEFAULT_MAX_LOG_LINE_BYTES,
        }
    }
}

impl<'a> MakeWriter<'a> for RedactingStderrMakeWriter {
    type Writer = RedactingLineWriter<io::StderrLock<'a>>;

    fn make_writer(&'a self) -> Self::Writer {
        RedactingLineWriter::new(io::stderr().lock(), self.max_line_bytes)
    }
}

/// Initialize the Host's operational `tracing` subscriber on `stderr` with
/// structured-field pre-redaction, bounded line length, and plain-text readability.
pub(crate) fn init_host_logging() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "agistack=info,warn".to_string());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_target(true)
        .fmt_fields(RedactingFields)
        .with_writer(RedactingStderrMakeWriter::default())
        .init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    struct LockedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for LockedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
            guard.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[derive(Clone)]
    struct SharedMakeWriter {
        buf: SharedBuf,
        max_line_bytes: usize,
    }

    impl<'a> MakeWriter<'a> for SharedMakeWriter {
        type Writer = RedactingLineWriter<LockedBuf>;

        fn make_writer(&'a self) -> Self::Writer {
            RedactingLineWriter::new(LockedBuf(Arc::clone(&self.buf.0)), self.max_line_bytes)
        }
    }

    #[test]
    fn structured_fields_are_redacted_before_formatting_for_plain_and_styled_subscribers() {
        for ansi in [false, true] {
            let sink = SharedBuf::default();
            let make = SharedMakeWriter {
                buf: sink.clone(),
                max_line_bytes: 320,
            };
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(ansi)
                .with_target(true)
                .fmt_fields(RedactingFields)
                .with_writer(make)
                .finish();

            tracing::subscriber::with_default(subscriber, || {
                tracing::warn!(
                    uri = "postgres://admin:opaque_db_placeholder@db.local:5432/agi",
                    api_key = "opaque_key_placeholder",
                    password = "opaque_pw_placeholder",
                    prompt_tokens = 1200u64,
                    latency_ms = 14u64,
                    "connection check failed"
                );
                let huge = format!("overflow {} token=opaque_tail_placeholder", "a".repeat(600));
                tracing::info!(payload = %huge, "bounded operational event");
            });

            let output = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
            for placeholder in [
                "opaque_db_placeholder",
                "opaque_key_placeholder",
                "opaque_pw_placeholder",
                "opaque_tail_placeholder",
            ] {
                assert!(
                    !output.contains(placeholder),
                    "ansi={ansi}: placeholder '{placeholder}' remained in output: {output}"
                );
            }
            assert!(
                !output.contains('\x1b'),
                "ansi={ansi}: raw escape remained: {output}"
            );
            assert!(output.contains("api_key=[REDACTED]"));
            assert!(output.contains("password=[REDACTED]"));
            assert!(output.contains("prompt_tokens=1200"));
            assert!(output.contains("latency_ms=14"));
            assert!(output.contains("connection check failed"));
            assert!(output.contains("...[truncated]"));
            for line in output.lines() {
                assert!(
                    line.len() <= 320,
                    "ansi={ansi}: line exceeded bound ({} > 320): {line}",
                    line.len()
                );
            }
        }
    }
}
