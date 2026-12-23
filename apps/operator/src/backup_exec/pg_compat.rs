//! PostgreSQL client/server major-version detection and preamble-only streaming SQL
//! compatibility filter for restoring dumps produced by PostgreSQL 17+ clients into
//! pre-17 servers (such as PostgreSQL 16) while preserving fail-closed `ON_ERROR_STOP=1`
//! execution and exact post-preamble data/schema fidelity.

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Minimum PostgreSQL `server_version_num` that recognizes `SET transaction_timeout`.
pub const PG_TRANSACTION_TIMEOUT_MIN_VERSION_NUM: u32 = 170_000;

/// Minimum PostgreSQL client major version that unconditionally emits `SET transaction_timeout = 0;`.
pub const PG_TRANSACTION_TIMEOUT_CLIENT_MAJOR: u32 = 17;

/// Chunk size used for raw zero-inspection byte pass-through once the preamble ends.
const PASSTHROUGH_CHUNK_BYTES: usize = 64 * 1024;

/// Parse the major version integer from `pg_restore --version` / `pg_dump --version` output.
///
/// Examples:
/// - `pg_restore (PostgreSQL) 17.12 (Debian 17.12-0+deb13u1)` -> `Some(17)`
/// - `pg_restore (PostgreSQL) 16.16` -> `Some(16)`
/// - `pg_restore (PostgreSQL) 18beta1` -> `Some(18)`
pub fn parse_pg_tool_major_version(output: &str) -> Option<u32> {
    let first_line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let candidate = if let Some((_, after_paren)) = first_line.split_once(')') {
        after_paren.split_whitespace().next()?
    } else {
        first_line
            .split_whitespace()
            .find(|tok| tok.as_bytes().first().is_some_and(u8::is_ascii_digit))?
    };
    let digits: String = candidate
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let major = digits.parse::<u32>().ok()?;
    (major > 0).then_some(major)
}

/// Parse PostgreSQL `SHOW server_version_num;` output (e.g. `160016` for 16.16, `170012` for 17.12).
pub fn parse_server_version_num(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let num = trimmed
        .parse::<u32>()
        .map_err(|_| format!("invalid PostgreSQL server_version_num '{trimmed}'"))?;
    if num < 90_000 {
        return Err(format!(
            "unexpected PostgreSQL server_version_num '{trimmed}'"
        ));
    }
    Ok(num)
}

/// Return `true` when restoring with a PG 17+ `pg_restore` binary into a pre-17 target server,
/// requiring preamble-only SQL filtering so the generated `SET transaction_timeout = 0;` header
/// statement does not abort strict fail-closed restore (`ON_ERROR_STOP=1`).
///
/// This does not attempt general major-version SQL downgrading: any server-incompatible DDL or
/// user SQL after the preamble is forwarded verbatim so `psql --set=ON_ERROR_STOP=1` fails closed.
pub fn needs_legacy_server_sql_filter(client_major: Option<u32>, server_version_num: u32) -> bool {
    client_major.is_some_and(|major| major >= PG_TRANSACTION_TIMEOUT_CLIENT_MAJOR)
        && server_version_num < PG_TRANSACTION_TIMEOUT_MIN_VERSION_NUM
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterPhase {
    InPreamble,
    PastPreamble,
}

/// Stateful preamble-only line filter for plain SQL emitted by `pg_restore` (without `--create`).
///
/// In PostgreSQL 17+, `pg_restore` emits `SET transaction_timeout = 0;` strictly once inside
/// `_doSetFixedOutputState()` at the very top of the SQL stream, before any TOC object drops,
/// DDL, multiline `COMMENT` metadata, dollar-quoted function bodies, or `COPY` data blocks.
///
/// This filter stays in `InPreamble` only across the closed set of generated header comments,
/// blank lines, `\restrict <key>` (CVE-2025-8714 defense), and single-line fixed session `SET`
/// preamble statements. The moment it strips that single preamble `SET transaction_timeout = 0;`
/// line — or encounters the end of the preamble / any non-preamble line — it locks permanently
/// into `PastPreamble` pass-through mode so every subsequent byte in the dump is preserved
/// verbatim without inspection.
#[derive(Debug, Clone)]
pub struct PgSqlCompatFilter {
    phase: FilterPhase,
    stripped_lines: u64,
}

impl PgSqlCompatFilter {
    pub fn new(server_version_num: u32) -> Self {
        let phase = if server_version_num < PG_TRANSACTION_TIMEOUT_MIN_VERSION_NUM {
            FilterPhase::InPreamble
        } else {
            FilterPhase::PastPreamble
        };
        Self {
            phase,
            stripped_lines: 0,
        }
    }

    pub fn stripped_lines(&self) -> u64 {
        self.stripped_lines
    }

    /// Returns `true` once the filter has permanently locked into verbatim pass-through mode.
    pub fn is_past_preamble(&self) -> bool {
        self.phase == FilterPhase::PastPreamble
    }

    /// Inspect a single raw line (with or without trailing `\r\n` / `\n`).
    /// Returns `true` if the line should be forwarded verbatim, `false` if omitted.
    pub fn should_emit_line(&mut self, raw_line: &[u8]) -> bool {
        if self.phase == FilterPhase::PastPreamble {
            return true;
        }
        let line = strip_eol(raw_line);
        if is_pg17_transaction_timeout_preamble(line) {
            self.stripped_lines += 1;
            self.phase = FilterPhase::PastPreamble;
            return false;
        }
        if is_preamble_header_line(line) {
            if is_preamble_terminal_line(line) {
                self.phase = FilterPhase::PastPreamble;
            }
            return true;
        }
        self.phase = FilterPhase::PastPreamble;
        true
    }
}

fn strip_eol(mut line: &[u8]) -> &[u8] {
    if let Some(rest) = line.strip_suffix(b"\n") {
        line = rest;
    }
    if let Some(rest) = line.strip_suffix(b"\r") {
        line = rest;
    }
    line
}

/// Strictly match the zero-indentation preamble statement emitted by PostgreSQL 17+
/// `_doSetFixedOutputState()` (`SET transaction_timeout = 0;`).
fn is_pg17_transaction_timeout_preamble(line: &[u8]) -> bool {
    line.eq_ignore_ascii_case(b"SET transaction_timeout = 0;")
}

/// Matches the final fixed session-state statement emitted by `_doSetFixedOutputState()`.
fn is_preamble_terminal_line(line: &[u8]) -> bool {
    line.eq_ignore_ascii_case(b"SET row_security = off;")
        || line.eq_ignore_ascii_case(b"SET row_security = on;")
}

/// Matches TOC object comment banners that mark the start of restored database objects.
fn is_toc_entry_banner(line: &[u8]) -> bool {
    line.starts_with(b"-- Name:")
        || line.starts_with(b"-- TOC entry ")
        || line.starts_with(b"-- Data for Name:")
        || line.starts_with(b"-- PostgreSQL database dump complete")
}

/// Matches the closed set of single-line header comments, blank lines, `\restrict <key>`, and
/// fixed `_doSetFixedOutputState()` session statements that `pg_restore` can emit before the
/// first TOC object. None of these lines can open a multiline SQL literal, dollar-quoted body,
/// block comment, or `COPY` data block.
fn is_preamble_header_line(line: &[u8]) -> bool {
    if line.iter().all(|&b| b == b' ' || b == b'\t') {
        return true;
    }
    if line.starts_with(b"--") {
        return !is_toc_entry_banner(line);
    }
    if let Some(key) = line.strip_prefix(b"\\restrict ") {
        return !key.is_empty()
            && key
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    }
    if is_client_encoding_preamble_line(line) {
        return true;
    }
    const FIXED_PREAMBLE_LINES: &[&[u8]] = &[
        b"SET statement_timeout = 0;",
        b"SET lock_timeout = 0;",
        b"SET idle_in_transaction_session_timeout = 0;",
        b"SET standard_conforming_strings = on;",
        b"SET standard_conforming_strings = off;",
        b"SET escape_string_warning = off;",
        b"SET escape_string_warning = on;",
        b"SELECT pg_catalog.set_config('search_path', '', false);",
        b"SET check_function_bodies = false;",
        b"SET check_function_bodies = true;",
        b"SET xmloption = content;",
        b"SET client_min_messages = warning;",
        b"SET row_security = off;",
        b"SET row_security = on;",
    ];
    FIXED_PREAMBLE_LINES
        .iter()
        .any(|expected| line.eq_ignore_ascii_case(expected))
}

fn is_client_encoding_preamble_line(line: &[u8]) -> bool {
    const PREFIX: &[u8] = b"SET client_encoding = '";
    const SUFFIX: &[u8] = b"';";
    if line.len() <= PREFIX.len() + SUFFIX.len() {
        return false;
    }
    if !line[..PREFIX.len()].eq_ignore_ascii_case(PREFIX) || !line.ends_with(SUFFIX) {
        return false;
    }
    let encoding = &line[PREFIX.len()..line.len() - SUFFIX.len()];
    !encoding.is_empty()
        && encoding
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Convenience in-memory helper for unit tests.
pub fn filter_sql_stream_for_server(input: &[u8], server_version_num: u32) -> Vec<u8> {
    let mut filter = PgSqlCompatFilter::new(server_version_num);
    let mut out = Vec::with_capacity(input.len());
    for chunk in input.split_inclusive(|&b| b == b'\n') {
        if filter.should_emit_line(chunk) {
            out.extend_from_slice(chunk);
        }
    }
    out
}

/// Outcome of streaming `pg_restore` stdout through [`PgSqlCompatFilter`] into `psql` stdin.
#[derive(Debug)]
pub struct StreamFilterOutcome {
    pub stripped_lines: u64,
    pub broken_pipe: bool,
}

/// Stream SQL from `reader` through [`PgSqlCompatFilter`] into `writer` with O(1) memory.
///
/// Inspects only the short generated preamble line-by-line; once [`PgSqlCompatFilter`] locks into
/// pass-through mode, copies all remaining bytes verbatim in fixed 64 KiB chunks without scanning
/// or allocating per-line buffers.
///
/// If `writer` returns `ErrorKind::BrokenPipe` (for example, because `psql` exited early on
/// `ON_ERROR_STOP=1`), stops pumping cleanly and sets `broken_pipe = true` so callers always
/// inspect and report `psql`'s actual stderr rather than masking it behind a generic pipe error.
pub async fn stream_filtered_sql<R, W>(
    mut reader: R,
    mut writer: W,
    server_version_num: u32,
) -> Result<StreamFilterOutcome, String>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut filter = PgSqlCompatFilter::new(server_version_num);
    let mut line_buf = Vec::with_capacity(512);
    while !filter.is_past_preamble() {
        line_buf.clear();
        let n = reader
            .read_until(b'\n', &mut line_buf)
            .await
            .map_err(|err| format!("failed reading SQL stream from pg_restore: {err}"))?;
        if n == 0 {
            break;
        }
        if filter.should_emit_line(&line_buf) {
            if let Err(err) = writer.write_all(&line_buf).await {
                if err.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(StreamFilterOutcome {
                        stripped_lines: filter.stripped_lines(),
                        broken_pipe: true,
                    });
                }
                return Err(format!("failed writing SQL stream to psql: {err}"));
            }
        }
    }

    if filter.is_past_preamble() {
        let mut chunk = vec![0u8; PASSTHROUGH_CHUNK_BYTES];
        loop {
            let n = reader
                .read(&mut chunk)
                .await
                .map_err(|err| format!("failed reading SQL stream from pg_restore: {err}"))?;
            if n == 0 {
                break;
            }
            if let Err(err) = writer.write_all(&chunk[..n]).await {
                if err.kind() == std::io::ErrorKind::BrokenPipe {
                    return Ok(StreamFilterOutcome {
                        stripped_lines: filter.stripped_lines(),
                        broken_pipe: true,
                    });
                }
                return Err(format!("failed writing SQL stream to psql: {err}"));
            }
        }
    }

    if let Err(err) = writer.flush().await {
        if err.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(StreamFilterOutcome {
                stripped_lines: filter.stripped_lines(),
                broken_pipe: true,
            });
        }
        return Err(format!("failed flushing SQL stream to psql: {err}"));
    }
    Ok(StreamFilterOutcome {
        stripped_lines: filter.stripped_lines(),
        broken_pipe: false,
    })
}
