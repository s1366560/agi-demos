//! Operational `tracing` stderr writer with deterministic secret redaction,
//! bounded single-line output, and TTY-aware ANSI readability.
//!
//! Performs strictly local formatting on `stderr` with zero additional user data
//! collection, remote transmission, or extra filesystem permissions.

use std::io::{self, IsTerminal, Write};

use agistack_plugins::log_redact::{sanitize_and_bound_line, DEFAULT_MAX_LOG_LINE_BYTES};
use tracing_subscriber::fmt::MakeWriter;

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
        // Keep enough lookahead past `max_line_bytes` so secrets straddling the
        // truncation edge are still redacted before the line is truncated.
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
/// secret redaction, bounded line length, and non-TTY plain-text readability.
pub(crate) fn init_host_logging() {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "agistack=info,warn".to_string());
    let ansi = io::stderr().is_terminal();
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(ansi)
        .with_target(true)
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
    fn tracing_subscriber_redacts_secrets_and_bounds_oversized_lines() {
        let sink = SharedBuf::default();
        let make = SharedMakeWriter {
            buf: sink.clone(),
            max_line_bytes: 280,
        };
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_target(true)
            .with_writer(make)
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(
                uri = "postgres://admin:very_secret_pw@db.local:5432/agi",
                auth = "Bearer synthetic_jwt_token_9999",
                api_key = "as_sk_synthetic_key_1234",
                prompt_tokens = 1200u64,
                "connection check failed"
            );
            let huge = format!(
                "overflow {} AGISTACK_IPC_SECRET=ipc_secret_888",
                "a".repeat(600)
            );
            tracing::info!(payload = %huge, "bounded operational event");
        });

        let output = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            !output.contains("very_secret_pw"),
            "leaked db password: {output}"
        );
        assert!(
            !output.contains("synthetic_jwt_token_9999"),
            "leaked bearer token: {output}"
        );
        assert!(
            !output.contains("as_sk_synthetic_key_1234"),
            "leaked api key: {output}"
        );
        assert!(
            !output.contains("ipc_secret_888"),
            "leaked ipc secret: {output}"
        );
        assert!(output.contains("[REDACTED]"));
        assert!(output.contains("prompt_tokens=1200"));
        assert!(output.contains("connection check failed"));
        assert!(output.contains("...[truncated]"));
        for line in output.lines() {
            assert!(
                line.len() <= 280,
                "line exceeded bound ({} > 280): {line}",
                line.len()
            );
        }
    }
}
